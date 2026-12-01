#![cfg(feature = "live")]
#[path = "support/bounded.rs"]
mod bounded;
#[path = "support/private_core.rs"]
mod private_core;
#[path = "support/teardown.rs"]
mod teardown;
use private_core::PrivateCore;
use teardown::Root;
// The hc version probe `installed` runs through the library is a start too: it waits for the harness's start lock,
// so its pipe is never open while a child that lives on starts.
#[test]
fn the_installed_probe_waits_for_the_start_lock() {
    let held = bounded::spawning();
    let (tx, rx) = std::sync::mpsc::channel();
    let probe = std::thread::spawn(move || tx.send(PrivateCore::installed()).unwrap());
    assert!(
        rx.recv_timeout(std::time::Duration::from_millis(500))
            .is_err(),
        "the hc probe ran while the start lock was held"
    );
    drop(held);
    let bin = rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the hc probe never ran");
    assert!(bin.is_file(), "{bin:?}");
    probe.join().unwrap();
}
#[test]
fn core_environment_is_private() {
    let root = Root::make("mxc-");
    let d = root.path().to_path_buf();
    let a = PrivateCore::new("fake".into(), &d.join("a"), "private-path".as_ref());
    let b = PrivateCore::new("fake".into(), &d.join("b"), "private-path".as_ref());
    let mut c = a.command(&[]);
    c.env("HC_TERMINAL_ID", "ambient")
        .env("HC_SOCKET", "ambient")
        .env("TMUX", "ambient");
    a.apply(&mut c);
    let vars: std::collections::BTreeMap<_, _> = c.get_envs().collect();
    assert_eq!(
        vars[std::ffi::OsStr::new("HOME")],
        Some(d.join("a").join("home").as_os_str())
    );
    for home in ["HOME", "USERPROFILE"] {
        let home = std::path::Path::new(vars[std::ffi::OsStr::new(home)].unwrap());
        for (key, sub) in [("APPDATA", "Roaming"), ("LOCALAPPDATA", "Local")] {
            let folder = std::path::Path::new(vars[std::ffi::OsStr::new(key)].unwrap());
            assert_eq!(folder, home.join("AppData").join(sub), "{key}");
            assert!(folder.is_dir(), "{key} must exist");
        }
    }
    // Every HC_* of the caller is dropped, and the core is found by its private runtime folder alone.
    for gone in ["HC_TERMINAL_ID", "HC_SOCKET", "TMUX"] {
        assert!(!vars.contains_key(std::ffi::OsStr::new(gone)), "{gone}");
    }
    assert!(!a.env.iter().any(|(k, _)| *k == "HC_SOCKET"));
    assert_ne!(
        a.env.iter().find(|(k, _)| *k == "HC_SESSION"),
        b.env.iter().find(|(k, _)| *k == "HC_SESSION")
    );
    drop((a, b));
    assert_eq!(root.release(), teardown::Verdict::Gone);
}
#[test]
fn core_environment_keys_are_allowlisted() {
    use std::collections::BTreeSet;

    let root = Root::make("mxc-");
    let core = PrivateCore::new("fake".into(), root.path(), "private-path".as_ref());
    let keys: BTreeSet<_> = core.env.iter().map(|(key, _)| *key).collect();
    let expected: BTreeSet<_> = [
        "USER",
        "USERNAME",
        "LOGNAME",
        "LANG",
        "SystemRoot",
        "ComSpec",
        "SystemDrive",
        "windir",
        "ProgramData",
        "ALLUSERSPROFILE",
        "PUBLIC",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "CommonProgramFiles",
        "PATHEXT",
        "OS",
        "PROCESSOR_ARCHITECTURE",
        "NUMBER_OF_PROCESSORS",
        "COMPUTERNAME",
        "USERDOMAIN",
        "RMUX_ALLOW_INTERNAL_DAEMON_IN_CALLER_JOB",
    ]
    .into_iter()
    .filter(|key| std::env::var_os(key).is_some())
    .chain([
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_RUNTIME_DIR",
        "TMPDIR",
        "TEMP",
        "TMP",
        "PATH",
        "HC_SESSION",
        "MUX_IT_DIR",
        "MUX_IT_ENTRY",
        "MUX_AGENTS_TEST_LOCKS",
    ])
    .collect();
    // Every lock a pane or core of this fixture takes is under its own root (or the gate's), never the real one.
    let locks = core.env.iter().find(|(k, _)| *k == "MUX_AGENTS_TEST_LOCKS");
    assert_eq!(
        locks.map(|(_, v)| std::path::PathBuf::from(v)),
        Some(private_core::private_env::test_locks(root.path()))
    );
    drop(core);
    assert_eq!(keys, expected);
}

