//! The private environment of test spawns: the child sees no inherited HC_* variable, and a private HOME,
//! XDG_RUNTIME_DIR and HC_SESSION.

#[path = "support/private_env.rs"]
mod private_env;

#[path = "native/mod.rs"]
mod native;

use private_env::{fixture_dir, private_env};
use std::process::Command;

// A test's in-process context (`native::ctx`) locks under the root its children get from `private_env`, so a parent's
// sweep and its child's report take one lock root (the inherited gate root, else the fixture's `<dir>/locks`).
#[test]
fn the_native_context_locks_under_the_root_its_children_get() {
    let dir = fixture_dir("mxit-");
    let ctx = native::ctx(&dir.join("state"));
    assert_eq!(
        ctx.env
            .get(mux_agent::state::lock::TEST_LOCKS)
            .map(std::path::PathBuf::from),
        Some(private_env::test_locks(&dir))
    );
    // The rest of its environment is the private one too: no profile, XDG, hc, multiplexer or state variable of the
    // runner, a private HOME and XDG_RUNTIME_DIR, and its home is the private HOME.
    let home = dir.join("home");
    assert_eq!(ctx.home, home);
    assert_eq!(ctx.env.get("HOME"), home.to_str());
    assert_eq!(ctx.env.get("XDG_RUNTIME_DIR"), dir.join("run").to_str());
    let kept: Vec<&str> = ctx
        .env
        .iter()
        .map(|(k, _)| k)
        .filter(|k| private_env::ruled_out(k))
        .filter(|k| !["HOME", "XDG_RUNTIME_DIR", "HC_SESSION"].contains(k))
        .collect();
    assert_eq!(kept, Vec::<&str>::new());
}

/// Set only on the copy of a test `rerun` starts: that copy runs the test's body.
const RERUN: &str = "MUX_PRIVATE_ENV_RERUN";

/// Runs `test` again in a child copy of this binary with `vars` in its environment, so the test sees them inherited
/// without this process changing its own environment (other tests of this binary run in parallel); panics unless that
/// copy ran it and it passed.
fn rerun(test: &str, vars: &[(&str, &str)]) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(RERUN, "1")
        .envs(vars.iter().copied())
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success() && text.contains("1 passed"),
        "{test}: {text}"
    );
}

/// The variables `private_env` removes besides HC_*, which must be gone in every case (mux-agent reads them so).
const ENDPOINTS: [&str; 5] = [
    "TMUX",
    "TMUX_PANE",
    "RMUX",
    "MUX_AGENTS_STATE",
    "CLAUDE_JOB_DIR",
];

#[test]
fn the_private_env_drops_an_inherited_hc_socket_and_session() {
    if std::env::var_os(RERUN).is_none() {
        // Inherited: an HC_* name the helper never saw given, and multiplexer endpoints in mixed case.
        return rerun(
            "the_private_env_drops_an_inherited_hc_socket_and_session",
            &[
                ("HC_INHERITED_PROBE", "inherited"),
                ("hc_terminal_id", "inherited"),
                ("tmux", "/elsewhere/lower,1,0"),
                ("Tmux_Pane", "%9"),
                ("rmux", "/elsewhere/r"),
            ],
        );
    }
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
        .env("TMUX", "/elsewhere/default,1,0")
        .env("tmux_pane", "%1")
        .env("Rmux", "/elsewhere/given")
        .env("mux_agents_state", "/elsewhere/state")
        .env("Claude_Job_Dir", "/elsewhere/job");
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
    let endpoints: Vec<_> = vars
        .iter()
        .filter(|(k, _)| ENDPOINTS.iter().any(|e| e.eq_ignore_ascii_case(k)))
        .collect();
    assert_eq!(endpoints, Vec::<&(&str, &str)>::new());
}

// The lock root a child takes: an inherited absolute root wins (a gate names one for its whole run); else, or for a
// relative one, `<dir>/locks` with `dir` resolved, so a fixture reached through a link (macOS /tmp) is not refused.
#[cfg(unix)]
#[test]
fn the_lock_root_is_the_inherited_absolute_one_else_the_resolved_fixture() {
    use private_env::locks_for;
    use std::path::Path;
    let dir = fixture_dir("mxit-");
    std::fs::create_dir(dir.join("real")).unwrap();
    std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
    let resolved = std::fs::canonicalize(dir.join("real"))
        .unwrap()
        .join("locks");
    assert_eq!(locks_for(None, &dir.join("link")), resolved);
    let relative = std::ffi::OsStr::new("relative/locks");
    assert_eq!(locks_for(Some(relative), &dir.join("link")), resolved);
    let gate = std::ffi::OsStr::new("/gate/locks");
    assert_eq!(
        locks_for(Some(gate), &dir.join("link")),
        Path::new("/gate/locks")
    );
}

