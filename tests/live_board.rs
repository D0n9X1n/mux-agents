//! `mux-agent board` and its feed on private cores (spec A, live): events arrive one line each, a cancelled feed
//! leaves its core answering with the same id (decision 2, the gate for Windows), and on Unix the board follows an
//! agent's OSC 7501 states in a pty, rings once, and writes no label.
#![cfg(feature = "live")]
#[path = "support/bounded.rs"]
mod bounded;
#[path = "support/private_core.rs"]
mod private_core;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mux_agent::spawn::{self, Got};
use private_core::PrivateCore;
use serde_json::Value;

fn root() -> PathBuf {
    let base = if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    base.join(format!("mxl-{}", mux_agent::util::hex_id().unwrap()))
}

type OsEnv = Vec<(std::ffi::OsString, std::ffi::OsString)>;

/// A test's own folder, removed when the test ends however it ends. Declared before the core in each test, so it is
/// dropped after it: the core stops first, then its folder goes.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Folder {
        Folder(root())
    }
}

impl std::ops::Deref for Folder {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // A core that did not stop may still run on its socket in here, and the marker says why: both are kept.
        if self.0.join("core-stop-failed").exists() {
            note(&format!(
                "a private core in {} did not stop; its folder is kept",
                self.0.display()
            ));
            return;
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// A note on stderr that never panics (a failed write is dropped): it runs in Drop, maybe while a test unwinds.
fn note(text: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{text}");
}

// A folder whose core did not stop (`PrivateCore` wrote `core-stop-failed` into it) is kept: the core may still run
// on its socket, and the marker is the diagnostic. Any other folder goes.
#[test]
fn a_folder_whose_core_did_not_stop_is_kept() {
    let kept = Folder::new();
    std::fs::create_dir_all(&*kept).unwrap();
    std::fs::write(kept.join("core-stop-failed"), "private core command").unwrap();
    let path = kept.0.clone();
    drop(kept);
    let was_kept = path.join("core-stop-failed").exists();
    let _ = std::fs::remove_dir_all(&path);
    assert!(
        was_kept,
        "the folder of a core that did not stop was removed"
    );
    let gone = Folder::new();
    std::fs::create_dir_all(&*gone).unwrap();
    let path = gone.0.clone();
    drop(gone);
    assert!(!path.exists(), "the folder of a stopped core was kept");
}

// The notes Drop writes on stderr (a core that would not stop, a folder kept) never panic: a test that panics while its
// stderr is closed ends with its own panic, not an abort. The check runs in a copy of this binary whose stderr is a
// pipe with its reader closed; `--nocapture`, so the notes reach that pipe and not the harness's capture.
#[cfg(unix)]
#[test]
fn drop_notes_on_a_closed_stderr_never_turn_a_panic_into_an_abort() {
    use std::io::Read;
    if let Some(path) = std::env::var_os("MUX_IT_CLOSED_STDERR") {
        closed_stderr_child(PathBuf::from(path));
        return;
    }
    // The child's folder, chosen and removed here: a child that aborts leaves nothing behind.
    let path = root();
    let mut c = std::process::Command::new(std::env::current_exe().unwrap());
    c.args([
        "--exact",
        "drop_notes_on_a_closed_stderr_never_turn_a_panic_into_an_abort",
        "--nocapture",
        "--test-threads=1",
    ])
    .env("MUX_IT_CLOSED_STDERR", &path)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    let mut child = bounded::start(&mut c).unwrap();
    // The reader closed at once: every write the child makes to stderr from here on fails.
    drop(child.stderr.take());
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        let _ = stdout.read_to_string(&mut out);
        out
    });
    let end = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&path);
            panic!("the closed-stderr child did not finish within 60 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = reader.join().unwrap();
    let _ = std::fs::remove_dir_all(&path);
    assert!(out.contains("STDERR-CLOSED"), "{status:?}\n{out}");
    assert!(
        out.contains("CAUGHT: the original panic"),
        "the child did not end with its own panic: {status:?}\n{out}"
    );
    assert!(out.contains("NOTED"), "{status:?}\n{out}");
    assert!(status.success(), "{status:?}\n{out}");
}

