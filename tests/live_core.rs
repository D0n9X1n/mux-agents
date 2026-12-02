#![cfg(feature = "live")]
#[path = "support/bounded.rs"]
mod bounded;
#[path = "support/private_core.rs"]
mod private_core;
use private_core::PrivateCore;
/// A new folder of a fresh name, created here (never one that exists, whose owner may still use it): only this folder
/// is removed by its test.
fn root() -> std::path::PathBuf {
    let base = if cfg!(unix) {
        std::path::PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let d = base.join(format!("mxc-{}", mux_agent::util::hex_id().unwrap()));
    std::fs::create_dir(&d).unwrap();
    d
}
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
    let d = root();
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
    assert!(!vars.contains_key(std::ffi::OsStr::new("HC_TERMINAL_ID")));
    assert!(!vars.contains_key(std::ffi::OsStr::new("TMUX")));
    assert_eq!(
        vars[std::ffi::OsStr::new("HC_SOCKET")],
        a.env
            .iter()
            .find(|(k, _)| *k == "HC_SOCKET")
            .map(|(_, v)| v.as_os_str())
    );
    assert_ne!(
        a.env.iter().find(|(k, _)| *k == "HC_SESSION"),
        b.env.iter().find(|(k, _)| *k == "HC_SESSION")
    );
    assert_ne!(
        a.env.iter().find(|(k, _)| *k == "HC_SOCKET"),
        b.env.iter().find(|(k, _)| *k == "HC_SOCKET")
    );
    drop((a, b));
    std::fs::remove_dir_all(d).unwrap();
}
#[test]
fn core_environment_keys_are_allowlisted() {
    use std::collections::BTreeSet;

    let d = root();
    let core = PrivateCore::new("fake".into(), &d, "private-path".as_ref());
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
        "HC_SOCKET",
        "MUX_IT_DIR",
        "MUX_IT_ENTRY",
    ])
    .collect();
    drop(core);
    std::fs::remove_dir_all(d).unwrap();
    assert_eq!(keys, expected);
}

#[test]
fn core_drop_spares_another_fixture() {
    let d = root();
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
    std::fs::remove_dir_all(d).unwrap();
}

// A holder is a process that holds one of this fixture's holder sockets (`<dir>/h.holder.<id>.sock` beside
// `<dir>/h.sock`; on Windows a process naming `\\.\pipe\<session>.holder.<id>.sock`). Only such a holder, and what
// descends from it, is chosen; each with a start no earlier than its parent's.
#[test]
fn leftovers_are_this_fixtures_holders_and_their_descendants() {
    use mux_agent::proc::Row;
    let row = |pid, ppid, start, argv: &[&str]| Row {
        pid,
        ppid,
        start,
        path: None,
        argv: Some(argv.iter().map(|a| a.to_string()).collect()),
        image: None,
    };
    let hold = |socket: &str| ["/opt/hc/herdr-core", "hold", "--socket", socket].map(String::from);
    let hold = |pid, start, socket| {
        let argv = hold(socket);
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        row(pid, 1, start, &argv)
    };
    let table = vec![
        hold(100, Some(50), "/tmp/mxit-7-1/h.holder.ab12.sock"),
        row(101, 100, Some(51), &["/bin/sh", "-l"]),
        row(102, 101, Some(52), &["/bin/sleep", "60"]),
        // A pid reused by a process older than the holder: its parent link names another process.
        row(103, 100, Some(40), &["/bin/sh"]),
        // No start: it could never be checked again before a signal.
        row(104, 100, None, &["/bin/sh"]),
        hold(110, None, "/tmp/mxit-7-1/h.holder.cd34.sock"),
        // Another fixture's holders: a longer dir of the same prefix, and another run's dir.
        hold(105, Some(60), "/tmp/mxit-7-10/h.holder.ef56.sock"),
        row(106, 105, Some(61), &["/bin/sh", "-l"]),
        hold(107, Some(62), "/tmp/mxit-8-1/h.holder.ab12.sock"),
        // The developer's own core and its holder.
        row(108, 1, Some(10), &[r"C:\hc\herdr-core.exe", "serve"]),
        hold(
            109,
            Some(11),
            r"\.\pipe\herdr-core-dotan-default.holder.76c79df3.sock",
        ),
        // This fixture's multiplexer: the harness ends it, not the core's teardown.
        row(
            111,
            1,
            Some(70),
            &["tmux", "-S", "/tmp/mxit-7-1/s", "new-session"],
        ),
    ];
    // The holders are the processes that hold this fixture's holder sockets (100, and 110 without a start); 105 only
    // names one in its argv, as a stranger could.
    let holders = [100, 110];
    assert_eq!(
        private_core::leftovers(&table, |r| holders.contains(&r.pid)),
        [(100, Some(50)), (101, Some(51)), (102, Some(52))]
    );
    let marks = [private_core::holder_mark("/tmp/mxit-7-1/h.sock")];
    assert_eq!(marks[0], "/tmp/mxit-7-1/h.holder.");
    assert_eq!(
        private_core::holder_mark(r"\.\pipe\mux-test-9-0123456789ab"),
        r"\.\pipe\mux-test-9-0123456789ab.holder."
    );
}

