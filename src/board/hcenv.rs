//! The environment of every hc call the board makes (spec A decision 1, spec B decision 1): the inherited environment
//! never chooses the core. `board <name>` shows that registered session's core; else the session the board's own pane
//! is in, when the server finds it marked with its registered core; else `default`. Every inherited `HC_*` is dropped,
//! then only the chosen session's `HC_SESSION` is set (none for `default`).

/// Whether `name` is one of hc's variables. Windows names are not case-sensitive, so neither is the match there.
pub fn is_hc(name: &str) -> bool {
    if cfg!(windows) {
        name.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("HC_"))
    } else {
        name.starts_with("HC_")
    }
}

/// `vars` without any `HC_*`, in order.
pub fn default_env(vars: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
    vars.into_iter().filter(|(k, _)| !is_hc(k)).collect()
}

/// `is_hc` on the name as the OS has it: a Unix name that is not UTF-8 is matched by its bytes.
pub fn is_hc_os(name: &std::ffi::OsStr) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        name.as_bytes().starts_with(b"HC_")
    }
    #[cfg(windows)]
    {
        is_hc(&name.to_string_lossy())
    }
}

/// `vars` (the process environment as the OS has it) without any `HC_*`, for a child given exactly this.
pub fn default_env_os(
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    vars.into_iter().filter(|(k, _)| !is_hc_os(k)).collect()
}

/// An environment as the OS has it, in order.
pub type OsEnv = Vec<(std::ffi::OsString, std::ffi::OsString)>;

/// The session a board shows: `name` when given (registered, else refused; `default` is the user's own core), else
/// the first registered named session `marked` says the board's pane is in, else None (`default`). A named board never
/// asks `marked`.
pub fn choose<'a>(
    name: Option<&str>,
    registered: &'a [crate::session::Session],
    marked: &dyn Fn(&crate::session::Session) -> bool,
) -> Result<Option<&'a crate::session::Session>, &'static str> {
    match name {
        Some(crate::session::DEFAULT) => Ok(None),
        Some(n) => {
            crate::session::check_name(n)?;
            registered
                .iter()
                .find(|s| s.name == n && s.core.is_some())
                .map(Some)
                .ok_or("that session is not registered")
        }
        None => Ok(registered
            .iter()
            .filter(|s| s.core.is_some())
            .find(|s| marked(s))),
    }
}

/// The environment of the board's hc calls: `vars` without any `HC_*`, then the chosen session's own (`None`:
/// `default`, nothing set).
pub fn env_of(
    session: Option<&crate::session::Session>,
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    match session {
        Some(s) => crate::session::hcenv::env_for(s, default_env_os(vars)),
        None => default_env_os(vars),
    }
}

