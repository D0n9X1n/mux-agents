//! The multiplexer side of `open` (spec B decision 1, the plan's R1): the session `=<name>` made in one command
//! sequence with its core and its mark, and every `HC_*` scrubbed from the server's global environment and the
//! session's after it (a server takes the environment of the client that started it). Argument lists only;
//! the caller runs them.

use std::ffi::OsString;

use crate::session::panes::Launch;

/// `new-session` of `name` for the session's core, marked `@swarm-session`, kept when unattached, panes not kept
/// after they end; one command sequence, so no client sees the session unmarked. Its first program is a `Launch`
/// (in practice `mux-agent mark`, which gives the program its environment from the spec, so nothing the server
/// inherited reaches it before the scrub).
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
        "-t",
        &target,
        "remain-on-exit",
        "off",
    ]
    .iter()
    .map(OsString::from)
    .collect()
}

/// `has-session` of exactly `name` (`=<name>`: never a longer name by prefix).
pub fn has_session(name: &str) -> Vec<OsString> {
    ["has-session".into(), "-t".into(), format!("={name}")]
        .into_iter()
        .map(OsString::from)
        .collect()
}

/// The `@swarm-session` mark of exactly session `name`.
pub fn mark_of(name: &str) -> Vec<OsString> {
    [
        "show-options".into(),
        "-qv".into(),
        "-t".into(),
        format!("={name}:"),
        "@swarm-session".into(),
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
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
/// which has no value). A name that is not UTF-8 is kept as it is, so it can be unset.
pub fn hc_vars(listing: &[u8], windows: bool) -> Vec<(OsString, Option<OsString>)> {
    let mut out: Vec<(OsString, Option<OsString>)> = Vec::new();
    for line in listing.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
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

/// One command sequence that unsets each of `vars` globally (`None`) or in session `name` (`Some((name, core))`),
/// keeping only that session's own `HC_SESSION` while its value is the registration's `core` (its name in any case
/// on Windows).
pub fn scrub(
    vars: &[(OsString, Option<OsString>)],
    session: Option<(&str, &str)>,
    windows: bool,
) -> Vec<OsString> {
    let target = session.map(|(s, _)| format!("={s}:"));
    let mut out: Vec<OsString> = Vec::new();
    for (n, v) in vars {
        if let Some((_, core)) = session {
            let named = if windows {
                n.as_encoded_bytes().eq_ignore_ascii_case(b"HC_SESSION")
            } else {
                n == "HC_SESSION"
            };
            if named && v.as_deref() == Some(std::ffi::OsStr::new(core)) {
                continue;
            }
        }
        if !out.is_empty() {
            out.push(";".into());
        }
        out.push("set-environment".into());
        match &target {
            Some(t) => out.extend(["-t".into(), t.into()]),
            None => out.push("-g".into()),
        }
        out.extend(["-u".into(), n.clone()]);
    }
    out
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

/// From `has-session -t =<name>` (`exists`), the session's `@swarm-session` (`marked`), and whether this server is the
/// one the registry records for it (`same_server`; true when nothing is recorded yet).
pub fn found(exists: bool, marked: Option<&str>, same_server: bool) -> Found {
    match (exists, marked == Some("1"), same_server) {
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

    // The lookup is by exact name, in the building blocks themselves.
    #[test]
    fn the_lookup_is_by_exact_name() {
        assert_eq!(strs(&has_session("eng")), ["has-session", "-t", "=eng"]);
        assert_eq!(
            strs(&mark_of("eng")),
            ["show-options", "-qv", "-t", "=eng:", "@swarm-session"]
        );
    }

    #[test]
    fn every_hc_variable_is_scrubbed_but_the_sessions_own_core() {
        let listing = b"PATH=/bin\nHC_SCOPE=x\nHC_TERMINAL_ID=t1\n-HC_SOCKET\nHC_SESSION=sw-1\nXHC_A=1\nHC_SCOPE=y\n";
        let vars = hc_vars(listing, false);
        let names: Vec<&str> = vars.iter().map(|(n, _)| n.to_str().unwrap()).collect();
        assert_eq!(
            names,
            ["HC_SCOPE", "HC_SESSION", "HC_SOCKET", "HC_TERMINAL_ID"]
        );
        assert_eq!(
            strs(&scrub(&vars, None, false)),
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
        let s = scrub(&vars, Some(("eng", "sw-1")), false);
        let s = strs(&s);
        assert!(!s.contains(&"HC_SESSION"));
        assert!(s.windows(4).any(|w| w == ["-t", "=eng:", "-u", "HC_SCOPE"]));
        assert!(scrub(&[], None, false).is_empty());
        // Exact bytes on Unix: lower case is not hc's there.
        assert!(hc_vars(b"hc_scope=x\n", false).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_utf8_is_unset_by_its_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let vars = hc_vars(b"HC_\xff=1\n", false);
        assert_eq!(vars[0].0.as_bytes(), b"HC_\xff");
        assert_eq!(scrub(&vars, None, false)[3].as_bytes(), b"HC_\xff");
    }

    // The session's own HC_SESSION is kept only while it is the registration's; any other value goes too. Windows
    // names match in any case, so `hc_session` there is HC_SESSION as well.
    #[test]
    fn the_sessions_core_is_kept_only_while_it_is_the_registrations() {
        let ours = hc_vars(b"HC_SESSION=sw-1\nhc_scope=x\n", false);
        assert_eq!(ours, [("HC_SESSION".into(), Some("sw-1".into()))]);
        assert!(scrub(&ours, Some(("eng", "sw-1")), false).is_empty());
        let s = scrub(&ours, Some(("eng", "sw-2")), false);
        assert_eq!(
            strs(&s),
            ["set-environment", "-t", "=eng:", "-u", "HC_SESSION"]
        );
        // A removed mark (`-HC_SESSION`) has no value: it is no registration's.
        let removed = hc_vars(b"-HC_SESSION\n", false);
        assert_eq!(removed, [("HC_SESSION".into(), None)]);
        assert_eq!(scrub(&removed, Some(("eng", "sw-1")), false).len(), 5);
        // Windows: any case is hc's, and the session's own is kept in any case of its name.
        let win = hc_vars(b"hc_session=sw-1\r\nHc_Scope=x\r\nPATH=/x\r\n", true);
        assert_eq!(win.len(), 2);
        let s = scrub(&win, Some(("eng", "sw-1")), true);
        assert_eq!(
            strs(&s),
            ["set-environment", "-t", "=eng:", "-u", "Hc_Scope"]
        );
        assert_eq!(
            scrub(&win, None, true)
                .iter()
                .filter(|a| *a == "-u")
                .count(),
            2
        );
    }

    #[test]
    fn open_takes_only_its_own_session_on_its_own_server() {
        assert_eq!(found(false, None, true), Found::Create);
        assert_eq!(found(true, Some("1"), true), Found::Ours);
        assert!(
            matches!(found(true, None, true), Found::Refused(w) if w.contains("not one of ours"))
        );
        assert!(matches!(found(true, Some("0"), true), Found::Refused(_)));
        assert!(
            matches!(found(true, Some("1"), false), Found::Refused(w) if w.contains("another"))
        );
        assert!(matches!(found(false, None, false), Found::Refused(w) if w.contains("another")));
    }
}
