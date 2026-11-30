//! The multiplexer side of `open` (spec B decision 1, the plan's R1): the session `=<name>` made in one command
//! sequence with its core and its mark, and every `HC_*` scrubbed from the server's global environment and the
//! session's after it (a server takes the environment of the client that started it). Argument lists only;
//! the caller runs them.

use std::ffi::OsString;

use crate::session::panes::Launch;

/// `new-session` of `name` for the session's core, marked `@swarm-session`, kept when unattached; one command
/// sequence, so no client sees the session unmarked. Its first program is a `Launch` (in practice `mux-agent mark`,
/// which gives the program its environment from the spec, so nothing the server inherited reaches it before the
/// scrub).
///
/// `remain-on-exit off` is a window option, so it covers only the session's first window (`-w -t =<name>:`, its
/// current and only window here). Every window the board makes must set `remain-on-exit off` too; slice 4, which
/// makes them, pins that with its own test.
pub fn create(name: &str, core: &str, first: &Launch) -> Vec<OsString> {
    let target = format!("={name}:");
    [
        "new-session",
        "-d",
        "-s",
        name,
        "-e",
        &format!("HC_SESSION={core}"),
        first.line(),
        ";",
        "set-option",
        "-t",
        &target,
        "@swarm-session",
        "1",
        ";",
        "set-option",
        "-t",
        &target,
        "destroy-unattached",
        "off",
        ";",
        "set-option",
        "-w",
        "-t",
        &target,
        "remain-on-exit",
        "off",
    ]
    .iter()
    .map(OsString::from)
    .collect()
}

