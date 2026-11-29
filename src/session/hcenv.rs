//! The environment of every hc call made for a session (spec B decision 1, the plan's R1 and R8): the inherited
//! environment never chooses the core. Every inherited `HC_*` is dropped (case-insensitive on Windows); a named
//! session sets its registered `HC_SESSION`, `default` sets only the `HC_SOCKET` recorded when it was first opened,
//! or nothing. Then `server status` must report the registered core id.

use std::ffi::{OsStr, OsString};

use crate::session::Session;

/// Whether `name` is one of hc's variables, as the OS has it: a Unix name that is not UTF-8 is matched by its bytes;
/// Windows names are not case-sensitive, so neither is the match there.
pub fn is_hc(name: &OsStr) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        name.as_bytes().starts_with(b"HC_")
    }
    #[cfg(windows)]
    {
        name.to_string_lossy()
            .get(..3)
            .is_some_and(|p| p.eq_ignore_ascii_case("HC_"))
    }
}

/// `vars` without any `HC_*`, then the session's own: its `HC_SESSION` (named), or the recorded `HC_SOCKET`
/// (`default`), or nothing.
pub fn env_for(
    session: &Session,
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    let mut out: Vec<(OsString, OsString)> = vars.into_iter().filter(|(k, _)| !is_hc(k)).collect();
    if let Some(core) = &session.core {
        out.push(("HC_SESSION".into(), core.into()));
    } else if let Some(socket) = &session.hc_socket {
        out.push(("HC_SOCKET".into(), socket.into()));
    }
    out
}

/// Why the core that answered is not the session's: `server status` output (None when it failed) against the
/// registered id.
pub fn check_core(session: &Session, status: Option<&str>) -> Result<(), String> {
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
        Some(_) => Ok(()),
    }
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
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

    #[test]
    fn the_core_must_be_the_registered_one() {
        let s = named();
        assert_eq!(
            check_core(&s, Some(r#"{"core":{"id":"aaaa1111bbbb2222"},"pid":1}"#)),
            Ok(())
        );
        let other = check_core(&s, Some(r#"{"core":{"id":"ffff0000"}}"#)).unwrap_err();
        assert!(other.contains("another core"), "{other}");
        assert!(
            check_core(&s, None)
                .unwrap_err()
                .contains("does not answer")
        );
        assert!(check_core(&s, Some("{}")).is_err());
        assert!(check_core(&s, Some("not json")).is_err());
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
