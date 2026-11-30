//! The multiplexer side of `open` (spec B decision 1, the plan's R1): the session `=<name>` made in one command
//! sequence with its core and its mark, and every `HC_*` scrubbed from the server's global environment and the
//! session's after it (a server takes the environment of the client that started it, M0 #8). Argument lists only;
//! the caller runs them.

/// `new-session` of `name` for the session's core, marked `@swarm-session`, kept when unattached, panes not kept
/// after they end; one command sequence, so no client sees the session unmarked.
pub fn create(name: &str, core: &str, program: &str) -> Vec<String> {
    let target = format!("={name}:");
    [
        "new-session",
        "-d",
        "-s",
        name,
        "-e",
        &format!("HC_SESSION={core}"),
        program,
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
    .map(|s| s.to_string())
    .collect()
}

/// The names of `HC_*` variables in a `show-environment` listing (`NAME=value`, or `-NAME` for one marked removed).
pub fn hc_names(listing: &str) -> Vec<String> {
    let mut names: Vec<String> = listing
        .lines()
        .filter_map(|l| {
            let l = l.strip_prefix('-').unwrap_or(l);
            let name = l.split('=').next()?;
            name.starts_with("HC_").then(|| name.to_string())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// One command sequence that unsets each of `names` globally (`global`) or in session `name`, except the session's
/// own `HC_SESSION`.
pub fn scrub(names: &[String], session: Option<&str>) -> Vec<String> {
    let target = session.map(|s| format!("={s}:"));
    let mut out = Vec::new();
    for n in names {
        if session.is_some() && n == "HC_SESSION" {
            continue;
        }
        if !out.is_empty() {
            out.push(";".into());
        }
        out.push("set-environment".into());
        match &target {
            Some(t) => out.extend(["-t".into(), t.clone()]),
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

    #[test]
    fn the_session_is_made_and_marked_in_one_sequence() {
        let c = create("eng", "sw-0123abcd", "/x/mux-agent board");
        assert_eq!(c.iter().filter(|a| *a == ";").count(), 3);
        assert_eq!(
            &c[..8],
            [
                "new-session",
                "-d",
                "-s",
                "eng",
                "-e",
                "HC_SESSION=sw-0123abcd",
                "/x/mux-agent board",
                ";"
            ]
        );
        assert!(
            c.windows(4)
                .any(|w| w == ["set-option", "-t", "=eng:", "@swarm-session"])
        );
    }

    #[test]
    fn every_hc_variable_is_scrubbed_but_the_sessions_own_core() {
        let listing = "PATH=/bin\nHC_SCOPE=x\nHC_TERMINAL_ID=t1\n-HC_SOCKET\nHC_SESSION=sw-1\nXHC_A=1\nHC_SCOPE=y\n";
        let names = hc_names(listing);
        assert_eq!(
            names,
            ["HC_SCOPE", "HC_SESSION", "HC_SOCKET", "HC_TERMINAL_ID"]
        );
        assert_eq!(
            scrub(&names, None),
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
        let s = scrub(&names, Some("eng"));
        assert!(!s.contains(&"HC_SESSION".to_string()));
        assert!(s.windows(4).any(|w| w == ["-t", "=eng:", "-u", "HC_SCOPE"]));
        assert!(scrub(&[], None).is_empty());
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