/// One listing of every session on the server: its name, a tab, and `1` when its `@swarm-session` is exactly `1`
/// (else `0`). The format compares the mark itself, so no mark value (a newline in it included) adds a line. A
/// listing, never a target: `has-session -t =<name>` on tmux 3.2a also resolves a client's name (`=ttys001`).
pub fn sessions() -> Vec<OsString> {
    [
        "list-sessions",
        "-F",
        "#{session_name}\t#{==:#{@swarm-session},1}",
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

/// Whether `listing` (from `sessions()`) has a session named exactly `name`, and whether that one is marked ours:
/// `(exists, marked)`. A name that is empty or holds a tab, a CR or a newline is never matched: no listing line can
/// hold it whole. A trailing CR (Windows) ends the mark, never the name.
pub fn find(listing: &[u8], name: &str) -> (bool, bool) {
    if name.is_empty() || name.bytes().any(|b| matches!(b, b'\t' | b'\r' | b'\n')) {
        return (false, false);
    }
    for line in listing.split(|&b| b == b'\n') {
        let Some(at) = line.iter().rposition(|&b| b == b'\t') else {
            continue;
        };
        if &line[..at] == name.as_bytes() {
            let mark = &line[at + 1..];
            let mark = mark.strip_suffix(b"\r").unwrap_or(mark);
            return (true, mark == b"1");
        }
    }
    (false, false)
}

/// Whether `name` is one of hc's variables, as `windows` has names: any case there, exact bytes elsewhere.
fn is_hc(name: &[u8], windows: bool) -> bool {
    name.get(..3).is_some_and(|p| {
        if windows {
            p.eq_ignore_ascii_case(b"HC_")
        } else {
            p == b"HC_"
        }
    })
}

/// The `HC_*` variables of a `show-environment` listing, as bytes (`NAME=value`, or `-NAME` for one marked removed,
/// which has no value). A name is kept as its bytes, so `scrub` sees exactly what the listing held (and refuses a name
/// it cannot unset safely). A CR ends a line only in a Windows listing (`windows`), where lines end in CRLF.
pub fn hc_vars(listing: &[u8], windows: bool) -> Vec<(OsString, Option<OsString>)> {
    let mut out: Vec<(OsString, Option<OsString>)> = Vec::new();
    for line in listing.split(|&b| b == b'\n') {
        // Only a Windows listing ends its lines in CRLF; elsewhere a CR is a byte of the line.
        let line = match line.strip_suffix(b"\r") {
            Some(rest) if windows => rest,
            _ => line,
        };
        let (line, removed) = match line.strip_prefix(b"-") {
            Some(rest) => (rest, true),
            None => (line, false),
        };
        let (name, value) = match line.iter().position(|&b| b == b'=') {
            Some(at) if !removed => (&line[..at], Some(&line[at + 1..])),
            _ => (line, None),
        };
        if is_hc(name, windows) && !out.iter().any(|(n, _)| n.as_encoded_bytes() == name) {
            out.push((os(name), value.map(os)));
        }
    }
    out.sort();
    out
}

fn os(bytes: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(bytes).to_os_string()
    }
    #[cfg(not(unix))]
    {
        String::from_utf8_lossy(bytes).into_owned().into()
    }
}

const BAD_NAME: &str =
    "an HC_ variable name holds a byte outside A-Z, a-z, 0-9 and _, so nothing was scrubbed";

/// One command sequence that unsets every one of `vars`: globally (`None`), or in session `name`
/// (`Some((name, core))`), where the same sequence then sets that session's `HC_SESSION` to the registration's
/// `core`. Nothing is kept by its value, so no value (a CR in it, or one cut at a newline) passes as the core.
/// Refused whole, before any command is built, when a variable's name holds a byte outside `[A-Za-z0-9_]` (the
/// multiplexer would read `HC_SCOPE;` as the end of a command), or the session or the core is not one. Each name is
/// unset as `hc_vars` listed it, so the OS's name case (`_windows`) no longer changes the sequence.
pub fn scrub(
    vars: &[(OsString, Option<OsString>)],
    session: Option<(&str, &str)>,
    _windows: bool,
) -> Result<Vec<OsString>, String> {
    if vars.iter().any(|(n, _)| {
        !n.as_encoded_bytes()
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    }) {
        return Err(BAD_NAME.into());
    }
    if let Some((name, core)) = session {
        if name != crate::session::DEFAULT && crate::session::check_name(name).is_err() {
            return Err("the session to scrub is not a session name".into());
        }
        if !crate::session::is_core_name(core) {
            return Err("the core to set is not a session's core".into());
        }
    }
    let target = session.map(|(s, _)| format!("={s}:"));
    let mut out: Vec<OsString> = Vec::new();
    let mut command = |args: Vec<OsString>| {
        if !out.is_empty() {
            out.push(";".into());
        }
        out.push("set-environment".into());
        match &target {
            Some(t) => out.extend(["-t".into(), t.into()]),
            None => out.push("-g".into()),
        }
        out.extend(args);
    };
    for (n, _) in vars {
        command(vec!["-u".into(), n.clone()]);
    }
    if let Some((_, core)) = session {
        command(vec!["HC_SESSION".into(), core.into()]);
    }
    Ok(out)
}

/// What `open` does with the multiplexer session of a registered name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// None of that name: make it.
    Create,
    /// Ours, on this server: attach or switch to it.
    Ours,
    /// Refused, with why: a session of that name that is not marked ours, or ours on another server.
    Refused(&'static str),
}

/// From `find` of the session's name in `sessions()` (`exists`, `marked`), and whether this server is the one the
/// registry records for it (`same_server`; true when nothing is recorded yet).
pub fn found((exists, marked): (bool, bool), same_server: bool) -> Found {
    match (exists, marked, same_server) {
        (false, _, true) => Found::Create,
        (false, _, false) => Found::Refused("that session lives on another multiplexer server"),
        (true, false, _) => Found::Refused("a session of that name is not one of ours"),
        (true, true, false) => Found::Refused("that session lives on another multiplexer server"),
        (true, true, true) => Found::Ours,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(v: &[OsString]) -> Vec<&str> {
        v.iter().map(|a| a.to_str().unwrap()).collect()
    }

    fn first() -> Launch {
        Launch::new(
            &["/x/mux-agent", "mark", "swn-1", "/s/specs/swn-1.json"],
            false,
        )
        .unwrap()
    }

    #[test]
    fn the_session_is_made_and_marked_in_one_sequence() {
        let c = create("eng", "sw-0123abcd", &first());
        let c = strs(&c);
        assert_eq!(c.iter().filter(|a| **a == ";").count(), 3);
        assert_eq!(
            &c[..8],
            [
                "new-session",
                "-d",
                "-s",
                "eng",
                "-e",
                "HC_SESSION=sw-0123abcd",
                first().line(),
                ";"
            ]
        );
        assert!(
            c.windows(4)
                .any(|w| w == ["set-option", "-t", "=eng:", "@swarm-session"])
        );
    }

    // `remain-on-exit` is a window option: set as one (`-w`) on the session's first window, the current one of
    // `=<name>:` while the session has only it. tmux 3.8, tmux 3.2a and rmux take this form (measured).
    #[test]
    fn panes_end_unkept_in_the_sessions_first_window() {
        let c = create("eng", "sw-0123abcd", &first());
        let c = strs(&c);
        assert!(
            c.windows(6)
                .any(|w| w == ["set-option", "-w", "-t", "=eng:", "remain-on-exit", "off"]),
            "{c:?}"
        );
        // The session options stay session options.
        assert!(
            c.windows(4)
                .any(|w| w == ["set-option", "-t", "=eng:", "destroy-unattached"])
        );
    }

    // One listing of every session on the server. The mark is compared by the format itself (`1` or `0`), so a mark
    // value holding a newline and a forged `<name>\t1` line can never add a line to the listing.
    #[test]
    fn the_listing_is_one_builder() {
        assert_eq!(
            strs(&sessions()),
            [
                "list-sessions",
                "-F",
                "#{session_name}\t#{==:#{@swarm-session},1}"
            ]
        );
    }

    // Only a line whose name is exactly `name`: never a longer name, never a client's, never a name with a tab or a
    // newline (a listing line cannot hold one, so it is never looked for).
    #[test]
    fn find_matches_only_the_exact_name() {
        let listing = b"engx\t1\nops\t0\n";
        assert_eq!(find(listing, "eng"), (false, false));
        assert_eq!(find(listing, "engx"), (true, true));
        assert_eq!(find(listing, "ops"), (true, false));
        assert_eq!(find(listing, "en"), (false, false));
        assert_eq!(find(b"", "eng"), (false, false));
        // A line that only starts or ends with the name is another session's.
        assert_eq!(find(b"xeng\t1\neng x\t1\n", "eng"), (false, false));
        // Names a listing line cannot hold: never matched, whatever the listing says.
        assert_eq!(find(b"a\tb\t1\n", "a\tb"), (false, false));
        assert_eq!(find(b"a\nb\t1\n", "a\nb"), (false, false));
        assert_eq!(find(b"a\t1\n", "a\t1"), (false, false));
        assert_eq!(find(b"\t1\n", ""), (false, false));
        // tmux 3.2a and rmux list a tab or a newline in a name escaped (`a\tb` as `a\\tb`): never the name itself.
        assert_eq!(find(b"a\\tb\t1\n", "a\tb"), (false, false));
        // The mark is the format's `1`, nothing else; a Windows listing's CRLF is its line end.
        assert_eq!(find(b"eng\t1x\n", "eng"), (true, false));
        assert_eq!(find(b"eng\t1\r\n", "eng"), (true, true));
    }

    #[test]
    fn every_hc_variable_is_scrubbed_globally() {
        let listing = b"PATH=/bin\nHC_SCOPE=x\nHC_TERMINAL_ID=t1\n-HC_SOCKET\nHC_SESSION=sw-1\nXHC_A=1\nHC_SCOPE=y\n";
        let vars = hc_vars(listing, false);
        let names: Vec<&str> = vars.iter().map(|(n, _)| n.to_str().unwrap()).collect();
        assert_eq!(
            names,
            ["HC_SCOPE", "HC_SESSION", "HC_SOCKET", "HC_TERMINAL_ID"]
        );
        assert_eq!(
            strs(&scrub(&vars, None, false).unwrap()),
            [
                "set-environment",
                "-g",
                "-u",
                "HC_SCOPE",
                ";",
                "set-environment",
                "-g",
                "-u",
                "HC_SESSION",
                ";",
                "set-environment",
                "-g",
                "-u",
                "HC_SOCKET",
                ";",
                "set-environment",
                "-g",
                "-u",
                "HC_TERMINAL_ID",
            ]
        );
        assert!(scrub(&[], None, false).unwrap().is_empty());
        // Exact bytes on Unix: lower case is not hc's there.
        assert!(hc_vars(b"hc_scope=x\n", false).is_empty());
    }

    // The session scrub keeps nothing by its value: every HC_* goes, HC_SESSION included, and the same sequence
    // then sets the registration's core. A value with a CR, or one cut at a newline, can never pass as the core.
    #[test]
    fn the_session_scrub_unsets_every_hc_variable_then_sets_its_core() {
        let ours = hc_vars(b"HC_SESSION=sw-0123abcd\nHC_SCOPE=x\n", false);
        assert_eq!(
            strs(&scrub(&ours, Some(("eng", "sw-0123abcd")), false).unwrap()),
            [
                "set-environment",
                "-t",
                "=eng:",
                "-u",
                "HC_SCOPE",
                ";",
                "set-environment",
                "-t",
                "=eng:",
                "-u",
                "HC_SESSION",
                ";",
                "set-environment",
                "-t",
                "=eng:",
                "HC_SESSION",
                "sw-0123abcd",
            ]
        );
        // Nothing to unset: the core is set all the same.
        assert_eq!(
            strs(&scrub(&[], Some(("eng", "sw-0123abcd")), false).unwrap()),
            [
                "set-environment",
                "-t",
                "=eng:",
                "HC_SESSION",
                "sw-0123abcd"
            ]
        );
        // A CR is a byte of the value on Unix: never stripped, and the variable is unset and set again.
        let cr = hc_vars(b"HC_SESSION=sw-0123abcd\r\n", false);
        assert_eq!(cr, [("HC_SESSION".into(), Some("sw-0123abcd\r".into()))]);
        let s = scrub(&cr, Some(("eng", "sw-0123abcd")), false).unwrap();
        assert!(
            strs(&s)
                .windows(4)
                .any(|w| w == ["-t", "=eng:", "-u", "HC_SESSION"]),
            "{s:?}"
        );
        // Windows: any case is hc's and is unset by its own name; its listing's CRLF is the line end.
        let win = hc_vars(b"hc_session=sw-1\r\nHc_Scope=x\r\nPATH=/x\r\n", true);
        assert_eq!(
            win,
            [
                ("Hc_Scope".into(), Some("x".into())),
                ("hc_session".into(), Some("sw-1".into()))
            ]
        );
        let s = scrub(&win, Some(("eng", "sw-0123abcd")), true).unwrap();
        let s = strs(&s);
        assert_eq!(s.iter().filter(|a| **a == "-u").count(), 2);
        assert_eq!(
            s[s.len() - 5..],
            [
                "set-environment",
                "-t",
                "=eng:",
                "HC_SESSION",
                "sw-0123abcd"
            ]
        );
        // Only a registration's core, and only a session's name, is ever set.
        assert!(scrub(&[], Some(("eng", "sw-1;")), false).is_err());
        assert!(scrub(&[], Some(("eng;", "sw-0123abcd")), false).is_err());
    }

    // A name the multiplexer could read as more than a name (`HC_SCOPE;` ends a command there) refuses the whole
    // scrub, with a message that does not echo the name: no half scrub is ever built.
    #[test]
    fn a_name_with_a_byte_outside_the_name_set_refuses_the_scrub() {
        for listing in [
            &b"HC_A=1\nHC_SCOPE;=x\n"[..],
            b"HC_A=1\nHC_SCOPE x=1\n",
            b"HC_A=1\n-HC_SOCKET;\n",
            b"HC_A=1\nHC_X\r=1\n",
            b"HC_A=1\nHC_\xff=1\n",
            b"HC_A=1\nHC_{x}=1\n",
        ] {
            let vars = hc_vars(listing, false);
            for session in [None, Some(("eng", "sw-0123abcd"))] {
                let why = scrub(&vars, session, false).unwrap_err();
                assert!(why.contains("HC_"), "{why}");
                assert!(
                    why.is_ascii() && !why.contains(';') && !why.contains('\r'),
                    "{why:?}"
                );
            }
        }
        assert!(scrub(&hc_vars(b"HC_A_9z=1\n", false), None, false).is_ok());
    }

    #[test]
    fn open_takes_only_its_own_session_on_its_own_server() {
        assert_eq!(found((false, false), true), Found::Create);
        assert_eq!(found((true, true), true), Found::Ours);
        assert!(
            matches!(found((true, false), true), Found::Refused(w) if w.contains("not one of ours"))
        );
        assert!(matches!(found((true, true), false), Found::Refused(w) if w.contains("another")));
        assert!(matches!(found((false, false), false), Found::Refused(w) if w.contains("another")));
        // From a listing: a longer name is no answer for a shorter one.
        assert_eq!(found(find(b"engx\t1\n", "eng"), true), Found::Create);
    }
}