// A core killed outright leaves its holder and the kept shell running, and `server stop` then finds no core to ask:
// only the fixture's own sweep ends them. Dropping the fixture must leave no process of it running.
#[test]
fn core_drop_ends_a_holder_whose_core_is_gone() {
    let d = root();
    let path = std::env::var_os("PATH").unwrap();
    let mut core = PrivateCore::new(PrivateCore::installed(), &d, &path);
    core.start();
    let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
    private_core::run(
        core.command(&["run", "--bg", "--keep", "--json", "--", shell]),
        &d,
    )
    .expect("a kept shell");
    // The core is proven by its socket and ended through its handle where the OS gives one (`kill_core`).
    core.kill_core();
    let host = mux_agent::proc::host();
    let socket = core
        .env
        .iter()
        .find(|(k, _)| *k == "HC_SOCKET")
        .unwrap()
        .1
        .clone();
    let socket = socket.to_string_lossy().into_owned();
    let mut needles = vec![d.to_string_lossy().into_owned(), socket];
    if let Ok(real) = std::fs::canonicalize(&d) {
        needles.push(real.to_string_lossy().into_owned());
    }
    let names = |r: &mux_agent::proc::Row| {
        r.argv.iter().flatten().any(|a| {
            needles
                .iter()
                .any(|n| a.contains(n.trim_end_matches(".sock")))
        })
    };
    let table = host.table().unwrap();
    let ours: Vec<_> = table
        .iter()
        .filter(|r| names(r))
        .map(|r| (r.pid, r.start))
        .collect();
    let kept: Vec<_> = table
        .iter()
        .filter(|r| ours.iter().any(|&(p, _)| p == r.ppid))
        .map(|r| (r.pid, r.start))
        .collect();
    assert!(!ours.is_empty(), "the holder outlived its core");
    assert!(!kept.is_empty(), "the kept shell outlived its core");
    drop(core);
    let alive: Vec<_> = ours
        .iter()
        .chain(&kept)
        .filter(|&&(p, s)| s.is_some() && host.open(p).map(|o| o.start) == s)
        .collect();
    let named: Vec<_> = host
        .table()
        .unwrap()
        .into_iter()
        .filter(|r| names(r))
        .map(|r| (r.pid, r.argv))
        .collect();
    let _ = std::fs::remove_dir_all(&d);
    assert!(alive.is_empty(), "still running after drop: {alive:?}");
    assert!(
        named.is_empty(),
        "processes naming the fixture remain: {named:?}"
    );
}

// `wait_gone_known` treats a process table that cannot be read as showing nothing gone: a process it named is still
// listed at its bound, never taken for gone because a read failed.
#[test]
fn an_unreadable_table_shows_nothing_gone() {
    use std::time::Duration;
    let gone = (10, Some(100));
    // Every read fails: the process is still listed at the bound.
    assert_eq!(
        private_core::wait_gone_known_in(
            || Err(std::io::Error::other("unreadable")),
            &[gone],
            Duration::from_millis(200),
        ),
        [gone],
        "a failed read was taken for gone"
    );
    // A readable table that no longer lists it shows it gone.
    assert!(
        private_core::wait_gone_known_in(|| Ok(Vec::new()), &[gone], Duration::from_millis(200))
            .is_empty()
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
        took >= Duration::from_millis(300) && took < Duration::from_secs(5),
        "{took:?}"
    );
}

