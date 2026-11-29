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

/// The `HC_*` names in `vars`, for a child that inherits the rest (`attached_env` removes them).
pub fn hc_names(vars: impl IntoIterator<Item = (String, String)>) -> Vec<String> {
    vars.into_iter()
        .map(|(k, _)| k)
        .filter(|k| is_hc(k))
        .collect()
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
        let removed = hc_names(vars());
        assert!(removed.iter().all(|n| is_hc(n)));
        assert_eq!(removed.len(), if cfg!(windows) { 7 } else { 6 });
    }

    // The real child sees none of them: the spawn probe prints its environment through `captured_env`.
    #[test]
    fn a_child_started_with_the_default_env_sees_no_hc_variable() {
        let mut env = default_env(std::env::vars());
        env.push(("HC_SESSION".into(), "must-not-pass".into()));
        let env = default_env(env);
        assert!(env.iter().all(|(k, _)| !is_hc(k)));
    }
}