#[test]
fn core_drop_spares_another_fixture() {
    let root = Root::make("mxc-");
    let d = root.path().to_path_buf();
    let bin = PrivateCore::installed();
    let path = std::env::var_os("PATH").unwrap();
    let mut sentinel = PrivateCore::new(bin.clone(), &d.join("s"), &path);
    sentinel.start();
    let mut victim = PrivateCore::new(bin, &d.join("v"), &path);
    victim.start();
    let probe = victim.command(&["server", "stop", "--json"]);
    assert!(
        std::panic::catch_unwind(move || {
            let _guard = victim;
            panic!("fixture failure");
        })
        .is_err()
    );
    assert_eq!(
        private_core::run(probe, &d.join("v")).unwrap()["stopped"],
        false
    );
    assert_eq!(
        private_core::run(
            sentinel.command(&["server", "stop", "--json"]),
            &d.join("s")
        )
        .unwrap()["stopped"],
        true
    );
    assert!(sentinel.stop());
    drop(sentinel);
    assert_eq!(root.release(), teardown::Verdict::Gone);
}

// A core crashed outright leaves its holder and the shell in it running, and nothing may signal them: the root's
// release starts a new core on the same private endpoint, which adopts them, and stops it through hc. Once released,
// nothing names the folder.
#[test]
fn a_crashed_cores_holder_is_ended_through_hc_at_release() {
    let root = Root::make("mxc-");
    let d = root.path().to_path_buf();
    let path = std::env::var_os("PATH").unwrap();
    let mut core = PrivateCore::new(PrivateCore::installed(), &d, &path);
    core.start();
    let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
    private_core::run(core.command(&["run", "--bg", "--json", "--", shell]), &d).expect("a shell");
    core.kill_hard_with(&[]);
    let host = mux_agent::proc::host();
    let names = |r: &mux_agent::proc::Row| {
        r.argv
            .iter()
            .flatten()
            .any(|a| teardown::names_root(a, &d.to_string_lossy()))
    };
    assert!(
        host.table().unwrap().iter().any(names),
        "no holder outlived the core it ran under"
    );
    drop(core);
    assert_eq!(root.release(), teardown::Verdict::Gone);
    let left: Vec<_> = host
        .table()
        .unwrap()
        .into_iter()
        .filter(names)
        .map(|r| (r.pid, r.argv))
        .collect();
    assert!(
        left.is_empty(),
        "processes naming the fixture remain: {left:?}"
    );
}

// `still_listed` decides by identity, (pid, start) as read before the kill: the same pid and start is still listed, and
// so is that pid without a start (macOS lists a zombie not yet reaped without one); the pid with another start is
// another process that took the pid, and an absent pid is gone.
#[test]
fn still_listed_decides_by_pid_and_start() {
    use mux_agent::proc::Row;
    let row = |pid, start| Row {
        pid,
        ppid: 1,
        start,
        path: None,
        argv: None,
        image: None,
    };
    let table = [row(10, Some(100)), row(11, None), row(12, Some(999))];
    let killed = [
        (10, Some(100)),
        (11, Some(110)),
        (12, Some(120)),
        (13, Some(130)),
    ];
    assert_eq!(
        private_core::still_listed(&table, &killed),
        [(10, Some(100)), (11, Some(110))]
    );
    assert!(private_core::still_listed(&[], &killed).is_empty());
}

