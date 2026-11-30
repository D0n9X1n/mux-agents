//! The environment of every hc call made for a session (spec B decision 1, the plan's R1 and R8): the inherited
//! environment never chooses the core. Every inherited `HC_*` is dropped (case-insensitive on Windows); a named
//! session sets its registered `HC_SESSION`, `default` sets only the `HC_SOCKET` recorded when it was first opened,
//! or nothing. Then `server status` must report the registered core id.

use std::ffi::{OsStr, OsString};

use crate::session::Session;

/// Whether `name` is one of hc's variables, as the OS has it: a Unix name that is not UTF-8 is matched by its bytes;
/// Windows names are not case-sensitive, so neither is the match there.
pub fn is_hc(name: &OsStr) -> bool {
    is_hc_on(name, cfg!(windows))
}

/// `is_hc` with the OS's rule given: any case when `windows`, exact bytes otherwise.
pub fn is_hc_on(name: &OsStr, windows: bool) -> bool {
    name.as_encoded_bytes().get(..3).is_some_and(|p| {
        if windows {
            p.eq_ignore_ascii_case(b"HC_")
        } else {
            p == b"HC_"
        }
    })
}

/// `vars` without any `HC_*`, then the session's own: its `HC_SESSION` (named), or the recorded `HC_SOCKET`
/// (`default`), or nothing.
pub fn env_for(
    session: &Session,
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    env_for_on(session, vars, cfg!(windows))
}

/// `env_for` with the OS's name rule given (`is_hc_on`).
pub fn env_for_on(
    session: &Session,
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    windows: bool,
) -> Vec<(OsString, OsString)> {
    let mut out: Vec<(OsString, OsString)> = vars
        .into_iter()
        .filter(|(k, _)| !is_hc_on(k, windows))
        .collect();
    if let Some(core) = &session.core {
        out.push(("HC_SESSION".into(), core.into()));
    } else if let Some(socket) = &session.hc_socket {
        out.push(("HC_SOCKET".into(), socket.into()));
    }
    out
}

/// Why the core that answered is not the session's: `server status` output (None when it failed) against the
/// registered id. `default` answering with a named session's core id is that session's core reached through an
/// exported `HC_SOCKET`, never the user's own: refused too.
pub fn check_core(
    session: &Session,
    status: Option<&str>,
    registered: &[Session],
) -> Result<(), String> {
    let id = status
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s.trim()).ok())
        .and_then(|v| v["core"]["id"].as_str().map(String::from));
    match id {
        None => Err(format!(
            "the core of session {} does not answer",
            session.name
        )),
        Some(id) if id != session.core_id => Err(format!(
            "session {} is on another core: {} is not {}",
            session.name,
            short(&id),
            short(&session.core_id)
        )),
        Some(id) if session.core.is_none() => match aliases(&id, registered) {
            Some(named) => Err(format!(
                "default reaches session {}'s core, not the user's own",
                named.name
            )),
            None => Ok(()),
        },
        Some(_) => Ok(()),
    }
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

/// `env <name> -- <program> [args…]`: the session name and the command, or None when the shape is not that.
pub fn env_args(args: &[String]) -> Option<(&str, &[String])> {
    let [verb, name, dash, command @ ..] = args else {
        return None;
    };
    (verb == "env" && dash == "--" && !command.is_empty()).then_some((name.as_str(), command))
}

/// How young a core `new` started must be: a core that reports more uptime was already running under that name.
pub const FRESH_MS: u64 = 10_000;

/// `new`'s check of the core it just started (the plan's R1): a fresh start (uptime under 10 s), no terminals yet
/// (`live` and `finished` both 0), and an id no registration has. The id, or why the core is not a new one (and it
/// is then never stopped: it may be someone's).
pub fn check_fresh(status: Option<&str>, registered: &[Session]) -> Result<String, &'static str> {
    let v = status
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s.trim()).ok())
        .ok_or("the new core does not answer")?;
    let id = v["core"]["id"]
        .as_str()
        .filter(|i| !i.is_empty())
        .ok_or("the new core has no id")?;
    let uptime = v["uptime_ms"]
        .as_u64()
        .ok_or("the new core does not say its uptime")?;
    if uptime >= FRESH_MS {
        return Err("a core of that name was already running");
    }
    if v["live"].as_u64() != Some(0) || v["finished"].as_u64() != Some(0) {
        return Err("the new core already has terminals");
    }
    if registered.iter().any(|s| s.core_id == id) {
        return Err("the new core's id belongs to another session");
    }
    Ok(id.to_string())
}