/// The board's hc environment and the session it shows (None: `default`), checked before it shows anything: `choose`,
/// then `env_of`, then `status` (one `server status --json` with exactly that environment). A named session's core must
/// answer with its registered id (`check_core`); `default` must not answer with a named session's id (an exported
/// `HC_SOCKET` reaching it). Refused with why.
pub fn resolve(
    name: Option<&str>,
    registered: &[crate::session::Session],
    marked: &dyn Fn(&crate::session::Session) -> bool,
    status: impl FnOnce(&[(std::ffi::OsString, std::ffi::OsString)]) -> Option<String>,
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Result<(OsEnv, Option<String>), String> {
    let chosen = choose(name, registered, marked).map_err(String::from)?;
    let env = env_of(chosen, vars);
    let answer = status(&env);
    match chosen {
        Some(s) => crate::session::hcenv::check_core(s, answer.as_deref(), registered)?,
        None => {
            let id = answer.as_deref().and_then(crate::board::run::core_id);
            if let Some(named) = id.and_then(|id| crate::session::hcenv::aliases(&id, registered)) {
                return Err(format!(
                    "default reaches session {}'s core, not the user's own",
                    named.name
                ));
            }
        }
    }
    Ok((env, chosen.map(|s| s.name.clone())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Vec<(String, String)> {
        [
            ("PATH", "/bin"),
            ("HC_SESSION", "private"),
            ("HC_SOCKET", "/x/h.sock"),
            ("HC_TERMINAL_ID", "t3"),
            ("HC_TERMINAL_SOCKET", "/x/t"),
            ("HC_SCOPE", "s"),
            ("HC_ANYTHING_NEW", "1"),
            ("HCX", "kept"),
            ("XHC_SESSION", "kept"),
            ("hc_session", "lower"),
            ("HOME", "/home/u"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    #[test]
    fn no_inherited_hc_variable_reaches_hc() {
        let names: Vec<String> = default_env(vars()).into_iter().map(|(k, _)| k).collect();
        let mut want = vec!["PATH", "HCX", "XHC_SESSION"];
        if !cfg!(windows) {
            // Unix names are case-sensitive: hc reads only the upper-case ones.
            want.push("hc_session");
        }
        want.push("HOME");
        assert_eq!(names, want);
        let os: Vec<_> = vars()
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        let kept = default_env_os(os);
        assert_eq!(kept.len(), if cfg!(windows) { 4 } else { 5 });
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_utf8_is_matched_by_its_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"HC_\xff");
        assert!(is_hc_os(name));
        assert!(!is_hc_os(std::ffi::OsStr::from_bytes(b"XHC_\xff")));
    }

    fn named(name: &str, core: &str) -> crate::session::Session {
        crate::session::Session {
            name: name.into(),
            core: Some(core.into()),
            core_id: format!("id-{core}"),
            ..Default::default()
        }
    }

    // Spec B decision 1: `board <name>` shows that registered session's core, never asking the multiplexer; else the
    // session the board's own pane is in, when the server finds it marked with its core; else `default`.
    #[test]
    fn the_board_shows_its_named_session_else_its_marked_one_else_default() {
        let reg = [named("eng", "sw-0000000a"), named("ops", "sw-0000000b")];
        let pick = |name, marked: &dyn Fn(&crate::session::Session) -> bool| {
            choose(name, &reg, marked).map(|s| s.map(|s| s.name.clone()))
        };
        let never = |_: &crate::session::Session| -> bool { panic!("a named board read a mark") };
        assert_eq!(pick(Some("ops"), &never), Ok(Some("ops".into())));
        assert_eq!(pick(Some("default"), &never), Ok(None));
        assert!(pick(Some("web"), &never).is_err(), "not registered");
        assert!(pick(Some("Bad"), &never).is_err(), "not a name");
        assert_eq!(pick(None, &|s| s.name == "eng"), Ok(Some("eng".into())));
        assert_eq!(pick(None, &|_| false), Ok(None));
    }

    // A named board's hc calls get only its core: every inherited HC_* dropped, its HC_SESSION set; `default` none.
    #[test]
    fn a_named_board_reaches_only_its_core() {
        let vars = || {
            [
                ("PATH", "/bin"),
                ("HC_SESSION", "x"),
                ("HC_SOCKET", "/h.sock"),
            ]
            .map(|(k, v)| (k.into(), v.into()))
        };
        let env = env_of(Some(&named("eng", "sw-0000000a")), vars());
        let hc: Vec<_> = env.iter().filter(|(k, _)| is_hc_os(k)).collect();
        assert_eq!(hc, [&("HC_SESSION".into(), "sw-0000000a".into())]);
        assert!(env_of(None, vars()).iter().all(|(k, _)| !is_hc_os(k)));
    }

    // The board's environment and session together: the chosen session's core must answer with its registered id
    // (`check_core`) before the board shows anything; `default` is checked as the default core is (no alias of a
    // named one). The status is read with the very environment the board then uses.
    #[test]
    fn the_board_checks_the_core_it_will_show() {
        let reg = [named("eng", "sw-0000000a")];
        let vars = || [("PATH", "/bin"), ("HC_SESSION", "x")].map(|(k, v)| (k.into(), v.into()));
        let status = |id: &'static str| {
            move |env: &[(std::ffi::OsString, std::ffi::OsString)]| {
                assert!(
                    env.iter().all(|(k, v)| !is_hc_os(k) || v == "sw-0000000a"),
                    "{env:?}"
                );
                Some(format!(r#"{{"core":{{"id":"{id}"}}}}"#))
            }
        };
        let (env, session) = resolve(
            Some("eng"),
            &reg,
            &|_| false,
            status("id-sw-0000000a"),
            vars(),
        )
        .unwrap();
        assert_eq!(session.as_deref(), Some("eng"));
        assert!(
            env.iter()
                .any(|(k, v)| k == "HC_SESSION" && v == "sw-0000000a")
        );
        let why = resolve(Some("eng"), &reg, &|_| false, status("other"), vars()).unwrap_err();
        assert!(why.contains("another core"), "{why}");
        // default reaching eng's core through an exported HC_SOCKET: refused.
        let why = resolve(None, &reg, &|_| false, status("id-sw-0000000a"), vars()).unwrap_err();
        assert!(why.contains("eng"), "{why}");
        let (env, session) = resolve(None, &reg, &|_| false, status("mine"), vars()).unwrap();
        assert_eq!(session, None);
        assert!(env.iter().all(|(k, _)| !is_hc_os(k)));
        assert!(resolve(Some("web"), &reg, &|_| false, status("x"), vars()).is_err());
    }

    // Filtering twice drops a name added between: the PTY tests start real children with these.
    #[test]
    fn default_env_drops_hc_variables_added_later() {
        let mut env = default_env(std::env::vars());
        env.push(("HC_SESSION".into(), "must-not-pass".into()));
        let env = default_env(env);
        assert!(env.iter().all(|(k, _)| !is_hc(k)));
    }
}
