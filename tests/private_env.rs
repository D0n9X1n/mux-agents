//! The private environment of test spawns: the child sees no inherited HC_* variable, and a private HOME,
//! XDG_RUNTIME_DIR and HC_SESSION.

#[path = "support/private_env.rs"]
mod private_env;

use private_env::{fixture_dir, private_env};
use std::process::Command;

#[test]
fn the_private_env_drops_an_inherited_hc_socket_and_session() {
    // SAFETY: the only test of this binary, so no other thread reads or writes the environment meanwhile.
    unsafe { std::env::set_var("HC_INHERITED_PROBE", "inherited") };
    let dir = fixture_dir("mxit-");
    let mut c = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/d", "/c", "set"]);
        c
    } else {
        Command::new("/usr/bin/env")
    };
    c.env("HC_SOCKET", "/elsewhere/h.sock")
        .env("HC_SESSION", "planted")
        .env("hc_socket", "lowercase")
        .env("TMUX", "/elsewhere/default,1,0");
    private_env(&mut c, &dir);
    let out = c.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let vars: Vec<(&str, &str)> = text.lines().filter_map(|l| l.split_once('=')).collect();
    let hc: Vec<_> = vars
        .iter()
        .filter(|(k, _)| k.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("HC_")))
        .collect();
    assert_eq!(hc.len(), 1, "{hc:?}");
    let (name, session) = hc[0];
    assert_eq!(*name, "HC_SESSION");
    let hex = session.strip_prefix("mt-").unwrap_or_default();
    assert!(
        !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        "{session}"
    );
    let get = |name: &str| {
        vars.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| *v)
    };
    let under = |sub: &str| dir.join(sub).to_str().unwrap().to_string();
    assert_eq!(get("HOME"), Some(under("home").as_str()));
    assert_eq!(get("XDG_RUNTIME_DIR"), Some(under("run").as_str()));
    if cfg!(windows) {
        assert_eq!(get("USERPROFILE"), Some(under("home").as_str()));
        let roaming = dir.join("home").join("AppData").join("Roaming");
        let local = dir.join("home").join("AppData").join("Local");
        assert_eq!(get("APPDATA"), roaming.to_str());
        assert_eq!(get("LOCALAPPDATA"), local.to_str());
    }
    assert_eq!(get("TMUX"), None);
}