// A child that exited is not listed, even while this test still holds it (on Windows a `Child` keeps its process
// handle, and a pid still opens while any handle to its process is held): `listed`, which a kill's recovery uses, reads
// the process table, not whether the pid opens.
#[test]
fn an_exited_child_still_held_is_not_listed() {
    use std::time::{Duration, Instant};
    let d = root();
    let release = d.join("release-held.json");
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
    // The child exited (checked above), so nothing of this test holds its folder.
    std::fs::remove_dir_all(&d).unwrap();
}

// On the real process table, on every OS: a child running this binary's `hold` is listed until it exits (its
// release file appears), then `wait_gone` returns, not before.
#[test]
fn wait_gone_returns_once_a_real_child_left_the_table() {
    use std::time::{Duration, Instant};
    let d = root();
    let release = d.join("release.json");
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
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(&release, "{}").unwrap();
    });
    let begun = Instant::now();
    private_core::wait_gone(&[me], Duration::from_secs(30));
    assert!(
        begun.elapsed() >= Duration::from_millis(300),
        "returned before the child exited"
    );
    releaser.join().unwrap();
    assert!(
        child.wait().unwrap().success(),
        "hold exits 0 once released"
    );
    std::fs::remove_dir_all(d).unwrap();
}

// A PrivateCore dropped while its test panics, whose stop fails, writes its note to a stderr that cannot be written
// (a pipe whose reader is gone): the note's failure is ignored, so the test ends as a failed test, never as an abort
// of the whole binary (a panic while unwinding aborts it). Run as a child of this binary.
#[cfg(unix)]
#[test]
fn a_drop_note_on_a_broken_stderr_never_aborts() {
    let me = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(me);
    child.args([
        "a_drop_note_probe",
        "--exact",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
    ]);
    child.env("MUX_DROP_NOTE_PROBE", "1");
    let dir = root();
    child.env("MUX_DROP_NOTE_DIR", &dir);
    let out = bounded::output(&mut child, bounded::LIMIT).unwrap();
    // The probe's core never ran (a fake binary), so its folder holds nothing alive.
    let _ = std::fs::remove_dir_all(&dir);
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(
        out.status.signal(),
        None,
        "the probe was killed by a signal (an abort): {out:?}"
    );
    assert_eq!(out.status.code(), Some(101), "a failed test: {out:?}");
}

