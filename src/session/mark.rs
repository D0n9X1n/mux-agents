//! `mux-agent mark <nonce> <spec file>` (spec B decision 3, the plan's R3): the program of every pane the board
//! starts. It reads its spec, checks the spec is the one its token names and that the pane it runs in is the one the
//! spec was written for, then becomes the spec's program. This module holds the spec and its checks; nothing here
//! starts a process.

use std::path::Path;

use serde_json::{Value, json};

use crate::session::quote;

/// What a pane the board starts runs: its program and arguments, the pane it was written for (on which server), and
/// the session core the program works on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub nonce: String,
    /// The multiplexer pane id (`%3`), on the server at `socket`: `mark` runs the program only in that pane.
    pub pane: String,
    pub socket: String,
    /// The session's own core (`HC_SESSION`), or none for the user's `default`.
    pub core: Option<String>,
    /// `default` only (no `core`): the `HC_SOCKET` its record holds, the one the user exported when it was first
    /// opened.
    pub hc_socket: Option<String>,
    pub argv: Vec<String>,
}

impl Spec {
    pub fn to_json(&self) -> Value {
        json!({"nonce": self.nonce, "pane": self.pane, "socket": self.socket, "core": self.core,
            "hcSocket": self.hc_socket, "argv": self.argv})
    }

    pub fn from_json(v: &Value) -> Option<Spec> {
        let argv: Vec<String> = v["argv"]
            .as_array()?
            .iter()
            .map(|a| a.as_str().map(String::from))
            .collect::<Option<_>>()?;
        let core = match &v["core"] {
            Value::Null => None,
            Value::String(c) if crate::session::is_core_name(c) => Some(c.clone()),
            _ => return None,
        };
        // A socket only for `default`, never beside a core, never empty.
        let hc_socket = match v.get("hcSocket") {
            None | Some(Value::Null) => None,
            Some(Value::String(h)) if core.is_none() && !h.is_empty() => Some(h.clone()),
            Some(_) => return None,
        };
        Some(Spec {
            nonce: v["nonce"].as_str()?.to_string(),
            pane: v["pane"].as_str()?.to_string(),
            socket: v["socket"].as_str().filter(|s| !s.is_empty())?.to_string(),
            core,
            hc_socket,
            argv,
        })
    }
}

/// Where `mark` runs: its pane (`TMUX_PANE`) and the server socket of that pane (the first field of `TMUX`, which
/// tmux and rmux both set). A pane id alone names a pane only on one server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place<'a> {
    pub pane: &'a str,
    pub socket: &'a str,
}

/// Why `mark` refuses to run: the spec is not the one its token names under this state root (its exact path, or its
/// own token), or this is not the pane and server it was written for, or it has no program. None: run it.
pub fn refusal(
    nonce: &str,
    path: &Path,
    state_root: &Path,
    spec: Option<&Spec>,
    place: Option<Place<'_>>,
) -> Option<&'static str> {
    if !quote::is_nonce(nonce) {
        return Some("the pane token is not one");
    }
    if quote::spec_path(state_root, nonce).as_deref() != Some(path) {
        return Some("the spec file is not the token's");
    }
    let Some(spec) = spec else {
        return Some("the spec file is not readable");
    };
    if spec.nonce != nonce {
        return Some("the spec names another token");
    }
    if place
        != Some(Place {
            pane: &spec.pane,
            socket: &spec.socket,
        })
    {
        return Some("this is not the pane the spec was written for");
    }
    if spec.argv.is_empty() {
        return Some("the spec has no program");
    }
    None
}

/// The program's environment: `vars` without any inherited `HC_*`, then the spec's own core, or for `default` the
/// recorded `HC_SOCKET` (as a session's hc calls get it).
pub fn program_env(
    spec: &Spec,
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let mut out: Vec<_> = vars
        .into_iter()
        .filter(|(k, _)| !crate::session::hcenv::is_hc(k))
        .collect();
    if let Some(core) = &spec.core {
        out.push(("HC_SESSION".into(), core.into()));
    } else if let Some(socket) = &spec.hc_socket {
        out.push(("HC_SOCKET".into(), socket.into()));
    }
    out
}

#[cfg(unix)]
const NOT_PRIVATE: &str = "the spec file is not a private file";

