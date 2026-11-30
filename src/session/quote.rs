//! Values in a multiplexer command string (spec B decisions 2 and 3): every one is checked against an allowlist and
//! becomes its own double-quoted argument, so nothing in it is read as a separator, a variable or a format. The
//! pane ownership token has a fixed form.

/// Whether `value` may go into a multiplexer command string: ASCII letters, digits, `/ . _ - + : @ ,` and space, and
/// on Windows `\`. Empty is allowed (an empty argument). A comma is escaped in the guard's format; braces are refused
/// by the allowlist, so no `{` or `}` ever reaches it.
pub fn allowed(value: &str, windows: bool) -> bool {
    value.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'/' | b'.' | b'_' | b'-' | b'+' | b':' | b'@' | b',' | b' '
            )
            || (windows && b == b'\\')
    })
}

/// Why a value is refused before it reaches tmux or rmux (`mux_value`).
pub const HAS_HASH: &str = "this folder or name has '#', which tmux would read as a format: rename it or open another folder";
pub const HAS_SEMICOLON: &str = "this folder or name has ';', which tmux would read as a command separator: rename it or open another folder";
pub const HAS_CONTROL: &str = "this folder or name has a newline or another control character: rename it or open another folder";

/// The one check every value `open` passes to tmux or rmux goes through (a folder, a session name, an option value, a
/// target): it is passed as it is, or refused. tmux expands formats in `-c` and other values even when they are their
/// own argument, and reads `;` as a command separator, so a `#`, a `;`, a newline or any other control byte refuses,
/// with a named reason. Nothing is escaped.
pub fn mux_value(value: &str) -> Result<&str, &'static str> {
    if value.contains('#') {
        return Err(HAS_HASH);
    }
    if value.contains(';') {
        return Err(HAS_SEMICOLON);
    }
    if value.chars().any(char::is_control) {
        return Err(HAS_CONTROL);
    }
    Ok(value)
}