#[cfg(unix)]
#[test]
#[ignore = "a child of a_drop_note_on_a_broken_stderr_never_aborts"]
fn a_drop_note_probe() {
    if std::env::var_os("MUX_DROP_NOTE_PROBE").is_none() {
        return;
    }
    // The parent made this folder new (`root`); the probe only works inside it.
    let d = std::path::PathBuf::from(std::env::var_os("MUX_DROP_NOTE_DIR").unwrap());
    // A fake hc: `server start` answers, every other call (the stop) fails.
    let fake = d.join("fake-hc");
    std::fs::write(
        &fake,
        "#!/bin/sh\n[ \"$1 $2\" = \"server start\" ] && { echo '{}'; exit 0; }\necho no >&2; exit 1\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut core = PrivateCore::new(fake, &d.join("core"), "/usr/bin:/bin".as_ref());
    core.start();
    // stderr is a pipe whose read end is closed: every write fails with EPIPE (Rust ignores SIGPIPE).
    let mut fds = [0; 2];
    // SAFETY: a fresh pipe; its read end is closed at once and its write end replaces fd 2.
    unsafe {
        assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
        libc::close(fds[0]);
        assert!(libc::dup2(fds[1], 2) >= 0);
    }
    let _guard = core;
    panic!("the test fails while its core is held");
}

// The holder of a socket is read from the socket table, never from a process's arguments: a socket name need not be
// UTF-8, and only an exact path matches.
#[test]
fn a_socket_is_found_by_its_exact_path_among_names_that_are_not_utf8() {
    let mut table = b"Num RefCount Protocol Flags Type St Inode Path\n".to_vec();
    table.extend_from_slice(b"0: 00000002 00000000 00010000 0001 01 111 /tmp/odd\xff\xfe.sock\n");
    table.extend_from_slice(b"0: 00000002 00000000 00010000 0001 01 222 /tmp/x/h.sock\n");
    table.extend_from_slice(b"0: 00000002 00000000 00010000 0001 01 333 /tmp/x/h.sock.old\n");
    // A path with a space whose first word is the wanted path.
    table.extend_from_slice(b"0: 00000002 00000000 00010000 0001 01 444 /tmp/x/h.sock backup\n");
    // An unbound socket has no path.
    table.extend_from_slice(b"0: 00000002 00000000 00010000 0001 01 555\n");
    assert_eq!(
        private_core::socket_inodes(&table, b"/tmp/x/h.sock"),
        ["socket:[222]"]
    );
    assert_eq!(
        private_core::socket_inodes(&table, b"/tmp/x/h.sock backup"),
        ["socket:[444]"]
    );
}

// A started private core is the one process holding its socket, and a process that only names that path, or a holder
// socket's path, in its arguments holds nothing: the fixture's teardown leaves it running.
#[cfg(unix)]
#[test]
fn a_cores_socket_is_held_by_the_core_alone() {
    let d = root();
    let mut core = PrivateCore::new(
        PrivateCore::installed(),
        &d,
        &std::env::var_os("PATH").unwrap(),
    );
    core.start();
    // A kept shell, so the core has a holder and a holder socket.
    private_core::run(
        core.command(&["run", "--bg", "--keep", "--json", "--", "/bin/sh"]),
        &d,
    )
    .expect("a kept shell");
    let status = private_core::run(core.command(&["server", "status", "--json"]), &d).unwrap();
    let pid = status["pid"].as_u64().unwrap() as u32;
    let socket = d.join("h.sock");
    let holder = std::fs::read_dir(&d)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            let n = p.file_name().unwrap().to_string_lossy().into_owned();
            n.starts_with("h.holder.") && n.ends_with(".sock")
        })
        .expect("a holder socket");
    // A process whose argv names the socket's path and the holder socket's path (the shell's `$1` and `$2`, kept in its
    // argv for its whole run: it does not `exec`), which it never opens. It is not a child of the test's own core, so
    // only its argv could tie it to the fixture.
    let mut named = bounded::spawn(
        std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 60; : \"$@\"", "sh"])
            .arg(&socket)
            .arg(&holder),
        std::time::Duration::from_secs(120),
    )
    .unwrap();
    let start = mux_agent::proc::host().open(named.id()).map(|o| o.start);
    let named_argv = mux_agent::proc::host()
        .row(named.id())
        .and_then(|r| r.argv)
        .unwrap_or_default();
    assert!(
        named_argv.iter().any(|a| std::path::Path::new(a) == holder),
        "the sentinel names the holder socket: {named_argv:?}"
    );
    assert_eq!(private_core::socket_holders(&socket), Some(vec![pid]));
    assert!(
        !private_core::socket_holders(&holder)
            .unwrap()
            .contains(&named.id()),
        "a process naming the holder socket holds it"
    );
    assert!(core.finish(), "the fixture's core stopped and swept");
    assert_eq!(
        mux_agent::proc::host().open(named.id()).map(|o| o.start),
        start,
        "the teardown ended a process that only names the fixture's sockets"
    );
    let _ = named.kill();
    let _ = named.wait();
    drop(core);
    std::fs::remove_dir_all(d).unwrap();
}