/// The spec at `path` (the token's, under `state_root`), read only through a handle that is that very file: the
/// `specs` folder a real folder (never a link), the file opened without following a link at its name, and the open
/// handle (fstat, never a second lookup by name) a regular file of this user that no group or other user may write.
/// `Ok(None)` when there is none or it is not a spec; `Err` with why when it is not a private file.
#[cfg(unix)]
fn read_spec(state_root: &Path, path: &Path) -> Result<Option<Spec>, &'static str> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    match std::fs::symlink_metadata(state_root.join("specs")) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err("the specs folder is a link or not a folder"),
        Err(_) => return Ok(None),
    }
    // O_NONBLOCK: a FIFO at the name opens at once, and fails the regular-file check below.
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Err(NOT_PRIVATE),
        Err(_) => return Ok(None),
    };
    let meta = file.metadata().map_err(|_| NOT_PRIVATE)?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o022 != 0 {
        return Err(NOT_PRIVATE);
    }
    // An extended ACL (macOS: any ACE; Linux: a named user or group, a mask or a default) can let another user write
    // a file whose mode bits say it is private: any extended entry refuses, and an ACL that cannot be read refuses.
    // Read by the path the handle was opened from, after the open refused a final link.
    match crate::state::acl::read(path) {
        Ok(acl) if !acl.extended => {}
        _ => return Err(NOT_PRIVATE),
    }
    let max = crate::state::fs::STATE_MAX;
    let mut bytes = Vec::new();
    if file.take(max + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > max {
        return Ok(None);
    }
    Ok(serde_json::from_slice(&bytes)
        .ok()
        .and_then(|v| Spec::from_json(&v)))
}

/// shortcut: Windows has no `mark` entry yet (`main` is Unix only), so its spec is read by name, with no link or
/// owner check; the Windows entry needs its own private read before it is wired.
#[cfg(not(unix))]
fn read_spec(_state_root: &Path, path: &Path) -> Result<Option<Spec>, &'static str> {
    Ok(crate::state::fs::read_json(path)
        .ok()
        .flatten()
        .and_then(|v| Spec::from_json(&v)))
}

/// `mark <nonce> <spec>`: the spec path checked against this state root before it is read, the spec read through
/// a private handle (`read_spec`) and checked, then run in place of this process by `exec` (which returns only on
/// failure) with its own environment.
/// `None` for anything else; otherwise the exit code of a refusal or a failed exec, with what to say.
pub fn main_with(
    args: &[String],
    state_root: &Path,
    place: Option<Place<'_>>,
    exec: impl FnOnce(&Spec) -> std::io::Error,
) -> Option<(i32, String)> {
    let [verb, nonce, path] = args else {
        return None;
    };
    if verb != "mark" {
        return None;
    }
    let path = Path::new(path);
    // The path first: nothing is read outside this state root's specs.
    if quote::spec_path(state_root, nonce).as_deref() != Some(path) {
        return Some((2, "mux-agent mark: the spec file is not the token's".into()));
    }
    let spec = match read_spec(state_root, path) {
        Ok(spec) => spec,
        Err(why) => return Some((2, format!("mux-agent mark: {why}"))),
    };
    if let Some(why) = refusal(nonce, path, state_root, spec.as_ref(), place) {
        return Some((2, format!("mux-agent mark: {why}")));
    }
    let spec = spec.expect("checked");
    let error = exec(&spec);
    Some((
        127,
        format!("mux-agent mark: {} did not start: {error}", spec.argv[0]),
    ))
}

/// The process entry: `mark <nonce> <spec>` in this pane, on this pane's server, under this user's state root; its
/// program found on PATH when it names no folder, then run in place of this process with the session's environment.
/// `None` for anything else.
#[cfg(unix)]
pub fn main(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("mark") {
        return None;
    }
    let env = crate::ctx::Env::from_os(std::env::vars_os());
    let root = crate::state::root::root(&env, crate::state::root::HOST).ok();
    let pane = std::env::var("TMUX_PANE").ok();
    // The server's socket as the multiplexer gave it to the pane (RMUX, else TMUX), checked as the board checks it.
    let socket = crate::mux::endpoint(&env, crate::state::root::OsKind::Unix).map(|e| e.socket);
    let place = match (&pane, &socket) {
        (Some(pane), Some(socket)) => Some(Place { pane, socket }),
        _ => None,
    };
    let Some(root) = root else {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "mux-agent mark: no state root");
        return Some(2);
    };
    let (code, why) = main_with(args, &root, place, |spec| {
        let env = program_env(spec, std::env::vars_os());
        let path_var = env
            .iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v.to_string_lossy().into_owned())
            .unwrap_or_default();
        let program = Path::new(&spec.argv[0]);
        let found = if program.components().count() > 1 {
            Some(program.to_path_buf())
        } else {
            crate::mux::find_on_path(&spec.argv[0], &path_var)
        };
        match found {
            Some(path) => crate::spawn::replace_env(&path, &spec.argv[1..], &env),
            None => std::io::Error::new(std::io::ErrorKind::NotFound, "not on PATH"),
        }
    })?;
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{why}");
    Some(code)
}