/// The values as one command string, each its own double-quoted argument; refused (with the first value that is
/// not allowed) when any one is not.
pub fn command<S: AsRef<str>>(values: &[S], windows: bool) -> Result<String, String> {
    let mut out = String::new();
    for v in values {
        let v = v.as_ref();
        if !allowed(v, windows) {
            return Err(format!(
                "a value has a character the multiplexer could read: {}",
                v.escape_debug()
            ));
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push('"');
        out.push_str(v);
        out.push('"');
    }
    Ok(out)
}

/// What tmux 3.8, tmux 3.2a and rmux 0.10 report as `#{pane_start_command}` for a pane started with the command
/// string `launched` (measured, Windows rmux included): the string in double quotes, each `\\` in it as `\\\\` and each
/// `"` as `\\"`. Only allowlisted values are quoted into a launch string, so `"`, the spaces between values and, on
/// Windows, `\\` are all it holds that needs it.
pub fn expected_report(launched: &str) -> String {
    format!(
        "\"{}\"",
        launched.replace('\\', "\\\\").replace('"', "\\\"")
    )
}

/// A literal inside a format conditional: `#` as `##`, `,` as `#,` and `}` as `#}` (the multiplexer's own escapes).
pub fn format_literal(text: &str) -> String {
    crate::agents::registry::escape(text)
}

/// The guard's condition, a multiplexer format that is `1` only on the pane the board launched: its whole reported
/// start command is exactly the report of `launched`, and its `@swarm-nonce` is `nonce` (both, never either), each a
/// format literal. A comma is escaped in the guard's format; braces are refused by the allowlist, so a launch string
/// holds none (`format_literal` escapes `}` all the same). None when the token is not one.
pub fn guard(launched: &str, nonce: &str) -> Option<String> {
    let report = format_literal(&expected_report(launched));
    is_nonce(nonce).then(|| {
        format!(
            "#{{&&:#{{==:#{{pane_start_command}},{report}}},#{{==:#{{@swarm-nonce}},{nonce}}}}}"
        )
    })
}

/// A pane ownership token: `swn-` and 32 lowercase hex.
pub fn is_nonce(token: &str) -> bool {
    token.strip_prefix("swn-").is_some_and(|h| {
        h.len() == 32
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// A new pane ownership token.
pub fn nonce() -> std::io::Result<String> {
    Ok(format!("swn-{}", crate::util::hex32()?))
}

/// The spec file of a token, under the state folder: its name is the token, so no other spec path contains it.
pub fn spec_path(state: &std::path::Path, nonce: &str) -> Option<std::path::PathBuf> {
    is_nonce(nonce).then(|| state.join("specs").join(format!("{nonce}.json")))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The one check every value `open` passes to tmux or rmux goes through (a folder, a session name, an option value):
    // a `#` (tmux reads `-c` and other values as formats, even as their own argument), a `;` (a command separator),
    // a newline or any other control byte refuses, with a named reason. Nothing is escaped.
    #[test]
    fn a_multiplexer_value_with_a_format_separator_or_control_byte_refuses() {
        for ok in ["/w/web app", "eng", "sw-0123abcd", "/x/é", "a,b", "a'b\"c"] {
            assert_eq!(mux_value(ok), Ok(ok), "{ok:?}");
        }
        assert_eq!(mux_value("/w/#{pid}"), Err(HAS_HASH));
        assert_eq!(mux_value("/w/#(echo x)"), Err(HAS_HASH));
        assert_eq!(mux_value("/w/a;b"), Err(HAS_SEMICOLON));
        for bad in [
            "/w/a\nb",
            "/w/a\rb",
            "/w/a\tb",
            "/w/\u{1b}[31m",
            "/w/a\u{7f}",
        ] {
            assert_eq!(mux_value(bad), Err(HAS_CONTROL), "{bad:?}");
        }
        assert!(HAS_HASH.contains("'#'") && HAS_HASH.contains("format"));
    }

    #[test]
    fn only_the_allowlist_goes_into_a_command() {
        for ok in [
            "",
            "a-Z_0.9",
            "/usr/local/bin/mux-agent",
            "a b",
            "x+y:z@w,v",
        ] {
            assert!(allowed(ok, false), "{ok:?}");
        }
        for bad in [
            "`id`", "$HOME", "a\"b", "a'b", "~/x", "#{pane}", "a;b", "a\nb", "a\tb", "é", "a\\b",
            "a|b", "a&b", "a>b", "(a)", "{a}", "a*b", "a?b", "a=b", "a%b", "a!b", "a\u{0}b",
        ] {
            assert!(!allowed(bad, false), "{bad:?} was allowed");
        }
        assert!(allowed("C:\\Program Files\\x", true));
        assert!(!allowed("C:\\x", false));
    }

    #[test]
    fn each_value_is_its_own_quoted_argument() {
        assert_eq!(
            command(&["/opt/my tools/mux-agent", "mark", "swn-0"], false).as_deref(),
            Ok("\"/opt/my tools/mux-agent\" \"mark\" \"swn-0\"")
        );
        assert_eq!(command(&[""], false).as_deref(), Ok("\"\""));
        let refused = command(&["ok", "$(rm)"], false).unwrap_err();
        assert!(refused.contains("$(rm)"), "{refused}");
    }

    #[test]
    fn the_report_of_a_launch_string_is_quoted_as_measured() {
        // tmux 3.8 and rmux 0.10, a pane started with this exact string.
        let launched = command(&["/x/my tools/agent", "mark", "swn-0"], false).unwrap();
        assert_eq!(
            expected_report(&launched),
            r#""\"/x/my tools/agent\" \"mark\" \"swn-0\"""#
        );
        assert_eq!(expected_report("/bin/sleep 30"), r#""/bin/sleep 30""#);
    }

    #[test]
    fn the_guard_needs_the_whole_report_and_the_token() {
        let n = format!("swn-{}", "a".repeat(32));
        let launched = command(&["/x/agent", "mark", &n], false).unwrap();
        assert_eq!(
            guard(&launched, &n).unwrap(),
            format!(
                "#{{&&:#{{==:#{{pane_start_command}},\"\\\"/x/agent\\\" \\\"mark\\\" \\\"{n}\\\"\"}},#{{==:#{{@swarm-nonce}},{n}}}}}"
            )
        );
        assert_eq!(guard(&launched, "swn-short"), None);
        // A comma in an allowlisted path is escaped as the format reads it (`#,`), never refused.
        let comma = command(&["/x/a,b", "mark", &n], false).unwrap();
        assert!(guard(&comma, &n).unwrap().contains("/x/a#,b"));
    }

    // Windows rmux 0.10 (measured in SonicSwarm CI): the report writes each `\\` in the launch string as `\\\\` and
    // each `"` as `\\"`. On Unix the allowlist refuses `\\`, so the rule is the one tmux and rmux report there too.
    #[test]
    fn the_report_doubles_a_backslash_as_windows_rmux_does() {
        let launched = command(&["D:\\a\\l p\\x.exe", "mark"], true).unwrap();
        assert_eq!(
            expected_report(&launched),
            "\"\\\"D:\\\\a\\\\l p\\\\x.exe\\\" \\\"mark\\\"\""
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_windows_report_is_the_measured_string() {
        let launched = command(&["D:\\a\\l p\\x.exe", "mark"], true).unwrap();
        assert_eq!(
            expected_report(&launched),
            "\"\\\"D:\\\\a\\\\l p\\\\x.exe\\\" \\\"mark\\\"\""
        );
    }

    #[test]
    fn a_nonce_has_one_form() {
        let n = nonce().unwrap();
        assert!(is_nonce(&n), "{n}");
        for bad in [
            "swn-",
            &format!("swn-{}", "a".repeat(31)),
            &format!("swn-{}", "a".repeat(33)),
            &format!("swn-{}", "A".repeat(32)),
            &format!("xyz-{}", "a".repeat(32)),
            &format!("swn-{}g", "a".repeat(31)),
        ] {
            assert!(!is_nonce(bad), "{bad}");
        }
        let state = std::path::Path::new("/s");
        assert_eq!(
            spec_path(state, &n),
            Some(state.join("specs").join(format!("{n}.json")))
        );
        assert_eq!(spec_path(state, "../x"), None);
    }
}