// A stop that exits 0 proves nothing by itself: a fake core whose start leaves a process holding the fixture's socket,
// and whose stop prints `{}` and exits 0 without ending it, is not counted stopped. The fixture keeps its folder
// (`core-stop-failed`) and reports, and the process holding the socket is what its sweep ends.
#[cfg(unix)]
#[test]
fn a_stop_that_exits_zero_without_ending_the_core_is_no_stop() {
    let d = root();
    let core_dir = d.join("core");
    let fake = d.join("fake-hc");
    // `server start` binds the socket in a detached holder; `server status` names it; `server stop` lies.
    std::fs::write(
        &fake,
        r#"#!/bin/sh
case "$1 $2" in
"server start")
  nohup /usr/bin/python3 -c 'import os,socket,sys,time
s=socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.listen(1)
open(sys.argv[2],"w").write(str(os.getpid()))
time.sleep(120)' "$HC_SOCKET" "$MUX_IT_DIR/fake.pid" >/dev/null 2>&1 &
  i=0; while [ ! -s "$MUX_IT_DIR/fake.pid" ] && [ $i -lt 100 ]; do sleep 0.05; i=$((i+1)); done
  echo '{}' ;;
"server status") printf '{"pid":%s}\n' "$(cat "$MUX_IT_DIR/fake.pid")" ;;
"server stop") echo '{}' ;;
*) exit 1 ;;
esac
"#,
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut core = PrivateCore::new(fake, &core_dir, "/usr/bin:/bin".as_ref());
    core.start();
    let pid: u32 = std::fs::read_to_string(core_dir.join("fake.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let start = mux_agent::proc::host().open(pid).map(|o| o.start);
    assert!(!core.stop(), "a stop that left the core running");
    assert!(
        core_dir.join("core-stop-failed").exists(),
        "the folder is kept"
    );
    // End what the fake left, by its proven identity, then let the fixture go.
    if let Some(opened) = mux_agent::proc::host()
        .open(pid)
        .filter(|o| Some(o.start) == start)
    {
        private_core::end(opened);
    }
    private_core::wait_gone(&[(pid, start)], std::time::Duration::from_secs(10));
    std::mem::forget(core);
    std::fs::remove_dir_all(&d).unwrap();
}

// The delayed bind, with a stop that answers it stopped nothing, from a process that left the fixture's folder: the
// core this start made was never seen, so nothing shows it gone, and the fixture keeps its folder. The process serves
// nothing yet, so it is not shown to be the fixture's and is never ended here.
#[cfg(unix)]
#[test]
fn a_stopped_false_reply_before_a_delayed_bind_is_no_stop() {
    let d = root();
    let core_dir = d.join("core");
    let fake = d.join("fake-hc");
    std::fs::write(
        &fake,
        r#"#!/bin/sh
case "$1 $2" in
"server start")
  nohup /usr/bin/python3 -c 'import os,socket,sys,time
open(sys.argv[2],"w").write(str(os.getpid()))
os.chdir("/")
time.sleep(30)
s=socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.listen(1)
time.sleep(120)' "$HC_SOCKET" "$MUX_IT_DIR/fake.pid" >/dev/null 2>&1 &
  i=0; while [ ! -s "$MUX_IT_DIR/fake.pid" ] && [ $i -lt 100 ]; do sleep 0.05; i=$((i+1)); done
  echo '{}' ;;
"server stop") echo '{"stopped":false}' ;;
*) exit 1 ;;
esac
"#,
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut core = PrivateCore::new(fake, &core_dir, "/usr/bin:/bin".as_ref());
    core.start();
    let pid: u32 = std::fs::read_to_string(core_dir.join("fake.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let start = mux_agent::proc::host().open(pid).map(|o| o.start);
    assert_eq!(
        core.socket_servers(),
        Some(Vec::new()),
        "nothing serves yet"
    );
    // A teardown that cannot show its folder free reports it (a panic outside an unwind).
    let clean =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| core.finish())).unwrap_or(false);
    let running = mux_agent::proc::host().open(pid).map(|o| o.start) == start;
    if running
        && let Some(opened) = mux_agent::proc::host()
            .open(pid)
            .filter(|o| Some(o.start) == start)
    {
        private_core::end(opened);
    }
    private_core::wait_gone(&[(pid, start)], std::time::Duration::from_secs(10));
    assert!(
        !clean,
        "a fixture whose folder is still in use counted clean"
    );
    assert!(
        core_dir.join("core-stop-failed").exists(),
        "the folder is kept"
    );
    assert!(
        running,
        "the teardown ended a process not shown to be its own"
    );
    drop(core);
    std::fs::remove_dir_all(&d).unwrap();
}