#[cfg(test)]
mod place_tests {
    use super::*;
    use std::path::PathBuf;

    fn n() -> String {
        format!("swn-{}", "d".repeat(32))
    }

    fn spec() -> Spec {
        Spec {
            nonce: n(),
            pane: "%3".into(),
            socket: "/tmp/tmux-501/srv".into(),
            core: Some("sw-0123abcd".into()),
            hc_socket: None,
            argv: vec!["hc".into(), "attach".into(), "t1".into()],
        }
    }

    // The pane is a server's pane: the same %3 on another server is not the spec's pane.
    #[test]
    fn mark_runs_only_on_its_own_server_and_pane() {
        let root = PathBuf::from("/state");
        let path = root.join("specs").join(format!("{}.json", n()));
        let here = Place {
            pane: "%3",
            socket: "/tmp/tmux-501/srv",
        };
        assert_eq!(refusal(&n(), &path, &root, Some(&spec()), Some(here)), None);
        let other = Place {
            pane: "%3",
            socket: "/tmp/tmux-501/other",
        };
        assert_eq!(
            refusal(&n(), &path, &root, Some(&spec()), Some(other)),
            Some("this is not the pane the spec was written for")
        );
    }

    // Only the spec under this state root: a `<token>.json` under any other `specs` folder is refused.
    #[test]
    fn mark_takes_only_the_spec_under_its_own_state_root() {
        let root = PathBuf::from("/state");
        let here = Place {
            pane: "%3",
            socket: "/tmp/tmux-501/srv",
        };
        let elsewhere = PathBuf::from("/other/specs").join(format!("{}.json", n()));
        assert_eq!(
            refusal(&n(), &elsewhere, &root, Some(&spec()), Some(here)),
            Some("the spec file is not the token's")
        );
    }

    // The program's environment is the session's: every inherited HC_* dropped, then only its own core.
    #[test]
    fn the_program_gets_only_its_sessions_core() {
        let inherited: Vec<(std::ffi::OsString, std::ffi::OsString)> = [
            ("PATH", "/bin"),
            ("HC_SOCKET", "/elsewhere/h.sock"),
            ("HC_SESSION", "other"),
            ("HC_TERMINAL_ID", "t9"),
        ]
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect();
        let env = program_env(&spec(), inherited);
        let hc: Vec<_> = env
            .iter()
            .filter(|(k, _)| crate::session::hcenv::is_hc(k))
            .collect();
        assert_eq!(hc, [&("HC_SESSION".into(), "sw-0123abcd".into())]);
        assert!(env.iter().any(|(k, v)| k == "PATH" && v == "/bin"));
    }
}

#[cfg(test)]
mod socket_tests {
    use super::*;
    use std::ffi::OsString;

    fn default_spec() -> Spec {
        Spec {
            nonce: format!("swn-{}", "e".repeat(32)),
            pane: "%3".into(),
            socket: "/tmp/tmux-501/srv".into(),
            core: None,
            hc_socket: Some("/run/u/h.sock".into()),
            argv: vec!["hc".into()],
        }
    }