/// `default` aliases a named session when its core id is one of theirs (an exported `HC_SOCKET` reaching it).
pub fn aliases<'a>(default_id: &str, registered: &'a [Session]) -> Option<&'a Session> {
    registered
        .iter()
        .find(|s| s.core.is_some() && s.core_id == default_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect()
    }

    fn inherited() -> Vec<(OsString, OsString)> {
        os(&[
            ("PATH", "/bin"),
            ("HC_SESSION", "elsewhere"),
            ("HC_SOCKET", "/x/h.sock"),
            ("HC_TERMINAL_ID", "t3"),
            ("HC_TERMINAL_SOCKET", "/x/t"),
            ("HC_TERMINAL_EXTRA", "1"),
            ("HC_SCOPE", "s"),
            ("HCX", "kept"),
            ("HOME", "/home/u"),
        ])
    }

    fn named() -> Session {
        Session {
            name: "eng".into(),
            core: Some("sw-0123abcd".into()),
            core_id: "aaaa1111bbbb2222".into(),
            ..Session::default()
        }
    }

    #[test]
    fn a_named_session_gets_only_its_core() {
        assert_eq!(
            env_for(&named(), inherited()),
            os(&[
                ("PATH", "/bin"),
                ("HCX", "kept"),
                ("HOME", "/home/u"),
                ("HC_SESSION", "sw-0123abcd"),
            ])
        );
    }

    #[test]
    fn default_gets_only_the_recorded_socket_or_nothing() {
        let mut d = Session {
            name: "default".into(),
            core_id: "c".into(),
            ..Session::default()
        };
        assert_eq!(
            env_for(&d, inherited()),
            os(&[("PATH", "/bin"), ("HCX", "kept"), ("HOME", "/home/u")])
        );
        d.hc_socket = Some("/run/u/h.sock".into());
        assert_eq!(
            env_for(&d, inherited()).last(),
            Some(&("HC_SOCKET".into(), "/run/u/h.sock".into()))
        );
        assert_eq!(
            env_for(&d, inherited())
                .iter()
                .filter(|(k, _)| is_hc(k))
                .count(),
            1
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_utf8_is_matched_by_its_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let odd = OsStr::from_bytes(b"HC_\xff").to_os_string();
        let kept = OsStr::from_bytes(b"X\xff").to_os_string();
        let out = env_for(&named(), [(odd, "1".into()), (kept.clone(), "2".into())]);
        assert_eq!(out[0].0, kept);
        assert_eq!(out.len(), 2);
    }

    // Windows names have no case: `hC_sOcKeT` and `Hc_Session` are hc's there and are dropped for a named session, so
    // only its registered HC_SESSION remains. Elsewhere the same names are not hc's and are kept.
    #[test]
    fn mixed_case_hc_names_are_dropped_by_the_windows_rule() {
        let vars = || {
            os(&[
                ("hC_sOcKeT", "foreign"),
                ("Hc_Session", "x"),
                ("PATH", "/bin"),
            ])
        };
        assert_eq!(
            env_for_on(&named(), vars(), true),
            os(&[("PATH", "/bin"), ("HC_SESSION", "sw-0123abcd")])
        );
        assert_eq!(env_for_on(&named(), vars(), false).len(), 4);
    }

    #[cfg(windows)]
    #[test]
    fn mixed_case_hc_names_are_dropped_on_windows() {
        let vars = os(&[
            ("hC_sOcKeT", "foreign"),
            ("Hc_Session", "x"),
            ("PATH", "/bin"),
        ]);
        assert_eq!(
            env_for(&named(), vars),
            os(&[("PATH", "/bin"), ("HC_SESSION", "sw-0123abcd")])
        );
    }

    #[test]
    fn the_core_must_be_the_registered_one() {
        let s = named();
        assert_eq!(
            check_core(
                &s,
                Some(r#"{"core":{"id":"aaaa1111bbbb2222"},"pid":1}"#),
                &[]
            ),
            Ok(())
        );
        let other = check_core(&s, Some(r#"{"core":{"id":"ffff0000"}}"#), &[]).unwrap_err();
        assert!(other.contains("another core"), "{other}");
        assert!(
            check_core(&s, None, &[])
                .unwrap_err()
                .contains("does not answer")
        );
        assert!(check_core(&s, Some("{}"), &[]).is_err());
        assert!(check_core(&s, Some("not json"), &[]).is_err());
    }

    // The default/alias check is the core check's: `default` answering with a named session's core id is refused
    // there, whatever the caller does with the result.
    #[test]
    fn default_reaching_a_named_core_is_refused_by_the_core_check() {
        let d = Session {
            name: "default".into(),
            core_id: "aaaa1111bbbb2222".into(),
            ..Session::default()
        };
        let registered = [named()];
        let st = Some(r#"{"core":{"id":"aaaa1111bbbb2222"}}"#);
        let why = check_core(&d, st, &registered).unwrap_err();
        assert!(why.contains("eng"), "{why}");
        // A named session answering with its own id is not an alias of itself.
        assert_eq!(check_core(&named(), st, &registered), Ok(()));
        // Default on a core no named session has: fine.
        let mine = Session {
            core_id: "cccc".into(),
            ..d.clone()
        };
        assert_eq!(
            check_core(&mine, Some(r#"{"core":{"id":"cccc"}}"#), &registered),
            Ok(())
        );
    }

    #[test]
    fn env_takes_a_name_then_a_command_after_the_dashes() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let args = a(&["env", "eng", "--", "hc", "list"]);
        let (name, command) = env_args(&args).unwrap();
        assert_eq!((name, command), ("eng", &args[3..]));
        assert_eq!(env_args(&a(&["env", "eng", "--"])), None);
        assert_eq!(env_args(&a(&["env", "eng", "hc"])), None);
        assert_eq!(env_args(&a(&["board", "eng", "--", "hc"])), None);
    }

    #[test]
    fn only_a_fresh_empty_core_with_a_new_id_is_a_new_session() {
        let st = |id: &str, up: u64, live: u64, fin: u64| {
            format!(
                r#"{{"core":{{"id":"{id}"}},"uptime_ms":{up},"live":{live},"finished":{fin},"pid":3}}"#
            )
        };
        let registered = [named()];
        assert_eq!(
            check_fresh(Some(&st("new1", 12, 0, 0)), &registered),
            Ok("new1".into())
        );
        assert_eq!(
            check_fresh(Some(&st("new1", 10_000, 0, 0)), &registered),
            Err("a core of that name was already running")
        );
        assert_eq!(
            check_fresh(Some(&st("new1", 5, 1, 0)), &registered),
            Err("the new core already has terminals")
        );
        assert_eq!(
            check_fresh(Some(&st("new1", 5, 0, 2)), &registered),
            Err("the new core already has terminals")
        );
        assert_eq!(
            check_fresh(Some(&st("aaaa1111bbbb2222", 5, 0, 0)), &registered),
            Err("the new core's id belongs to another session")
        );
        assert!(check_fresh(None, &registered).is_err());
        assert!(
            check_fresh(
                Some(r#"{"core":{"id":""},"uptime_ms":1,"live":0,"finished":0}"#),
                &registered
            )
            .is_err()
        );
        assert!(
            check_fresh(
                Some(r#"{"core":{"id":"x"},"live":0,"finished":0}"#),
                &registered
            )
            .is_err()
        );
    }

    #[test]
    fn default_reaching_a_named_core_is_an_alias() {
        let registered = [named()];
        assert_eq!(
            aliases("aaaa1111bbbb2222", &registered).map(|s| s.name.as_str()),
            Some("eng")
        );
        assert!(aliases("other", &registered).is_none());
        // A `default` record with the same id is not an alias of itself.
        let d = Session {
            name: "default".into(),
            core_id: "dddd".into(),
            ..Session::default()
        };
        assert!(aliases("dddd", &[d]).is_none());
    }
}
