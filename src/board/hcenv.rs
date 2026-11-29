//! The environment of every hc call the board makes (spec A decision 1): the board shows the `default` core, so every
//! inherited `HC_*` is dropped and none is set. A board in a named session's pane still shows `default`.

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

    // Filtering twice drops a name added between: the PTY tests start real children with these.
    #[test]
    fn default_env_drops_hc_variables_added_later() {
        let mut env = default_env(std::env::vars());
        env.push(("HC_SESSION".into(), "must-not-pass".into()));
        let env = default_env(env);
        assert!(env.iter().all(|(k, _)| !is_hc(k)));
    }
}