// A process working in the fixture's folder that serves none of its sockets is never ended by the teardown: only
// what serves those sockets is proven the fixture's. The folder is kept while it runs.
#[cfg(unix)]
#[test]
fn a_stranger_in_the_fixture_folder_is_spared_and_keeps_it() {
    let d = root();
    let mut core = PrivateCore::new(
        PrivateCore::installed(),
        &d,
        &std::env::var_os("PATH").unwrap(),
    );
    core.start();
    let mut stranger = bounded::spawn(
        std::process::Command::new("/bin/sleep")
            .arg("60")
            .current_dir(&d),
        std::time::Duration::from_secs(120),
    )
    .unwrap();
    let start = mux_agent::proc::host().open(stranger.id()).map(|o| o.start);
    // A teardown that cannot show its folder free reports it (a panic outside an unwind).
    let clean =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| core.finish())).unwrap_or(false);
    let spared = mux_agent::proc::host().open(stranger.id()).map(|o| o.start) == start;
    let _ = stranger.kill();
    let _ = stranger.wait();
    assert!(
        spared,
        "the teardown ended a process that serves none of its sockets"
    );
    assert!(!clean, "a folder still in use counted clean");
    assert!(d.join("core-stop-failed").exists(), "the folder is kept");
    drop(core);
    std::fs::remove_dir_all(&d).unwrap();
}

// The delayed bind: a fake core whose start returns before its detached process binds the socket, whose status names
// no core, and whose stop prints `{}` and exits 0. Nothing identifies a core when the stop runs, and the stop says
// nothing of what it stopped: that is no proof, so the fixture keeps its folder; and once the process binds, the
// teardown finds it serving the socket and ends it before the folder could go.
#[cfg(unix)]
#[test]
fn a_stop_before_a_delayed_bind_is_no_stop() {
    let d = root();
    let core_dir = d.join("core");
    let fake = d.join("fake-hc");
    std::fs::write(
        &fake,
        r#"#!/bin/sh
case "$1 $2" in
"server start")
  nohup /usr/bin/python3 -c 'import os,socket,sys,time
open(sys.argv[2],"w").write(str(os.getpid()))
time.sleep(1.5)
s=socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.listen(1)
time.sleep(120)' "$HC_SOCKET" "$MUX_IT_DIR/fake.pid" >/dev/null 2>&1 &
  i=0; while [ ! -s "$MUX_IT_DIR/fake.pid" ] && [ $i -lt 100 ]; do sleep 0.05; i=$((i+1)); done
  echo '{}' ;;
"server stop") echo '{}' ;;
*) exit 1 ;;
esac
"#,
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut core = PrivateCore::new(fake, &core_dir, "/usr/bin:/bin".as_ref());
    core.start();
    let pid: u32 = std::fs::read_to_string(core_dir.join("fake.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let start = mux_agent::proc::host().open(pid).map(|o| o.start);
    assert_eq!(
        core.socket_servers(),
        Some(Vec::new()),
        "nothing serves the socket yet"
    );
    assert!(
        !core.stop(),
        "a stop that identified nothing and said nothing"
    );
    assert!(
        core_dir.join("core-stop-failed").exists(),
        "the folder is kept"
    );
    // Once the late process binds, it serves the socket: the sweep ends it.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while core.socket_servers() != Some(vec![pid]) {
        assert!(std::time::Instant::now() < end, "the fake never bound");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!core.finish(), "a fixture whose stop failed is not clean");
    let gone = mux_agent::proc::host().open(pid).map(|o| o.start) != start;
    if !gone {
        // Ended here, by its proven identity, should the sweep have failed.
        if let Some(opened) = mux_agent::proc::host()
            .open(pid)
            .filter(|o| Some(o.start) == start)
        {
            private_core::end(opened);
        }
    }
    private_core::wait_gone(&[(pid, start)], std::time::Duration::from_secs(10));
    drop(core);
    std::fs::remove_dir_all(&d).unwrap();
    assert!(gone, "the sweep left the late-bound process running");
}