    // A default spec carries the HC_SOCKET recorded for `default`: its program gets that one, and every inherited
    // HC_* is dropped. A named session's spec never carries a socket (it has its own core).
    #[test]
    fn a_default_spec_gives_its_program_the_recorded_socket() {
        let inherited: Vec<(OsString, OsString)> = [
            ("PATH", "/bin"),
            ("HC_SOCKET", "/elsewhere/h.sock"),
            ("HC_SESSION", "other"),
        ]
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect();
        let env = program_env(&default_spec(), inherited.clone());
        let hc: Vec<_> = env
            .iter()
            .filter(|(k, _)| crate::session::hcenv::is_hc(k))
            .collect();
        assert_eq!(hc, [&("HC_SOCKET".into(), "/run/u/h.sock".into())]);
        let mut none = default_spec();
        none.hc_socket = None;
        assert!(
            program_env(&none, inherited)
                .iter()
                .all(|(k, _)| !crate::session::hcenv::is_hc(k))
        );
        // Round trip, and a socket beside a core is no spec.
        assert_eq!(
            Spec::from_json(&default_spec().to_json()),
            Some(default_spec())
        );
        let mut both = default_spec().to_json();
        both["core"] = "sw-0123abcd".into();
        assert_eq!(Spec::from_json(&both), None, "a core and a socket");
        let mut empty = default_spec().to_json();
        empty["hcSocket"] = "".into();
        assert_eq!(Spec::from_json(&empty), None, "an empty socket");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const SOCKET: &str = "/tmp/tmux-501/srv";

    fn spec(nonce: &str) -> Spec {
        Spec {
            nonce: nonce.into(),
            pane: "%3".into(),
            socket: SOCKET.into(),
            core: None,
            hc_socket: None,
            argv: vec!["hc".into(), "attach".into(), "t1".into()],
        }
    }

    fn at(pane: &str) -> Option<Place<'_>> {
        Some(Place {
            pane,
            socket: SOCKET,
        })
    }

    #[test]
    fn a_spec_round_trips() {
        let mut s = spec("swn-0");
        assert_eq!(Spec::from_json(&s.to_json()), Some(s.clone()));
        s.core = Some("sw-0123abcd".into());
        assert_eq!(Spec::from_json(&s.to_json()), Some(s));
        assert_eq!(
            Spec::from_json(&json!({"nonce": "n", "pane": "%1", "socket": "/s", "argv": [1]})),
            None
        );
        assert_eq!(
            Spec::from_json(&json!({"nonce": "n", "pane": "%1", "argv": []})),
            None,
            "no socket"
        );
        assert_eq!(
            Spec::from_json(
                &json!({"nonce": "n", "pane": "%1", "socket": "/s", "core": "x", "argv": []})
            ),
            None,
            "a core that is not a session's"
        );
    }

    #[test]
    fn mark_runs_only_its_own_spec_in_its_own_pane() {
        let n = format!("swn-{}", "b".repeat(32));
        let root = PathBuf::from("/s");
        let path = root.join("specs").join(format!("{n}.json"));
        let s = spec(&n);
        assert_eq!(refusal(&n, &path, &root, Some(&s), at("%3")), None);
        assert_eq!(
            refusal("swn-x", &path, &root, Some(&s), at("%3")),
            Some("the pane token is not one")
        );
        let other = root.join("specs/other.json");
        assert_eq!(
            refusal(&n, &other, &root, Some(&s), at("%3")),
            Some("the spec file is not the token's")
        );
        assert_eq!(
            refusal(&n, &path, &root, None, at("%3")),
            Some("the spec file is not readable")
        );
        let mut wrong = s.clone();
        wrong.nonce = format!("swn-{}", "c".repeat(32));
        assert_eq!(
            refusal(&n, &path, &root, Some(&wrong), at("%3")),
            Some("the spec names another token")
        );
        assert_eq!(
            refusal(&n, &path, &root, Some(&s), at("%4")),
            Some("this is not the pane the spec was written for")
        );
        assert_eq!(
            refusal(&n, &path, &root, Some(&s), None),
            Some("this is not the pane the spec was written for")
        );
        let mut empty = s.clone();
        empty.argv.clear();
        assert_eq!(
            refusal(&n, &path, &root, Some(&empty), at("%3")),
            Some("the spec has no program")
        );
    }