// The child: waits until its stderr is closed, then, in `path`, unwinds through a private core whose stop fails (its
// note) and a folder that keeps it (its note), catches that panic and says which it was.
#[cfg(unix)]
fn closed_stderr_child(path: PathBuf) {
    use std::io::Write;
    let until = Instant::now() + Duration::from_secs(10);
    while writeln!(std::io::stderr(), "probe").is_ok() {
        assert!(Instant::now() < until, "stderr was never closed");
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("STDERR-CLOSED");
    let folder = path.clone();
    let caught = std::panic::catch_unwind(move || {
        let dir = Folder(folder);
        std::fs::create_dir_all(&*dir).unwrap();
        let hc = dir.join("hc");
        std::fs::write(
            &hc,
            "#!/bin/sh\ncase \"$1 $2\" in\n  'server start') echo '{}' ;;\n  'server stop') echo 'will not stop' >&2; exit 1 ;;\nesac\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut core = PrivateCore::new(hc, &dir, "/usr/bin:/bin".as_ref());
        core.start();
        panic!("the original panic");
    });
    // The core's failed stop left its marker, so the folder was kept, said on the closed stderr.
    if path.join("core-stop-failed").exists() {
        println!("NOTED");
    }
    let payload = caught.expect_err("the child's test did not panic");
    let text = payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default();
    println!("CAUGHT: {text}");
}

fn env_of(core: &PrivateCore) -> OsEnv {
    core.env
        .iter()
        .map(|(k, v)| ((*k).into(), v.clone()))
        .collect()
}

fn status(hc: &Path, env: &[(std::ffi::OsString, std::ffi::OsString)]) -> Value {
    let out = spawn::captured_env(
        hc,
        &["server", "status", "--json"],
        Duration::from_secs(15),
        env,
    )
    .unwrap();
    assert_eq!(out.code, 0, "{out:?}");
    serde_json::from_str(out.stdout.trim()).unwrap()
}

/// Stops the core of `env` when dropped, whatever happened: a test that fails between its first start and the
/// fixture's ownership leaves no core behind. Never panics.
struct Stop(PathBuf, OsEnv);

impl Drop for Stop {
    fn drop(&mut self) {
        let _ = spawn::captured_env(
            &self.0,
            &["server", "stop"],
            Duration::from_secs(30),
            &self.1,
        );
    }
}

fn line(feed: &mut spawn::Streamed, within: Duration) -> Value {
    let end = Instant::now() + within;
    loop {
        match feed.next(Duration::from_millis(200)) {
            Got::Line(l) => {
                return serde_json::from_str(&l)
                    .unwrap_or_else(|e| panic!("not one JSON line: {e}: {l}"));
            }
            Got::Quiet => assert!(Instant::now() < end, "no line within {within:?}"),
            Got::End(end) => panic!("the feed ended: {end:?}"),
        }
    }
}

// The gate's control: a core the fixture starts (no job of ours) answers `captured_env` with the same environment,
// so a status that does not answer after a `captured` start is the core gone, not another environment.
#[test]
fn captured_calls_reach_a_core_the_fixture_started() {
    let dir = Folder::new();
    let hc = PrivateCore::installed();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut core = PrivateCore::new(hc.clone(), &dir, &path);
    let env = env_of(&core);
    core.start();
    let first = status(&hc, &env);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(status(&hc, &env)["pid"], first["pid"]);
    assert!(core.stop());
}

// Decision 2: the core `captured` started (its kill-on-close job closed since) and a feed run and cancelled leave the
// same core answering. Events come one per line.
#[test]
fn a_cancelled_feed_leaves_its_core_and_events_come_line_by_line() {
    let dir = Folder::new();
    let hc = PrivateCore::installed();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut core = PrivateCore::new(hc.clone(), &dir, &path);
    let env = env_of(&core);
    // From the first start on, the core is stopped however this test ends; the fixture's own stop follows.
    let _stop = Stop(hc.clone(), env.clone());
    // The board's start step, as the board runs it.
    let started =
        spawn::captured_start(&hc, &["server", "start"], Duration::from_secs(30), &env).unwrap();
    assert_eq!(started.code, 0, "{started:?}");
    // What the start said: the core it started (or found), and whether that process outlived the call's job.
    let said: Value = serde_json::from_str(started.stdout.trim()).unwrap_or(Value::Null);
    let pid = said["pid"].as_u64().map(|p| p as u32);
    let table = mux_agent::proc::host().table().unwrap_or_default();
    let alive = pid.is_some_and(|p| table.iter().any(|r| r.pid == p));
    eprintln!("decision 2: start said pid {pid:?}; after its job closed, alive {alive}");
    assert!(
        alive,
        "decision 2 gate: the core a captured start launched did not outlive the call's kill-on-close job"
    );
    let before = status(&hc, &env);
    // The fixture's own start finds it running (no new core) and owns it from here: it stops and sweeps it.
    core.start();
    assert_eq!(status(&hc, &env)["pid"], before["pid"]);
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_mux-agent"));
    let hc_text = hc.to_string_lossy().into_owned();
    let mut feed = spawn::streamed(
        &exe,
        &["feed-guard", "--", &hc_text, "events", "--json"],
        &env,
    )
    .unwrap();
    assert!(feed.contained(), "the guard outside its job");
    let snapshot = line(&mut feed, Duration::from_secs(20));
    assert!(snapshot["terminals"].is_array(), "{snapshot}");
    let run = spawn::captured_env(
        &hc,
        &[
            "run",
            "--bg",
            "--rm",
            "--no-notify",
            "--name",
            "probe",
            "--",
            &hc_text,
            "--version",
        ],
        Duration::from_secs(30),
        &env,
    )
    .unwrap();
    assert_eq!(run.code, 0, "{run:?}");
    // created, then (perhaps after foreground) finished: each its own line, in seq order.
    let mut kinds = Vec::new();
    let mut last = snapshot["seq"].as_u64().unwrap();
    while !kinds.iter().any(|k| k == "finished") {
        let v = line(&mut feed, Duration::from_secs(20));
        if v["method"] == "heartbeat" {
            continue;
        }
        let seq = v["params"]["seq"].as_u64().unwrap();
        assert_eq!(seq, last + 1, "{v}");
        last = seq;
        kinds.push(v["params"]["type"].as_str().unwrap().to_string());
    }
    assert_eq!(
        kinds.first().map(String::as_str),
        Some("created"),
        "{kinds:?}"
    );
    assert!(feed.contained(), "a feed process outside its job");
    let guard = feed.pid();
    let at = Instant::now();
    feed.cancel();
    assert!(at.elapsed() <= Duration::from_secs(2), "{:?}", at.elapsed());
    let after = status(&hc, &env);
    assert_eq!(
        after["core"]["id"], before["core"]["id"],
        "the core id changed"
    );
    assert_eq!(
        after["pid"], before["pid"],
        "another core answers: the cancel ended the core"
    );
    let table = mux_agent::proc::host().table().unwrap();
    assert!(
        !table.iter().any(|r| r.pid == guard),
        "the guard {guard} survived"
    );
    assert!(core.stop());
}

#[cfg(unix)]
mod pty {
    use super::*;
    use std::io::{Read, Write};
    use std::os::fd::FromRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex};

    // A private `default` core: no HC_* at all, private HOME and XDG folders, so the default socket is under `dir`.
    struct DefaultCore {
        dir: PathBuf,
        env: OsEnv,
        hc: PathBuf,
        // The core this fixture started, by pid and process start, for a kill only if its stop fails.
        pid: Option<(u32, Option<i64>)>,
        // The socket was found under this fixture's runtime folder: only then is the core it reached its own.
        proven: bool,
        // How long one hc call after the start may take. The start keeps the full budget: a slow runner must not
        // turn a start that is still binding into a core that never bound.
        call: Duration,
    }

    impl DefaultCore {
        fn new(hc: PathBuf) -> DefaultCore {
            let dir = root();
            for sub in ["home", "run", "tmp", "state", "config", "demo/alpha"] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            let p = |s: &str| dir.join(s).to_string_lossy().into_owned();
            let bin = hc.parent().unwrap().to_string_lossy().into_owned();
            let env: OsEnv = [
                ("PATH", format!("{bin}:/usr/bin:/bin")),
                ("HOME", p("home")),
                ("XDG_RUNTIME_DIR", p("run")),
                ("XDG_STATE_HOME", p("state")),
                ("XDG_CONFIG_HOME", p("config")),
                ("TMPDIR", p("tmp")),
                ("TERM", "xterm-256color".into()),
                ("MUX_AGENTS_STATE", p("mux-state")),
            ]
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
            DefaultCore {
                dir,
                env,
                hc,
                pid: None,
                proven: false,
                call: Duration::from_secs(30),
            }
        }

        fn hc(&self, args: &[&str]) -> spawn::Out {
            self.try_hc(args).unwrap()
        }

        fn try_hc(&self, args: &[&str]) -> std::io::Result<spawn::Out> {
            let within = if args == ["server", "start"] {
                Duration::from_secs(30)
            } else {
                self.call
            };
            spawn::captured_env(&self.hc, args, within, &self.env)
        }

        fn start(&mut self) {
            let started = self.try_hc(&["server", "start"]);
            // The socket is ours: under this fixture's runtime folder, never the user's. Proven right after the start,
            // before anything else can fail, so a core this fixture started is always stopped.
            // A socket hc made under this fixture's private XDG_RUNTIME_DIR (wherever in it this hc version puts
            // it): a socket, not a folder or a file a failed start left.
            let socket = find_socket(&self.dir.join("run"), 4);
            self.proven = socket.is_some();
            assert!(
                self.proven,
                "the default core's socket is not under the private runtime folder"
            );
            // The core is the process holding that socket, found without asking it: a core that hangs after it
            // bound the socket is still killed (by this pid and its start) when its stop times out.
            let table = mux_agent::proc::host().table().unwrap();
            self.pid = socket
                .as_deref()
                .and_then(socket_owner)
                .map(|p| (p, table.iter().find(|r| r.pid == p).and_then(|r| r.start)));
            assert_eq!(started.unwrap().code, 0);
            let status: Value =
                serde_json::from_str(self.hc(&["server", "status", "--json"]).stdout.trim())
                    .unwrap();
            // The status names the same process.
            assert_eq!(
                status["pid"].as_u64().map(|p| p as u32),
                self.pid.map(|(p, _)| p),
                "the socket's holder is not the core that answers"
            );
        }
    }

    // Ends `pid` only through a handle bound to the process that started at `start` (a Linux pidfd): a pid number
    // alone is never signalled, since it can name another process by the time the signal goes. True only when it is
    // known gone: ended here, or absent from a process table that was read. An open or a table read that fails is
    // not proof. Never panics: it runs in Drop, maybe while a test unwinds.
    fn checked_kill(pid: u32, start: i64) -> bool {
        let host = mux_agent::proc::host();
        match host.open(pid) {
            Some(opened) if opened.start == start => opened.handle().is_some() && host.kill(opened),
            // Another process has the pid now: ours is gone.
            Some(_) => true,
            None => host.table().is_ok_and(|t| absent(&t, pid, start)),
        }
    }

    // Whether a table read shows `pid` (started at `start`) gone. A row of that pid whose start cannot be read is
    // still that process (`still_listed`'s rule: an unreadable start is never proof of another process).
    fn absent(table: &[mux_agent::proc::Row], pid: u32, start: i64) -> bool {
        private_core::still_listed(table, &[(pid, Some(start))]).is_empty()
    }

    #[test]
    fn a_listed_pid_with_an_unreadable_start_is_not_gone() {
        let row = |pid: u32, start: Option<i64>| mux_agent::proc::Row {
            pid,
            ppid: 1,
            start,
            path: None,
            argv: None,
            image: None,
        };
        assert!(
            !absent(&[row(7, None)], 7, 100),
            "an unreadable start was read as gone"
        );
        assert!(!absent(&[row(7, Some(100))], 7, 100));
        assert!(
            absent(&[row(7, Some(200))], 7, 100),
            "another process took the pid"
        );
        assert!(absent(&[row(8, Some(100))], 7, 100));
    }

    // A Unix socket under `dir`, at most `depth` folders down; links are not followed.
    fn find_socket(dir: &Path, depth: u32) -> Option<PathBuf> {
        use std::os::unix::fs::FileTypeExt;
        std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
            let t = e.file_type().ok()?;
            if t.is_socket() {
                Some(e.path())
            } else if t.is_dir() && depth > 0 {
                find_socket(&e.path(), depth - 1)
            } else {
                None
            }
        })
    }

    // The `socket:[<inode>]` links of the sockets bound at `want` in a /proc/net/unix table, read as bytes: another
    // socket's name need not be UTF-8.
    fn socket_inodes(table: &[u8], want: &[u8]) -> Vec<String> {
        table
            .split(|&b| b == b'\n')
            .skip(1)
            .filter_map(|l| {
                let f: Vec<&[u8]> = l
                    .split(|b| b.is_ascii_whitespace())
                    .filter(|f| !f.is_empty())
                    .collect();
                (f.len() >= 8 && f[7] == want)
                    .then(|| format!("socket:[{}]", String::from_utf8_lossy(f[6])))
            })
            .collect()
    }

    #[test]
    fn a_socket_is_found_among_names_that_are_not_utf8() {
        let mut table = b"Num RefCount Protocol Flags Type St Inode Path\n".to_vec();
        table.extend_from_slice(
            b"0: 00000002 00000000 00010000 0001 01 111 /tmp/odd\xff\xfe.sock\n",
        );
        table.extend_from_slice(
            b"0: 00000002 00000000 00010000 0001 01 222 /tmp/x/run/herdr-core/default.sock\n",
        );
        assert_eq!(
            socket_inodes(&table, b"/tmp/x/run/herdr-core/default.sock"),
            ["socket:[222]"]
        );
    }

    // The one process listening on the Unix socket at `path`: on macOS by lsof, on Linux by the socket's inode in
    // /proc/net/unix and the process whose descriptor names it. None when it is not exactly one.
    fn socket_owner(path: &Path) -> Option<u32> {
        let mut owners: Vec<u32> = if cfg!(target_os = "macos") {
            let out = Command::new("/usr/sbin/lsof")
                .args(["-t", "-U", "-a"])
                .arg(path)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|l| l.trim().parse().ok())
                .collect()
        } else {
            use std::os::unix::ffi::OsStrExt;
            let table = std::fs::read("/proc/net/unix").ok()?;
            let inodes = socket_inodes(&table, path.as_os_str().as_bytes());
            std::fs::read_dir("/proc")
                .ok()?
                .flatten()
                .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
                .filter(|pid| {
                    std::fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|fds| {
                        fds.flatten().any(|fd| {
                            std::fs::read_link(fd.path())
                                .is_ok_and(|l| inodes.iter().any(|i| l.as_os_str() == i.as_str()))
                        })
                    })
                })
                .collect()
        };
        owners.sort_unstable();
        owners.dedup();
        match owners[..] {
            [one] => Some(one),
            _ => None,
        }
    }

    impl Drop for DefaultCore {
        fn drop(&mut self) {
            // A core not proven this fixture's own is never stopped or killed: it may be someone else's.
            if !self.proven {
                let _ = std::fs::remove_dir_all(&self.dir);
                return;
            }
            // Never a panic here: a stop that fails or times out falls to the checked kill.
            let stopped = self.try_hc(&["server", "stop"]).is_ok_and(|o| o.code == 0);
            // Only a core that would not stop is killed, and only the very process this fixture started.
            // A core that would not stop and is not known ended (no handle, or never identified): said, its folder
            // kept as the evidence, and never signalled by number.
            let ended =
                stopped || matches!(self.pid, Some((pid, Some(start))) if checked_kill(pid, start));
            if !ended {
                // Not ended (no handle on this OS): said, and its folder kept as the evidence.
                note(&format!(
                    "the private core {:?} would not stop; kept {}",
                    self.pid,
                    self.dir.display()
                ));
                return;
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    // A core the fixture started and proved its own (its socket under the private runtime folder) is stopped even
    // when the status read after the start fails.
    #[test]
    fn a_default_core_whose_status_fails_after_start_is_still_stopped() {
        let fake = root();
        std::fs::create_dir_all(&fake).unwrap();
        let hc = fake.join("hc");
        let log = fake.join("calls.log");
        std::fs::write(
            &hc,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$1 $2\" in\n  'server start') mkdir -p \"$XDG_RUNTIME_DIR/herdr-core\" && python3 -c \"import socket,sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])\" \"$XDG_RUNTIME_DIR/herdr-core/default.sock\" ;;\n  'server status') exit 1 ;;\nesac\nexit 0\n",
                log.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = std::panic::catch_unwind(|| {
            let mut core = DefaultCore::new(hc.clone());
            core.start();
        });
        assert!(started.is_err(), "the status read passed");
        let calls = std::fs::read_to_string(&log).unwrap();
        let _ = std::fs::remove_dir_all(&fake);
        assert!(
            calls.contains("server stop"),
            "a core this fixture started and proved its own was left running: {calls:?}"
        );
    }

    // A start that fails after making the runtime folders, or that leaves a file that is not a socket, proves
    // nothing: no stop.
    #[test]
    fn a_runtime_folder_without_a_socket_proves_nothing() {
        for start in [
            "mkdir -p \"$XDG_RUNTIME_DIR/herdr-core\"; exit 1",
            "mkdir -p \"$XDG_RUNTIME_DIR/herdr-core\" && : > \"$XDG_RUNTIME_DIR/herdr-core/default.sock\"",
        ] {
            let fake = root();
            std::fs::create_dir_all(&fake).unwrap();
            let hc = fake.join("hc");
            let log = fake.join("calls.log");
            std::fs::write(
                &hc,
                format!(
                    "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$1 $2\" in\n  'server start') {start} ;;\nesac\nexit 0\n",
                    log.display()
                ),
            )
            .unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();
            let started = std::panic::catch_unwind(|| {
                let mut core = DefaultCore::new(hc.clone());
                core.start();
            });
            assert!(started.is_err(), "{start}: proven");
            let calls = std::fs::read_to_string(&log).unwrap();
            let _ = std::fs::remove_dir_all(&fake);
            assert!(
                !calls.contains("server stop"),
                "{start}: a core not proven private was stopped: {calls:?}"
            );
        }
    }

    // A core that bound its private socket and then hangs (its status and its stop time out) is still ended: the
    // fixture knows it by the socket's holder, not by its answer. Its start takes 3 s before it binds, longer than the
    // 2 s each later call may take: a start held to that short budget is cut off before any socket exists, and fails.
    #[test]
    fn a_core_that_binds_and_hangs_is_still_ended() {
        // The test's own folder goes however the test ends. The fake core ends when released, or after 60 s whatever happens.
        let fake = Folder::new();
        std::fs::create_dir_all(&*fake).unwrap();
        let hc = fake.join("hc");
        let held = fake.join("holder.pid");
        let core = fake.join("core.py");
        std::fs::write(
            &core,
            "import os, socket, sys, time\ns = socket.socket(socket.AF_UNIX)\ns.bind(sys.argv[1])\ns.listen(1)\nwith open(sys.argv[2] + '.tmp', 'w') as f:\n    f.write(str(os.getpid()))\nos.rename(sys.argv[2] + '.tmp', sys.argv[2])\nend = time.time() + 60\nwhile time.time() < end:\n    if os.path.exists(sys.argv[2] + '.release'):\n        open(sys.argv[2] + '.ack', 'w').close()\n        break\n    time.sleep(0.05)\n",
        )
        .unwrap();
        std::fs::write(
            &hc,
            format!(
                "#!/bin/sh\ncase \"$1 $2\" in\n  'server start')\n    sleep 3\n    mkdir -p \"$XDG_RUNTIME_DIR/herdr-core\"\n    python3 '{core}' \"$XDG_RUNTIME_DIR/herdr-core/default.sock\" '{held}' </dev/null >/dev/null 2>&1 &\n    while [ ! -e '{held}' ]; do sleep 0.05; done ;;\n  *) sleep 10 ;;\nesac\nexit 0\n",
                core = core.display(),
                held = held.display(),
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let core = std::sync::Mutex::new(DefaultCore::new(hc.clone()));
        core.lock().unwrap().call = Duration::from_secs(2);
        let started =
            std::panic::catch_unwind(|| core.lock().unwrap_or_else(|p| p.into_inner()).start());
        let core = core.into_inner().unwrap_or_else(|p| p.into_inner());
        assert!(started.is_err(), "the status read of a hung core passed");
        let holder: u32 = std::fs::read_to_string(&held)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // The holder as the OS lists it, read here, not from the fixture under test.
        let table = mux_agent::proc::host().table().expect("process table");
        let start = table
            .iter()
            .find(|r| r.pid == holder)
            .and_then(|r| r.start)
            .expect("the fake core is listed with its start");
        assert_eq!(
            core.pid,
            Some((holder, Some(start))),
            "the fixture found another process"
        );
        let kept = core.dir.clone();
        let handle = mux_agent::proc::host()
            .open(holder)
            .is_some_and(|o| o.handle().is_some());
        drop(core);
        let left = private_core::wait_gone_in(
            || mux_agent::proc::host().table().expect("process table"),
            &[(holder, Some(start))],
            Duration::from_secs(5),
        );
        if handle {
            // Linux: ended through its pidfd.
            assert!(left.is_empty(), "the hung core {holder} was left running");
            assert!(!kept.exists(), "the folder of an ended core was kept");
        } else {
            // macOS: never signalled by number; left to end by itself, its folder kept as the evidence.
            assert!(!left.is_empty(), "a core with no handle was signalled");
            assert!(
                kept.exists(),
                "the evidence folder of a core that would not stop is gone"
            );
            // Released by the test that made it, which knows it as its own; it says it saw the release, so it lived
            // through the teardown (a process killed then would never write it).
            std::fs::write(fake.join("holder.pid.release"), "").unwrap();
            let ack = fake.join("holder.pid.ack");
            let until = Instant::now() + Duration::from_secs(5);
            while !ack.exists() {
                assert!(
                    Instant::now() < until,
                    "the fake core did not live through the teardown"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            let gone = private_core::wait_gone_in(
                || mux_agent::proc::host().table().expect("process table"),
                &[(holder, Some(start))],
                Duration::from_secs(5),
            );
            let _ = std::fs::remove_dir_all(&kept);
            assert!(
                gone.is_empty(),
                "the fake core {holder} did not end by itself"
            );
        }
    }

    // A proven core whose stop fails and whose process was never identified keeps its folder (the evidence) and is
    // never signalled.
    #[test]
    fn a_core_that_would_not_stop_and_was_never_identified_keeps_its_folder() {
        let fake = Folder::new();
        std::fs::create_dir_all(&*fake).unwrap();
        let hc = fake.join("hc");
        std::fs::write(
            &hc,
            "#!/bin/sh\ncase \"$1 $2\" in\n  'server start') mkdir -p \"$XDG_RUNTIME_DIR/herdr-core\" && python3 -c \"import socket,sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])\" \"$XDG_RUNTIME_DIR/herdr-core/default.sock\" ;;\n  'server status') exit 1 ;;\n  'server stop') exit 1 ;;\nesac\nexit 0\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let core = std::sync::Mutex::new(DefaultCore::new(hc.clone()));
        let started =
            std::panic::catch_unwind(|| core.lock().unwrap_or_else(|p| p.into_inner()).start());
        let core = core.into_inner().unwrap_or_else(|p| p.into_inner());
        assert!(started.is_err());
        // The socket's binder exited at once: no process holds it, so none was identified.
        assert_eq!(core.pid, None);
        let kept = core.dir.clone();
        drop(core);
        let was_kept = kept.exists();
        let _ = std::fs::remove_dir_all(&kept);
        assert!(
            was_kept,
            "the folder of a core that would not stop was removed"
        );
    }

    // A fixture whose private-socket check failed stops nothing: the core it reached was not proven its own.
    #[test]
    fn a_default_core_that_was_not_proven_private_is_never_stopped() {
        let fake = root();
        std::fs::create_dir_all(&fake).unwrap();
        let hc = fake.join("hc");
        let log = fake.join("calls.log");
        std::fs::write(
            &hc,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$1 $2\" in\n  'server status') echo '{{\"core\":{{\"id\":\"x\"}}}}' ;;\nesac\nexit 0\n",
                log.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = std::panic::catch_unwind(|| {
            let mut core = DefaultCore::new(hc.clone());
            // No socket appears under the fixture's runtime folder: the check fails.
            core.start();
        });
        assert!(started.is_err(), "the private-socket check passed");
        let calls = std::fs::read_to_string(&log).unwrap();
        let _ = std::fs::remove_dir_all(&fake);
        assert!(
            !calls.contains("server stop"),
            "a core not proven private was stopped: {calls:?}"
        );
    }

    struct Pty {
        master: std::fs::File,
        out: Arc<Mutex<Vec<u8>>>,
        child: Child,
    }

    impl Pty {
        fn board(env: &[(std::ffi::OsString, std::ffi::OsString)], cwd: &Path) -> Pty {
            let (mut master, mut slave) = (0, 0);
            let mut size = libc::winsize {
                ws_row: 30,
                ws_col: 120,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // SAFETY: valid out pointers and a window size.
            let made = unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &raw mut size,
                )
            };
            assert_eq!(made, 0);
            // SAFETY: openpty's descriptors, owned here.
            let (master, slave) = unsafe {
                (
                    std::fs::File::from_raw_fd(master),
                    std::fs::File::from_raw_fd(slave),
                )
            };
            let mut command = Command::new(env!("CARGO_BIN_EXE_mux-agent"));
            command
                .arg("board")
                .env_clear()
                .envs(env.iter().map(|(k, v)| (k, v)))
                .current_dir(cwd)
                .stdin(Stdio::from(slave.try_clone().unwrap()))
                .stdout(Stdio::from(slave.try_clone().unwrap()))
                .stderr(Stdio::from(slave));
            // SAFETY: async-signal-safe calls only.
            unsafe {
                command.pre_exec(|| {
                    libc::setsid();
                    libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                    Ok(())
                });
            }
            let child = bounded::start(&mut command).unwrap();
            drop(command);
            let out = Arc::new(Mutex::new(Vec::new()));
            let (mut reader, sink) = (master.try_clone().unwrap(), out.clone());
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    sink.lock().unwrap().extend_from_slice(&buf[..n]);
                }
            });
            Pty { master, out, child }
        }

        fn screen(&self) -> String {
            String::from_utf8_lossy(&self.out.lock().unwrap()).into_owned()
        }

        // The text since the last frame began.
        fn frame(&self) -> String {
            let s = self.screen();
            s.rsplit("\u{1b}[?2026h").next().unwrap_or("").to_string()
        }

        fn wait(&self, what: &str, done: impl Fn(&str) -> bool) {
            let end = Instant::now() + Duration::from_secs(40);
            while !done(&self.frame()) {
                assert!(
                    Instant::now() < end,
                    "never: {what}\n{}",
                    self.frame().escape_debug()
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        fn type_(&mut self, bytes: &[u8]) {
            self.master.write_all(bytes).unwrap();
        }
    }

    impl Drop for Pty {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    // The row of `name` in the current frame.
    fn row_of(frame: &str, name: &str) -> String {
        frame
            .split("\r\n")
            .find(|l| l.contains(name))
            .unwrap_or("")
            .to_string()
    }

    // The board killed outright while its core is frozen: the guard and `hc events` go within 2 s (the guard sees its
    // stdin end; `hc events` alone would wait on the frozen core), and the core is untouched.
    #[test]
    fn a_board_killed_with_its_core_frozen_takes_guard_and_feed_along() {
        let mut core = DefaultCore::new(PrivateCore::installed());
        core.start();
        let (core_pid, _) = core.pid.unwrap();
        let board = Pty::board(&core.env, &core.dir);
        board.wait("the board", |f| f.contains("live"));
        let board_pid = board.child.id();
        let table = mux_agent::proc::host().table().unwrap();
        let child_of = |table: &[mux_agent::proc::Row], parent: u32, word: &str| {
            table
                .iter()
                .find(|r| {
                    r.ppid == parent && r.argv.as_ref().is_some_and(|a| a.iter().any(|x| x == word))
                })
                .map(|r| r.pid)
        };
        let guard = child_of(&table, board_pid, "feed-guard").expect("the guard under the board");
        let events = child_of(&table, guard, "events").expect("hc events under the guard");
        // SAFETY: the private core this test started, then the board it started.
        unsafe {
            libc::kill(core_pid as libc::pid_t, libc::SIGSTOP);
            libc::kill(board_pid as libc::pid_t, libc::SIGKILL);
        }
        let end = Instant::now() + Duration::from_secs(2);
        let gone = loop {
            let table = mux_agent::proc::host().table().unwrap_or_default();
            let left: Vec<u32> = [guard, events]
                .into_iter()
                .filter(|p| table.iter().any(|r| r.pid == *p))
                .collect();
            if left.is_empty() || Instant::now() >= end {
                break left;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        // SAFETY: the frozen private core, thawed before any assertion can end the test.
        unsafe { libc::kill(core_pid as libc::pid_t, libc::SIGCONT) };
        assert!(
            gone.is_empty(),
            "still running 2 s after the board: {gone:?}"
        );
        let table = mux_agent::proc::host().table().unwrap();
        assert!(
            table.iter().any(|r| r.pid == core_pid),
            "the core was touched"
        );
        drop(board);
    }

    #[test]
    fn the_board_follows_an_agent_rings_once_and_writes_no_label() {
        let mut core = DefaultCore::new(PrivateCore::installed());
        core.start();
        let script = core.dir.join("agent.sh");
        std::fs::write(
            &script,
            "o(){ printf '\\033]7501;state=%s:app=claude\\033\\\\' \"$1\"; }\n\
             sleep 3; o working; sleep 3; o blocked; sleep 3; o working; sleep 2; o idle; sleep 120\n",
        )
        .unwrap();
        let script = script.to_string_lossy().into_owned();
        let cwd = core.dir.join("demo/alpha").to_string_lossy().into_owned();
        let run = core.hc(&[
            "run",
            "--bg",
            "--no-notify",
            "--name",
            "alpha",
            "--cwd",
            &cwd,
            "--",
            "sh",
            &script,
        ]);
        assert_eq!(run.code, 0, "{run:?}");
        let labels = |core: &DefaultCore| -> Value {
            let v: Value =
                serde_json::from_str(core.hc(&["get", "alpha", "--json"]).stdout.trim()).unwrap();
            v["labels"].clone()
        };
        let before = labels(&core);
        let mut board = Pty::board(&core.env, &core.dir);
        board.wait("working", |f| row_of(f, "alpha").contains("working"));
        board.wait("needs you", |f| row_of(f, "alpha").contains("needs you"));
        board.wait("done", |f| row_of(f, "alpha").contains("done"));
        assert_eq!(
            board.screen().matches('\u{7}').count(),
            1,
            "one BEL on entering needs you"
        );
        assert_eq!(labels(&core), before, "the board wrote a label");

        // Enter takes over; the attach killed outright comes back to the board, and the agent lives on.
        board.type_(b"\r");
        let board_pid = board.child.id();
        let end = Instant::now() + Duration::from_secs(20);
        let attach = loop {
            let table = mux_agent::proc::host().table().unwrap();
            if let Some(r) = table.iter().find(|r| {
                r.ppid == board_pid
                    && r.argv
                        .as_ref()
                        .is_some_and(|a| a.iter().any(|x| x == "attach"))
            }) {
                break r.pid;
            }
            assert!(Instant::now() < end, "no attach under the board");
            std::thread::sleep(Duration::from_millis(50));
        };
        // The board's screen was entered this many times before the takeover: the board is back only when it enters
        // once more. A wait on the frame's text alone is no proof: the last frame from before the attach can still
        // hold it while the attach runs, and a `q` typed then is the handback's to drop.
        let entered = board.screen().matches("\u{1b}[?1049h").count();
        // SAFETY: the attach the board just started.
        unsafe { libc::kill(attach as libc::pid_t, libc::SIGKILL) };
        let end = Instant::now() + Duration::from_secs(40);
        while board.screen().matches("\u{1b}[?1049h").count() <= entered {
            assert!(Instant::now() < end, "the board never came back");
            std::thread::sleep(Duration::from_millis(50));
        }
        board.wait("the board again", |f| {
            f.contains("board") && f.contains("alpha")
        });
        let got: Value =
            serde_json::from_str(core.hc(&["get", "alpha", "--json"]).stdout.trim()).unwrap();
        assert_eq!(got["state"], "live", "the agent did not survive its attach");
        assert_eq!(labels(&core), before, "the board wrote a label");
        board.type_(b"q");
        let end = Instant::now() + Duration::from_secs(10);
        while board.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "q did not end the board");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
