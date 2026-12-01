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
    base.join(mux_agent::util::fixture_name("mxl-"))
}

type OsEnv = Vec<(std::ffi::OsString, std::ffi::OsString)>;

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

/// Stops `core` and removes its folder `dir`, that exact folder, only once the stop is confirmed: hc's stop succeeded
/// and the core's pid, read with its start before the stop, has left the process table. `guard` (the test's own stop
/// guard, if any) is dropped first, so nothing runs hc in the folder after it goes. A core that did not stop is left
/// running and its folder kept, and the test fails naming the pid and the folder.
fn stop_then_remove(
    mut core: PrivateCore,
    guard: Option<Stop>,
    hc: &Path,
    env: &OsEnv,
    dir: &Path,
) {
    let pid = status(hc, env)["pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .unwrap_or_else(|| {
            panic!(
                "the core names no pid; its folder {} is kept",
                dir.display()
            )
        });
    let start = mux_agent::proc::host()
        .row(pid)
        .and_then(|r| r.start)
        .unwrap_or_else(|| {
            panic!(
                "the core {pid}'s start cannot be read; its folder {} is kept",
                dir.display()
            )
        });
    assert!(
        core.stop(),
        "the core {pid} did not stop; its folder {} is kept",
        dir.display()
    );
    drop(core);
    drop(guard);
    // Waited on the condition; the bound only catches a core that never exits.
    let end = Instant::now() + Duration::from_secs(30);
    while private_core::listed(pid, Some(start)) {
        assert!(
            Instant::now() < end,
            "the core {pid} still runs after its stop; its folder {} is kept",
            dir.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    std::fs::remove_dir_all(dir).unwrap_or_else(|e| {
        panic!(
            "the folder {} of the stopped core {pid}: {e}",
            dir.display()
        )
    });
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
    let dir = root();
    let hc = PrivateCore::installed();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut core = PrivateCore::new(hc.clone(), &dir, &path);
    let env = env_of(&core);
    core.start();
    let first = status(&hc, &env);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(status(&hc, &env)["pid"], first["pid"]);
    stop_then_remove(core, None, &hc, &env, &dir);
}

// Decision 2: the core `captured` started (its kill-on-close job closed since) and a feed run and cancelled leave the
// same core answering. Events come one per line.
#[test]
fn a_cancelled_feed_leaves_its_core_and_events_come_line_by_line() {
    let dir = root();
    let hc = PrivateCore::installed();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut core = PrivateCore::new(hc.clone(), &dir, &path);
    let env = env_of(&core);
    // From the first start on, the core is stopped however this test ends; the fixture's own stop follows.
    let guard = Stop(hc.clone(), env.clone());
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
    let feed_guard = feed.pid();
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
        !table.iter().any(|r| r.pid == feed_guard),
        "the guard {feed_guard} survived"
    );
    stop_then_remove(core, Some(guard), &hc, &env, &dir);
}

#[cfg(unix)]
mod pty {
    use super::*;
    use std::io::{Read, Write};
    use std::os::fd::FromRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex};

    // How long `server start` may take: a slow runner must not turn a start that is still binding into a core that
    // never bound.
    const START: Duration = Duration::from_secs(30);
    // How long every other hc call may take. Each is one request to a core that is already bound (`server status`,
    // `get`, `run --bg`, `server stop`); none waits on an agent, and the board's events come through the board, not
    // through these calls. 10 s is many times what such a request takes, and a stop that runs out of it falls to the
    // checked kill of the very process this fixture started.
    const CALL: Duration = Duration::from_secs(10);

    // The budget of one hc call: START for the start, CALL for every other call.
    fn budget(args: &[&str]) -> Duration {
        if args == ["server", "start"] {
            START
        } else {
            CALL
        }
    }

    // A private `default` core: no HC_* at all, private HOME and XDG folders, so the default socket is under `dir`.
    struct DefaultCore {
        dir: PathBuf,
        env: OsEnv,
        hc: PathBuf,
        // The core this fixture started, by pid and process start, for a kill only if its stop fails.
        pid: Option<(u32, Option<i64>)>,
        // The socket was found under this fixture's runtime folder: only then is the core it reached its own.
        proven: bool,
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
                (
                    mux_agent::state::lock::TEST_LOCKS,
                    private_core::private_env::test_locks(&dir)
                        .to_string_lossy()
                        .into_owned(),
                ),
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
            }
        }

        fn hc(&self, args: &[&str]) -> spawn::Out {
            self.try_hc(args).unwrap()
        }

        fn try_hc(&self, args: &[&str]) -> std::io::Result<spawn::Out> {
            spawn::captured_env(&self.hc, args, budget(args), &self.env)
        }

        fn start(&mut self) {
            let started = self.try_hc(&["server", "start"]);
            // The socket is ours: under this fixture's runtime folder, never the user's. Proven right after the start,
            // before anything else can fail, so a core this fixture started is always stopped.
            // A socket hc made under this fixture's private XDG_RUNTIME_DIR (wherever in it this hc version puts
            // it): a socket, not a folder or a file a failed start left.
            self.proven = has_socket(&self.dir.join("run"), 4);
            assert!(
                self.proven,
                "the default core's socket is not under the private runtime folder"
            );
            assert_eq!(started.unwrap().code, 0);
            let status: Value =
                serde_json::from_str(self.hc(&["server", "status", "--json"]).stdout.trim())
                    .unwrap();
            let pid = status["pid"].as_u64().map(|p| p as u32);
            let table = mux_agent::proc::host().table().unwrap();
            self.pid = pid.map(|p| (p, table.iter().find(|r| r.pid == p).and_then(|r| r.start)));
        }
    }

    // Whether a Unix socket is under `dir`, at most `depth` folders down; links are not followed.
    fn has_socket(dir: &Path, depth: u32) -> bool {
        use std::os::unix::fs::FileTypeExt;
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        entries.flatten().any(|e| {
            e.file_type().is_ok_and(|t| {
                t.is_socket() || (t.is_dir() && depth > 0 && has_socket(&e.path(), depth - 1))
            })
        })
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
            if !stopped && let Some((pid, start)) = self.pid {
                let host = mux_agent::proc::host();
                if let Some(opened) = host.open(pid).filter(|o| Some(o.start) == start) {
                    host.kill(opened);
                }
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

    // Only `server start` keeps the start budget, 30 s; every other call keeps the call budget, 10 s. Both values are
    // pinned here, so neither changes without this test.
    #[test]
    fn only_the_start_keeps_the_start_budget() {
        assert_eq!(START, Duration::from_secs(30));
        assert_eq!(CALL, Duration::from_secs(10));
        assert_eq!(budget(&["server", "start"]), START);
        for args in [
            &["server", "status", "--json"][..],
            &["server", "stop"],
            &["get", "alpha", "--json"],
            &["run", "--bg", "--no-notify", "--name", "alpha"],
            &["server"],
            &["start"],
            &[],
        ] {
            assert_eq!(budget(args), CALL, "{args:?}");
        }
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
