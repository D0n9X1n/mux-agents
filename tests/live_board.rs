//! `mux-agent board` and its feed on private cores (spec A, live): events arrive one line each, a cancelled feed
//! leaves its core answering with the same id (decision 2, the gate for Windows), and on Unix the board follows an
//! agent's OSC 7501 states in a pty, rings once, and writes no label.
#![cfg(feature = "live")]
#[path = "support/bounded.rs"]
mod bounded;
#[path = "support/private_core.rs"]
mod private_core;
#[path = "support/teardown.rs"]
mod teardown;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mux_agent::spawn::{self, Got};
use private_core::PrivateCore;
use serde_json::Value;
use teardown::Root;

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
    let root = Root::make("mxl-");
    let dir = root.path().to_path_buf();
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
    let root = Root::make("mxl-");
    let dir = root.path().to_path_buf();
    let hc = PrivateCore::installed();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut core = PrivateCore::new(hc.clone(), &dir, &path);
    let env = env_of(&core);
    // Registered on the root before the first start: whatever core runs on its endpoint is stopped through the one
    // proof however this test ends.
    core.register();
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
    // The fixture's own start finds it running (no new core), just started (an uptime under 10 s).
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
    assert!(core.stop());
}

#[cfg(unix)]
mod pty {
    use super::*;
    use std::io::{Read, Write};
    use std::os::fd::FromRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Mutex};

    // How long `server start` may take: a slow runner must not turn a start that is still binding into a core that
    // never bound.
    const START: Duration = Duration::from_secs(30);
    // How long every other hc call may take. Each is one request to a core that is already bound (`server status`,
    // `get`, `run --bg`); none waits on an agent, and the board's events come through the board, not through these
    // calls. 10 s is many times what such a request takes. The core is stopped only by its root, through hc.
    const CALL: Duration = Duration::from_secs(10);

    // The budget of one hc call: START for the start, CALL for every other call.
    fn budget(args: &[&str]) -> Duration {
        if args == ["server", "start"] {
            START
        } else {
            CALL
        }
    }

    // A private `default` core: no HC_* at all, private HOME and XDG folders inside a teardown root, so the default
    // socket is under it. Registered on the root before its start, so the root's release stops whatever core runs on
    // that endpoint through the one proof; a start counts only with an uptime under 10 s.
    struct DefaultCore {
        dir: PathBuf,
        env: OsEnv,
        hc: PathBuf,
        // Declared last: released once everything above has dropped.
        root: Root,
    }

    impl DefaultCore {
        fn new(hc: PathBuf) -> DefaultCore {
            let root = Root::make("mxl-");
            let dir = root.path().to_path_buf();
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
            DefaultCore { dir, env, hc, root }
        }

        fn hc(&self, args: &[&str]) -> spawn::Out {
            self.try_hc(args).unwrap()
        }

        fn try_hc(&self, args: &[&str]) -> std::io::Result<spawn::Out> {
            spawn::captured_env(&self.hc, args, budget(args), &self.env)
        }

        fn start(&mut self) {
            let link = Arc::new(teardown::HcCore::new(self.hc.clone(), &self.env, &self.dir));
            self.root.handle().core(link.clone());
            teardown::CoreLink::start(link.as_ref())
                .unwrap_or_else(|e| panic!("the default core is not proven this fixture's: {e}"));
        }
    }

    // A fake hc for DefaultCore: logs every call to `log`, and runs `start` for `server start`.
    fn fake_hc(fake: &Root, start: &str) -> (PathBuf, PathBuf) {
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
        (hc, log)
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

    // A start that is not proven (it fails after making the runtime folders, leaves a file that is not a socket, or
    // reports no fresh core) stops nothing: no core answers on the endpoint, so the root sends no stop, and its folder
    // goes once nothing holds it.
    #[test]
    fn a_start_that_is_not_proven_stops_nothing() {
        for start in [
            "mkdir -p \"$XDG_RUNTIME_DIR/herdr-core\"; exit 1",
            "mkdir -p \"$XDG_RUNTIME_DIR/herdr-core\" && : > \"$XDG_RUNTIME_DIR/herdr-core/default.sock\"",
            "echo '{\"pid\":1,\"uptime_ms\":99999}'",
        ] {
            let fake = Root::make("mxl-");
            let (hc, log) = fake_hc(&fake, start);
            let mut core = DefaultCore::new(hc.clone());
            let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| core.start()));
            assert!(started.is_err(), "{start}: proven");
            // Dropped outside the unwind: a root kept by its release fails the test here, not as a note.
            drop(core);
            let calls = std::fs::read_to_string(&log).unwrap();
            assert!(
                !calls.contains("server stop"),
                "{start}: a core not proven private was stopped: {calls:?}"
            );
        }
    }

    struct Pty {
        master: std::fs::File,
        out: Arc<Mutex<Vec<u8>>>,
        // The board, this test's own child: None once reaped, so it is never signalled after.
        child: Option<bounded::Spawned>,
        pid: u32,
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
            let pid = child.id();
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
            Pty {
                master,
                out,
                child: Some(child),
                pid,
            }
        }

        // SIGKILL of the board, this test's own unreaped child.
        fn kill_board(&mut self) {
            if let Some(child) = self.child.as_mut() {
                let _ = child.kill_unreaped();
            }
        }

        // Whether the board has exited (reaped here, so nothing is sent to its pid again).
        fn ended(&mut self) -> bool {
            let Some(child) = self.child.take() else {
                return true;
            };
            match child.try_wait() {
                Ok(bounded::Waited::Exited(_)) => true,
                Ok(bounded::Waited::Running(c)) | Err((c, _)) => {
                    self.child = Some(c);
                    false
                }
            }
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
            if let Some(child) = self.child.take() {
                let _ = child.end();
            }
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

    // The board killed outright while its feed waits on a core that never answers: the guard sees its stdin end and
    // takes `hc events` along (a feed waiting on such a core would never end by itself), and the core's endpoint is
    // untouched. The core is an endpoint of this test's own, accepting and never answering; the feed is a fake hc's
    // `events`, which prints a snapshot and then waits on that endpoint. Only the board, this test's child, is
    // signalled.
    #[test]
    fn a_board_killed_while_its_core_never_answers_takes_guard_and_feed_along() {
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        let root = Root::make("mxl-");
        let dir = root.path().to_path_buf();
        let endpoint = dir.join("c.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        let (accepted, closed) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let core = {
            let (accepted, closed) = (accepted.clone(), closed.clone());
            std::thread::spawn(move || {
                if let Ok((mut conn, _)) = listener.accept() {
                    accepted.store(true, Ordering::SeqCst);
                    let mut buf = [0u8; 256];
                    while matches!(conn.read(&mut buf), Ok(n) if n > 0) {}
                    closed.store(true, Ordering::SeqCst);
                }
                // Still listening, never answering, until the test is done with it.
                let _ = stopped.recv();
                drop(listener);
            })
        };
        let bin = dir.join("bin");
        std::fs::create_dir(&bin).unwrap();
        // The board runs every hc call from HOME: it must exist.
        std::fs::create_dir(dir.join("home")).unwrap();
        let snapshot = r#"{"channel":null,"seq":0,"terminals":[{"address":"t1","name":"alpha","cwd":"/tmp/demo/alpha","state":"live","status":{"app":"claude","state":"working"},"status_ms":0,"turn":0,"labels":{}}]}"#;
        let hc = bin.join("hc");
        std::fs::write(
            &hc,
            format!(
                "#!/bin/sh\ncase \"$1\" in\n  --version) echo 'hc 0.1.22' ;;\n  server) case \"$2\" in\n    start) exit 0 ;;\n    status) echo '{{\"core\":{{\"id\":\"fakecore0123456789abcdef\",\"name\":\"x\"}},\"pid\":1}}' ;;\n  esac ;;\n  events) printf '%s\\n' '{snapshot}'\n    exec python3 -c 'import socket,sys; s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); s.recv(1)' '{}' ;;\nesac\n",
                endpoint.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The fake answers its version check: a broken fake fails here, not as a board that never drew.
        let mut version = std::process::Command::new(&hc);
        private_core::private_env::private_env(&mut version, &dir);
        let version = bounded::output(version.arg("--version"), bounded::LIMIT).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&version.stdout).trim(),
            "hc 0.1.22",
            "the fake hc: {version:?}"
        );
        let p = |s: &str| dir.join(s).to_string_lossy().into_owned();
        let env: OsEnv = [
            ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
            ("HOME", p("home")),
            ("TERM", "xterm-256color".into()),
            ("MUX_AGENTS_STATE", p("state")),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        let mut board = Pty::board(&env, &dir);
        board.wait("the board", |f| f.contains("alpha"));
        let end = Instant::now() + Duration::from_secs(30);
        while !accepted.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < end,
                "the feed never reached the core's endpoint"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let table = mux_agent::proc::host().table().unwrap();
        let guard = table
            .iter()
            .find(|r| {
                r.ppid == board.pid
                    && r.argv
                        .as_ref()
                        .is_some_and(|a| a.iter().any(|x| x == "feed-guard"))
            })
            .map(|r| r.pid)
            .expect("the guard under the board");
        let feed = table
            .iter()
            .find(|r| r.ppid == guard)
            .map(|r| r.pid)
            .expect("the feed under the guard");
        board.kill_board();
        // Waited on the condition; the bound only catches a guard that never ends its feed.
        let end = Instant::now() + Duration::from_secs(30);
        let gone = loop {
            let table = mux_agent::proc::host().table().unwrap_or_default();
            let left: Vec<u32> = [guard, feed]
                .into_iter()
                .filter(|p| table.iter().any(|r| r.pid == *p))
                .collect();
            if (left.is_empty() && closed.load(Ordering::SeqCst)) || Instant::now() >= end {
                break left;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let untouched = teardown::reach(&endpoint) == teardown::Reach::Accepted;
        let _ = stop.send(());
        core.join().unwrap();
        assert!(
            gone.is_empty(),
            "still running after the board was killed: {gone:?}"
        );
        assert!(
            closed.load(Ordering::SeqCst),
            "the feed's connection to the core never closed"
        );
        assert!(untouched, "the core's endpoint was touched");
        assert!(board.ended(), "the killed board was not reaped");
        drop(board);
        drop(root);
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

        // Enter takes over; ctrl+\\ leaves the attach and comes back to the board, and the agent lives on.
        board.type_(b"\r");
        let board_pid = board.pid;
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
        // ctrl+\\ on the attach's own terminal: hc's detach key. Nothing is signalled.
        let _ = attach;
        board.type_(b"\x1c");
        let end = Instant::now() + Duration::from_secs(40);
        while board.screen().matches("\u{1b}[?1049h").count() <= entered {
            assert!(Instant::now() < end, "the board never came back");
            std::thread::sleep(Duration::from_millis(50));
        }
        // A frame the new board drew itself: one that starts after its own screen entry. The last frame on the screen
        // can still be the old board's, drawn before the attach, while the new board has not read its terminal yet.
        let end = Instant::now() + Duration::from_secs(40);
        loop {
            let screen = board.screen();
            let since_entry = screen.rsplit("\u{1b}[?1049h").next().unwrap_or("");
            let drawn = since_entry
                .split("\u{1b}[?2026h")
                .skip(1)
                .any(|f| f.contains("board") && f.contains("alpha"));
            if drawn {
                break;
            }
            assert!(
                Instant::now() < end,
                "the new board never drew\n{}",
                board.frame().escape_debug()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let got: Value =
            serde_json::from_str(core.hc(&["get", "alpha", "--json"]).stdout.trim()).unwrap();
        assert_eq!(got["state"], "live", "the agent did not survive its attach");
        assert_eq!(labels(&core), before, "the board wrote a label");
        board.type_(b"q");
        let end = Instant::now() + Duration::from_secs(10);
        while !board.ended() {
            assert!(Instant::now() < end, "q did not end the board");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