/// `<passwd home of the effective uid>/.local/state/mux-agents/locks`, as a release build resolves it: read only.
#[cfg(all(unix, feature = "test-panic"))]
fn real_lock_root() -> std::path::PathBuf {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: an all-zero passwd is a valid out value; getpwuid_r fills it from `buf`.
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    // SAFETY: `pwd`, `buf` (with its length) and `found` are valid for the call.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut found,
        )
    };
    assert!(rc == 0 && !found.is_null() && !pwd.pw_dir.is_null());
    // SAFETY: pw_dir points at a NUL-terminated string inside `buf`, still live.
    let home = unsafe { CStr::from_ptr(pwd.pw_dir) };
    std::path::Path::new(std::ffi::OsStr::from_bytes(home.to_bytes()))
        .join(".local/state/mux-agents/locks")
}

// A test run writes nothing under the account's real lock root: a `goal-keeper` child given the private env (it takes
// its core's lock outside any multiplexer) and an in-process lock both lock under the private root. Each key is new
// to this run, so its file is looked up by name in the real folder (read only): other runs may add files there.
#[cfg(all(unix, feature = "test-panic"))]
#[test]
fn a_test_run_locks_nothing_under_the_real_lock_root() {
    if std::env::var_os(RERUN).is_none() {
        // As under a gate, which names one absolute root for its whole run: the child and the check both use it.
        let gate = fixture_dir("mxit-").join("gate-locks");
        rerun(
            "a_test_run_locks_nothing_under_the_real_lock_root",
            &[(mux_agent::state::lock::TEST_LOCKS, gate.to_str().unwrap())],
        );
    }
    let real = real_lock_root();
    let core = format!("mt-{}", mux_agent::util::hex_id().unwrap());
    let keeper = mux_agent::goals::keeper_spec::lock_key(&core);
    let dir = fixture_dir("mxit-");
    let mut c = Command::new(env!("CARGO_BIN_EXE_mux-agent"));
    private_env(&mut c, &dir);
    // The root the child is given (the inherited gate root, else `<dir>/locks`): both halves check this one.
    let private = c
        .get_envs()
        .find(|(k, _)| *k == mux_agent::state::lock::TEST_LOCKS)
        .and_then(|(_, v)| v)
        .map(std::path::PathBuf::from)
        .expect("private_env names the lock root");
    assert!(private.is_absolute(), "{private:?}");
    let out = c
        .args(["goal-keeper", &core])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let lock = |root: &std::path::Path, key: &str| mux_agent::state::lock::lock_path(root, key);
    assert!(
        lock(&private, &keeper).is_file(),
        "the keeper did not lock under {private:?}"
    );
    assert!(!lock(&real, &keeper).exists());

    let key = format!("private-env|{}", mux_agent::util::hex_id().unwrap());
    let ctx = |env: mux_agent::ctx::Env| mux_agent::ctx::Ctx {
        env,
        pid: std::process::id(),
        cwd: dir.clone(),
        home: dir.join("home"),
        state_root: dir.join("state"),
        exe: std::env::current_exe().unwrap_or_default(),
        os: mux_agent::proc::host(),
        mux: std::cell::RefCell::new(None),
        member_mux: std::cell::RefCell::new(mux_agent::mux::MemberMux::Caller),
        hc: Box::new(mux_agent::hc::NativeHc),
        clock: Box::new(mux_agent::ctx::SystemClock),
        admitted: false,
        tty: false,
    };
    let named = ctx(mux_agent::ctx::Env::from_pairs([(
        mux_agent::state::lock::TEST_LOCKS,
        private.to_str().unwrap(),
    )]));
    assert_eq!(
        mux_agent::state::lock::with_lock(&named, &key, || Ok(7)),
        Ok(7)
    );
    assert!(lock(&private, &key).is_file());
    // Without the named root a test build refuses: it never falls back to the real one.
    let bare = ctx(mux_agent::ctx::Env::default());
    let refused = mux_agent::state::lock::with_lock(&bare, &key, || Ok(())).unwrap_err();
    assert_eq!((refused.code, refused.check), (1, "state"));
    assert!(!lock(&real, &key).exists());
}