// A core started while the teardown runs: a pane's hc call that outlives the stop starts one on the fixture's socket,
// and it binds only after the sweep has read nothing serving. It works in the fixture's folder, so the wait for the
// folder's occupants sees it; once it serves the socket it is proven the fixture's and is ended there, so the teardown
// never fails on a core of its own still working in the folder.
#[cfg(unix)]
#[test]
fn a_core_that_binds_after_the_sweep_is_ended_by_the_occupant_wait() {
    let d = root();
    let core_dir = d.join("core");
    let fake = d.join("fake-hc");
    std::fs::write(
        &fake,
        r#"#!/bin/sh
case "$1 $2" in
"server stop") echo '{"stopped":false}' ;;
"server status") exit 1 ;;
*) exit 1 ;;
esac
"#,
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut core = PrivateCore::new(fake, &core_dir, "/usr/bin:/bin".as_ref());
    core.own();
    // The fixture's own socket, as its environment names it.
    let socket =
        std::path::PathBuf::from(&core.env.iter().find(|(k, _)| *k == "HC_SOCKET").unwrap().1);
    // Started before the teardown, in the fixture's folder; binds the socket only once the teardown waits for the
    // folder's occupants (its mark), so the first sweep found nothing serving, then says it bound.
    let mut late = bounded::spawn(
        std::process::Command::new("/usr/bin/python3")
            .args([
                "-c",
                "import os,socket,sys,time\nwhile not os.path.exists(sys.argv[2]): time.sleep(0.05)\ns=socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.listen(1)\nopen(sys.argv[3],'w').close()\ntime.sleep(120)",
            ])
            .arg(&socket)
            .arg(core_dir.join(private_core::OCCUPANT_WAIT))
            .arg(core_dir.join("late-bound"))
            .current_dir(&core_dir),
        std::time::Duration::from_secs(180),
    )
    .unwrap();
    let start = mux_agent::proc::host().open(late.id()).map(|o| o.start);
    // The stop finds no core and is no proof (the fixture is kept for that); what this checks is the occupant wait.
    let finished = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| core.finish()));
    let bound = core_dir.join("late-bound").exists();
    let ended = mux_agent::proc::host().open(late.id()).map(|o| o.start) != start;
    // Ended by the teardown's signal, not by its own exit (a bind that failed).
    let signalled = {
        use std::os::unix::process::ExitStatusExt;
        late.try_wait()
            .ok()
            .flatten()
            .is_some_and(|s| s.signal().is_some())
    };
    let _ = late.kill();
    let _ = late.wait();
    drop(core);
    std::fs::remove_dir_all(&d).unwrap();
    assert!(bound, "the late core never bound inside the occupant wait");
    assert!(
        ended && signalled,
        "the core that bound after the sweep was left running"
    );
    assert!(
        finished.is_ok(),
        "the teardown panicked on its own late core still working in the folder"
    );
}

// An ordinary hc call that finds no core starts one, and that core outlives the call: `ls` through mux-agent's own
// bounded call (`spawn::captured`, a job object on Windows, a process group on Unix), from a child that has exactly
// the private core's environment. Nothing serves the fixture's socket before the call; right after it and a moment
// later the same core serves it and answers `server status`.
#[test]
fn a_core_an_ordinary_call_starts_outlives_the_call() {
    let d = root();
    let bin = PrivateCore::installed();
    let mut core = PrivateCore::new(bin.clone(), &d, &std::env::var_os("PATH").unwrap());
    assert_eq!(
        core.socket_servers(),
        Some(Vec::new()),
        "a core already serves the fixture's socket"
    );
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    core.apply(&mut child);
    child
        .args([
            "an_autostart_probe",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("MUX_AUTOSTART_HC", &bin)
        .current_dir(&d);
    // From here the core on the fixture's socket is the fixture's to stop and sweep, whatever the probe did.
    core.own();
    let out = bounded::output(&mut child, bounded::LIMIT).unwrap();
    assert!(out.status.success(), "the probe failed: {out:?}");
    let first = core
        .socket_servers()
        .expect("the fixture's socket can be read");
    std::thread::sleep(std::time::Duration::from_millis(1000));
    let served = core.running_core().map(|o| o.pid);
    let clean = core.finish();
    drop(core);
    if clean {
        std::fs::remove_dir_all(&d).unwrap();
    }
    assert_eq!(first.len(), 1, "one core serves the socket after the call");
    assert_eq!(
        served,
        Some(first[0]),
        "the core the call started is gone, or another serves the socket"
    );
    assert!(clean, "the fixture's core stopped and swept");
}

#[test]
#[ignore = "a child of a_core_an_ordinary_call_starts_outlives_the_call"]
fn an_autostart_probe() {
    let Some(hc) = std::env::var_os("MUX_AUTOSTART_HC") else {
        return;
    };
    let out = mux_agent::spawn::captured(
        std::path::Path::new(&hc),
        &["ls", "--json"],
        std::time::Duration::from_secs(30),
    )
    .unwrap();
    assert_eq!(out.code, 0, "{out:?}");
}