    #[test]
    fn main_runs_the_checked_program_or_says_why_not() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("mxm-{}", crate::util::hex_id().unwrap()));
        std::fs::create_dir_all(root.join("specs")).unwrap();
        let n = format!("swn-{}", "d".repeat(32));
        let path = root.join("specs").join(format!("{n}.json"));
        std::fs::write(&path, spec(&n).to_json().to_string()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let p = path.to_str().unwrap();
        let mut ran = None;
        let out = main_with(&args(&["mark", &n, p]), &root, at("%3"), |s| {
            ran = Some(s.argv.clone());
            std::io::Error::other("no such program")
        });
        assert_eq!(ran.as_deref(), Some(&spec(&n).argv[..]));
        assert_eq!(out.map(|(c, _)| c), Some(127));
        let refused = main_with(&args(&["mark", &n, p]), &root, at("%9"), |_| unreachable!());
        assert_eq!(refused.map(|(c, _)| c), Some(2));
        // A spec outside this state root is refused before it is read.
        let outside = std::env::temp_dir().join("specs").join(format!("{n}.json"));
        let refused = main_with(
            &args(&["mark", &n, outside.to_str().unwrap()]),
            &root,
            at("%3"),
            |_| unreachable!(),
        );
        assert_eq!(refused.map(|(c, _)| c), Some(2));
        assert_eq!(
            main_with(&args(&["board"]), &root, None, |_| unreachable!()),
            None
        );
        assert_eq!(
            main_with(&args(&["mark", &n]), &root, None, |_| unreachable!()),
            None
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

// The spec is read only through a handle that is the token's own file: never through a link at its name or at the
// specs folder, never a file another user owns or anyone else may write. Each is refused before any exec.
#[cfg(all(test, unix))]
mod open_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    const SOCKET: &str = "/tmp/tmux-501/srv";

    struct Root(PathBuf);
    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn root() -> Root {
        let r = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("mxo-{}", crate::util::hex_id().unwrap()));
        std::fs::create_dir_all(r.join("specs")).unwrap();
        Root(r)
    }

    fn n() -> String {
        format!("swn-{}", "9".repeat(32))
    }

    fn write_spec(file: &Path) {
        let spec = Spec {
            nonce: n(),
            pane: "%3".into(),
            socket: SOCKET.into(),
            core: None,
            hc_socket: None,
            argv: vec!["/bin/true".into()],
        };
        std::fs::write(file, spec.to_json().to_string()).unwrap();
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn run(root: &Path) -> Option<(i32, String)> {
        let path = quote::spec_path(root, &n()).unwrap();
        let args = ["mark".to_string(), n(), path.to_str().unwrap().to_string()];
        let here = Some(Place {
            pane: "%3",
            socket: SOCKET,
        });
        main_with(&args, root, here, |_| {
            panic!("exec ran a spec that was refused")
        })
    }

    #[test]
    fn a_spec_that_is_a_link_is_refused() {
        let r = root();
        let elsewhere = r.0.join("elsewhere.json");
        write_spec(&elsewhere);
        std::os::unix::fs::symlink(&elsewhere, quote::spec_path(&r.0, &n()).unwrap()).unwrap();
        let (code, why) = run(&r.0).unwrap();
        assert_eq!(code, 2, "{why}");
        assert!(why.contains("not a private file"), "{why}");
    }

    #[test]
    fn a_specs_folder_that_is_a_link_is_refused() {
        let r = root();
        let real = r.0.join("real-specs");
        std::fs::create_dir_all(&real).unwrap();
        write_spec(&real.join(format!("{}.json", n())));
        std::fs::remove_dir_all(r.0.join("specs")).unwrap();
        std::os::unix::fs::symlink(&real, r.0.join("specs")).unwrap();
        let (code, why) = run(&r.0).unwrap();
        assert_eq!(code, 2, "{why}");
        assert!(why.contains("specs folder"), "{why}");
    }

    #[test]
    fn a_spec_others_may_write_is_refused() {
        let r = root();
        let path = quote::spec_path(&r.0, &n()).unwrap();
        write_spec(&path);
        for mode in [0o620, 0o602] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            let (code, why) = run(&r.0).unwrap();
            assert_eq!(code, 2, "{mode:o}: {why}");
            assert!(why.contains("not a private file"), "{mode:o}: {why}");
        }
        // The same file, private again: run.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        // macOS: a 0600 spec whose ACL lets another user write it is not private either: refused.
        #[cfg(target_os = "macos")]
        {
            crate::state::private_unix::tests::chmod_a(&path, "everyone allow write");
            let (code, why) = run(&r.0).unwrap();
            assert_eq!(code, 2, "an ACL: {why}");
            assert!(why.contains("not a private file"), "an ACL: {why}");
            let status = std::process::Command::new("/bin/chmod")
                .args(["-N"])
                .arg(&path)
                .status()
                .unwrap();
            assert!(status.success(), "chmod -N");
        }
        let path_s = path.to_str().unwrap().to_string();
        let mut ran = false;
        let here = Some(Place {
            pane: "%3",
            socket: SOCKET,
        });
        let out = main_with(&["mark".into(), n(), path_s], &r.0, here, |_| {
            ran = true;
            std::io::Error::other("not run")
        });
        assert!(ran, "{out:?}");
    }
}