/// The planted caller variables the one private-env rule removes, in mixed case: profile, XDG, hc, multiplexer and
/// state variables of the caller.
#[cfg(unix)]
const PLANTED: [(&str, &str); 12] = [
    ("XDG_STATE_HOME", "/elsewhere/state"),
    ("xdg_config_home", "/elsewhere/config"),
    ("USERPROFILE", "/elsewhere/profile"),
    ("LocalAppData", "/elsewhere/local"),
    ("APPDATA", "/elsewhere/roaming"),
    ("HC_SOCKET", "/elsewhere/h.sock"),
    ("hc_terminal_id", "t9"),
    ("tmux", "/elsewhere/t,1,0"),
    ("Rmux", "/elsewhere/r"),
    ("MUX_AGENTS_STATE", "/elsewhere/mux-state"),
    ("claude_job_dir", "/elsewhere/job"),
    ("MUX_AGENTS_BIN", "/elsewhere/bin"),
];

/// What a child printed by `pwd -P; env`: its folder and the planted names that survived.
#[cfg(unix)]
fn seen(out: std::process::Output) -> (String, Vec<String>, Vec<(String, String)>) {
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let mut lines = text.lines();
    let cwd = lines.next().unwrap_or_default().to_string();
    let vars: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let survived = PLANTED
        .iter()
        .filter(|(p, _)| vars.iter().any(|(k, _)| k.eq_ignore_ascii_case(p)))
        .map(|(p, _)| p.to_string())
        .collect();
    (cwd, survived, vars)
}

// One rule, two runners: the shell `private_run` (tests/support/private-env.sh, which every script sources) and the
// Rust `private_env` drop the same caller variables in any case, set HOME and XDG_RUNTIME_DIR to the private folder,
// and start the child in the private HOME.
#[cfg(unix)]
#[test]
fn the_shell_and_rust_runners_apply_one_private_env_rule() {
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/private-env.sh");
    let show = "pwd -P; /usr/bin/env";
    let shell_dir = fixture_dir("mxit-");
    let mut shell = Command::new("/bin/sh");
    shell
        .arg("-c")
        .arg(". \"$1\" && private_run \"$2\" /bin/sh -c \"$3\"")
        .arg("sh")
        .arg(&script)
        .arg(&shell_dir)
        .arg(show)
        .envs(PLANTED.iter().copied());
    let rust_dir = fixture_dir("mxit-");
    let mut rust = Command::new("/bin/sh");
    rust.envs(PLANTED.iter().copied());
    private_env(&mut rust, &rust_dir);
    rust.arg("-c").arg(show);
    for (name, out, dir) in [
        ("shell", shell.output().unwrap(), &shell_dir),
        ("rust", rust.output().unwrap(), &rust_dir),
    ] {
        let (cwd, survived, vars) = seen(out);
        let get = |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let home = dir.join("home").display().to_string();
        assert_eq!(survived, Vec::<String>::new(), "{name}");
        assert_eq!(get("HOME").as_deref(), Some(home.as_str()), "{name}");
        assert_eq!(
            get("XDG_RUNTIME_DIR"),
            Some(dir.join("run").display().to_string()),
            "{name}"
        );
        assert_eq!(cwd, home, "{name}: the child starts in the private HOME");
    }
}

// The fixture folder and its private folders are 0700 whatever the caller's umask: the lock walk refuses a parent
// others can write.
#[cfg(unix)]
#[test]
fn a_fixture_folder_is_private_whatever_the_umask() {
    use std::os::unix::fs::PermissionsExt;
    if std::env::var_os(RERUN).is_none() {
        // A copy of this test under umask 0002, the common default that leaves folders group-writable.
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg("umask 0002 && exec \"$0\" --exact a_fixture_folder_is_private_whatever_the_umask --test-threads=1")
            .arg(std::env::current_exe().unwrap())
            .env(RERUN, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        return;
    }
    let dir = fixture_dir("mxit-");
    let mut c = Command::new("/usr/bin/true");
    private_env(&mut c, &dir);
    for folder in [dir.clone(), dir.join("home"), dir.join("run")] {
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{folder:?}");
    }
}