// `wait_gone_in` reads the table again until it lists none of the processes, and returns at its bound with those it
// still lists: never sooner, and never long after.
#[test]
fn wait_gone_in_polls_until_gone_or_its_bound() {
    use mux_agent::proc::Row;
    use std::time::{Duration, Instant};
    let me = Row {
        pid: 10,
        ppid: 1,
        start: Some(100),
        path: None,
        argv: None,
        image: None,
    };
    let mut reads = 0;
    let left = private_core::wait_gone_in(
        || {
            reads += 1;
            if reads < 3 {
                vec![me.clone()]
            } else {
                Vec::new()
            }
        },
        &[(10, Some(100))],
        Duration::from_secs(30),
    );
    assert_eq!((left, reads), (Vec::new(), 3));
    let begun = Instant::now();
    let left = private_core::wait_gone_in(
        || vec![me.clone()],
        &[(10, Some(100))],
        Duration::from_millis(300),
    );
    let took = begun.elapsed();
    assert_eq!(left, [(10, Some(100))]);
    assert!(
        took >= Duration::from_millis(300) && took < Duration::from_secs(30),
        "{took:?}"
    );
}

// A child that exited is not listed, even while this test still holds it (on Windows a `Child` keeps its process
// handle, and a pid still opens while any handle to its process is held): `listed`, which a kill's recovery uses, reads
// the process table, not whether the pid opens.
#[test]
fn an_exited_child_still_held_is_not_listed() {
    use std::time::{Duration, Instant};
    let root = Root::make("mxc-");
    let release = root.join("release-held.json");
    let mut hold = std::process::Command::new(env!("CARGO_BIN_EXE_mux-agent"));
    hold.arg("hold")
        .arg(&release)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = bounded::spawn(&mut hold, Duration::from_secs(120)).unwrap();
    let me = mux_agent::proc::host()
        .table()
        .unwrap()
        .iter()
        .find(|r| r.pid == child.id())
        .map(|r| (r.pid, r.start))
        .expect("the child is listed");
    assert!(
        private_core::listed(me.0, me.1),
        "a running child is listed"
    );
    std::fs::write(&release, "{}").unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < end, "the child did not exit");
        std::thread::sleep(Duration::from_millis(50));
    }
    // The table may list an exited process for a moment after its exit is seen: waited for, with the child held.
    let end = Instant::now() + Duration::from_secs(10);
    while private_core::listed(me.0, me.1) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !private_core::listed(me.0, me.1),
        "an exited child is not listed while it is still held"
    );
    drop(child);
    assert_eq!(root.release(), teardown::Verdict::Gone);
}

// On the real process table, on every OS: a child running this binary's `hold` is listed until it exits (its
// release file appears), then `wait_gone` returns, not before.
#[test]
fn wait_gone_returns_once_a_real_child_left_the_table() {
    use std::time::Duration;
    let root = Root::make("mxc-");
    let release = root.join("release.json");
    let mut hold = std::process::Command::new(env!("CARGO_BIN_EXE_mux-agent"));
    hold.arg("hold")
        .arg(&release)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = bounded::spawn(&mut hold, Duration::from_secs(120)).unwrap();
    let host = mux_agent::proc::host();
    let table = host.table().unwrap();
    let me = table
        .iter()
        .find(|r| r.pid == child.id())
        .map(|r| (r.pid, r.start))
        .expect("the child is listed");
    assert!(me.1.is_some(), "the child's start: {me:?}");
    let running =
        private_core::wait_gone_in(|| host.table().unwrap(), &[me], Duration::from_millis(300));
    assert_eq!(running, [me], "a running child is not gone");
    // Released only after a running read shows it listed; `wait_gone` must then outlast the release, whatever the clock.
    let released = release.clone();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(&released, "{}").unwrap();
    });
    private_core::wait_gone(&[me], Duration::from_secs(30));
    assert!(release.exists(), "returned before the child was released");
    releaser.join().unwrap();
    assert!(
        child.wait().unwrap().success(),
        "hold exits 0 once released"
    );
    assert_eq!(root.release(), teardown::Verdict::Gone);
}
