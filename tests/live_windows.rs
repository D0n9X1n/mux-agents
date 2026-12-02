#![cfg(all(windows, feature = "live"))]
//! Windows live tests for the side bar's clicks and keys: a private rmux server per test (`rmux -L <name>`,
//! never the user's own) whose root pane is `cmd.exe`, with `claude.exe` on PATH as the fake client. Each test
//! drives the bar as a terminal would and checks which pane the multiplexer then has active.
//!
//! Run with `cargo test --features live --test live_windows -- --nocapture`. Without rmux on PATH each test is
//! skipped, unless MUX_AGENTS_LIVE_REQUIRE names `rmux`: then it fails. In CI, rmux 0.10.0 runs from a debug build
//! with RMUX_ALLOW_INTERNAL_DAEMON_IN_CALLER_JOB=1, since a release rmux 0.10.0 cannot start its daemon inside a
//! runner's job object (it fails with "Access is denied").

#[path = "support/private_core.rs"]
mod private_core;

// outcome-2 call 14: every child this harness starts is bounded.
#[path = "support/bounded.rs"]
mod bounded;

// A3c Task 7: readiness barriers (PM calls 12, 26) and the fake client's own guards (PM call 27).
#[path = "support/ready.rs"]
mod ready;

// report-2b: the shared integration fixtures (private root, 150 s wait, deny_queries); occupy-3 uses them here.
mod native;

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

// outcome-2 call 14 (build checklist 4): a child past its bound is killed and refused `TimedOut` well before its own
// end (`cmd.exe /C ping`, about 29 s); a watched child past its bound is killed by its watchdog. Needs no rmux.
#[test]
fn a_child_past_its_bound_is_killed_and_refused() {
    let begun = Instant::now();
    let mut pinger = Command::new("cmd.exe");
    pinger.args(["/C", "ping", "-n", "30", "127.0.0.1"]);
    let got = bounded::output(&mut pinger, Duration::from_secs(1));
    assert_eq!(
        got.map(|_| ()).map_err(|e| e.kind()),
        Err(std::io::ErrorKind::TimedOut)
    );
    assert!(
        begun.elapsed() < Duration::from_secs(10),
        "{:?}",
        begun.elapsed()
    );
    let mut held = bounded::spawn(
        Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null()),
        Duration::from_secs(1),
    )
    .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while held.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < end,
            "the watchdog never killed the watched child"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

// o3 call 34 N4: a slow diagnostic run on a bounded child's handle never holds the watchdog off: the child, bounded at
// 1 s, is killed while a 4 s diagnostic still runs. Needs no rmux.
#[test]
fn a_diagnostic_on_a_bounded_child_never_blocks_its_watchdog() {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    let mut ping = Command::new("ping");
    ping.args(["-n", "60", "127.0.0.1"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    let mut child = bounded::spawn(&mut ping, Duration::from_secs(1)).unwrap();
    let handle = child.handle();
    std::thread::sleep(Duration::from_secs(4)); // the slow diagnostic
    // SAFETY: the child's own process handle, alive while `child` is; a zero timeout only polls.
    let exited_during = unsafe { WaitForSingleObject(handle, 0) == WAIT_OBJECT_0 };
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        exited_during,
        "the watchdog killed the child while the diagnostic ran"
    );
}

// o2 call 29 (QA F3): `bounded::output` never answers success with output it did not finish reading. The child
// prints and exits while a descendant keeps its stdout open about 8 s: refused `TimedOut` naming stdout, within the
// 5 s grace and the 1 s release (so the read handle was dropped, not left blocked until the descendant ends). A
// normal child keeps its whole output, past one pipe buffer. Needs no rmux.
#[test]
fn bounded_output_never_answers_with_unread_output() {
    let begun = Instant::now();
    let mut held = Command::new("cmd.exe");
    // The descendant (an inner cmd) holds stdout and writes nothing: only a cancelled read can drop the handle.
    held.args([
        "/C",
        "echo",
        "expected",
        "output",
        "&",
        "start",
        "/b",
        "cmd",
        "/c",
        "ping -n 9 127.0.0.1 >nul",
    ]);
    let got = bounded::output(&mut held, bounded::LIMIT);
    let took = begun.elapsed();
    let err = got.map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let err = match err {
        Ok(stdout) => {
            panic!("answered success with stdout {stdout:?} while a descendant held the pipe")
        }
        Err(e) => e,
    };
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "{err}");
    assert!(err.to_string().contains("stdout"), "{err}");
    assert!(
        !err.to_string().contains("could not be stopped"),
        "the read handle was not dropped: {err}"
    );
    assert!(
        took < Duration::from_millis(7500),
        "the read handle was not dropped: {took:?}"
    );
    let mut full = Command::new("cmd.exe");
    full.args([
        "/C",
        "for",
        "/L",
        "%i",
        "in",
        "(1,1,3000)",
        "do",
        "@echo",
        "line-%i",
    ]);
    let out = bounded::output(&mut full, bounded::LIMIT).unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(text.lines().count(), 3000, "the whole output");
    assert_eq!(text.lines().last(), Some("line-3000"));
}

// Generous for loaded runners: a wait only runs this long when something is wrong.
const WAIT: Duration = Duration::from_secs(60);
const MUX_AGENT: &str = env!("CARGO_BIN_EXE_mux-agent");
// The pane's mouse reporting, as the multiplexer tracks it: `11` once the bar wrote ENABLE, `00` after DISABLE.
const MOUSE: &str = "#{mouse_any_flag}#{mouse_sgr_flag}";
/// One test's server and temp dir; dropping it ends the fake clients, kills the server and removes the dir.
struct Live {
    core: private_core::PrivateCore,
    // Further private cores a test started inside `dir` (`other_core`): their panes live on this server, so they are
    // finished after it is gone, with `core`, whether the test passed or unwinds.
    others: Vec<private_core::PrivateCore>,
    socket: String,
    dir: PathBuf,
    root: String,
}

impl Live {
    /// A server whose one pane runs `cmd.exe`, or None (with a message) when rmux is not installed and not
    /// required.
    fn start() -> Option<Live> {
        let required = std::env::var("MUX_AGENTS_LIVE_REQUIRE")
            .unwrap_or_default()
            .split(',')
            .any(|m| m.trim() == "rmux");
        let path = std::env::var("PATH").unwrap_or_default();
        if mux_agent::mux::find_on_path("rmux.exe", &path).is_none() {
            assert!(!required, "MUX_AGENTS_LIVE_REQUIRE names rmux: not on PATH");
            eprintln!("skipped: no rmux on PATH");
            return None;
        }
        static N: AtomicU32 = AtomicU32::new(0);
        let socket = format!(
            "mxit-{}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed),
            &mux_agent::util::hex_id().unwrap()[..6]
        );
        // A new folder of a fresh name: never one removed first, whose core may still run.
        let dir = std::env::temp_dir().join(&socket);
        std::fs::create_dir(&dir).unwrap();
        for sub in ["bin", "state"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        for alias in ["claude.exe", "copilot.exe"] {
            std::fs::copy(
                env!("CARGO_BIN_EXE_fake-client"),
                dir.join("bin").join(alias),
            )
            .unwrap();
            assert!(
                dir.join("bin").join(alias).is_file(),
                "{alias} alias installed"
            );
        }
        std::fs::write(dir.join("task.txt"), "say hi").unwrap();
        let mut path = dir.join("bin").into_os_string();
        path.push(";");
        path.push(Path::new(MUX_AGENT).parent().unwrap());
        if let Some(rest) = std::env::var_os("PATH") {
            path.push(";");
            path.push(rest);
        }
        let core =
            private_core::PrivateCore::new(private_core::PrivateCore::installed(), &dir, &path);
        // Built before any server starts, so a failed start still kills whatever began.
        let mut live = Live {
            core,
            others: Vec::new(),
            socket,
            dir,
            root: String::new(),
        };
        match crate::bounded::output(live.rmux().arg("-V"), crate::bounded::LIMIT) {
            Ok(out) if out.status.success() => {
                eprintln!("rmux: {}", String::from_utf8_lossy(&out.stdout).trim());
            }
            other => {
                assert!(!required, "MUX_AGENTS_LIVE_REQUIRE names rmux: {other:?}");
                eprintln!("skipped: no rmux on PATH");
                return None;
            }
        }
        live.core.start();
        live.root = live.new_session("it");
        Some(live)
    }

    /// A detached session `name` whose one pane runs `cmd.exe` with the private core's environment and this test's
    /// state root (`MUX_AGENTS_STATE`); its pane id, once the prompt shows. Every session of a test is made here, so
    /// each gets the same environment as the first.
    fn new_session(&self, name: &str) -> String {
        let mut start = self.rmux();
        start.args(["new-session", "-d", "-s", name, "-x", "200", "-y", "50"]);
        for (key, value) in &self.core.env {
            start.arg("-e").arg(assign(key, value));
        }
        start.arg("-e").arg(assign(
            "MUX_AGENTS_STATE",
            self.dir.join("state").as_os_str(),
        ));
        let out = crate::bounded::output(start.arg("cmd.exe"), crate::bounded::LIMIT).unwrap();
        assert!(out.status.success(), "new-session {name}: {out:?}");
        let pane = self
            .call(&["list-panes", "-t", name, "-F", "#{pane_id}"])
            .trim()
            .to_string();
        self.prompt(&pane);
        pane
    }

    /// The server and every client need the same environment to resolve the named pipe.
    fn rmux(&self) -> Command {
        let mut command = Command::new("rmux");
        self.core.apply(&mut command);
        command.arg("-L").arg(&self.socket);
        command
    }

    /// `rmux -L <socket> <args>`; panics unless it succeeds, and answers its stdout.
    fn call(&self, args: &[&str]) -> String {
        let out = crate::bounded::output(self.rmux().args(args), crate::bounded::LIMIT).unwrap();
        assert!(out.status.success(), "rmux {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Types `text` literally into `pane`.
    fn keys(&self, pane: &str, text: &str) {
        self.send_keys(&["send-keys", "-t", pane, "-l", text]);
    }

    /// Types `text` into `pane`, then Enter.
    fn line(&self, pane: &str, text: &str) {
        self.keys(pane, text);
        self.send_keys(&["send-keys", "-t", pane, "Enter"]);
    }

    /// `send-keys`, retried for up to 10 s while rmux answers that the pane's index is not in its window. rmux turns
    /// a pane id into `session:window.pane` and can read an index a sibling pane's close has just shifted; a refused
    /// `send-keys` typed nothing, so the retry types it once. Any other refusal fails at once.
    fn send_keys(&self, args: &[&str]) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let out =
                crate::bounded::output(self.rmux().args(args), crate::bounded::LIMIT).unwrap();
            if out.status.success() {
                return;
            }
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                stale_pane_index(&err) && Instant::now() < end,
                "rmux {args:?}: {out:?}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn field(&self, pane: &str, format: &str) -> String {
        self.call(&["display-message", "-p", "-t", pane, format])
            .trim()
            .to_string()
    }

    /// The pane's screen, wrapped lines joined.
    fn screen(&self, pane: &str) -> String {
        self.call(&["capture-pane", "-p", "-J", "-t", pane])
    }

    /// Waits for `cmd.exe` in `pane` to show its prompt.
    fn prompt(&self, pane: &str) {
        self.wait("the cmd.exe prompt", || {
            self.screen(pane)
                .lines()
                .any(|l| l.trim_end().ends_with('>'))
                .then_some(())
        });
    }

    /// The active pane of the active window.
    fn focused(&self) -> String {
        self.call(&[
            "list-panes",
            "-a",
            "-F",
            "#{pane_id}|#{window_active}|#{pane_active}",
        ])
        .lines()
        .filter(|r| r.ends_with("|1|1"))
        .map(|r| r.split('|').next().unwrap().to_string())
        .collect::<Vec<_>>()
        .join(",")
    }

    /// Makes the root pane the active one again.
    fn focus_root(&self) {
        let window = self.field(&self.root, "#{window_id}");
        self.call(&["select-window", "-t", &window]);
        self.call(&["select-pane", "-t", &self.root]);
    }

    /// Polls `ready` until it answers, for up to `WAIT`; panics naming `what` when it never does.
    fn wait<T>(&self, what: &str, ready: impl FnMut() -> Option<T>) -> T {
        self.wait_or(what, ready, String::new)
    }

    /// `wait`, whose panic also carries what `diagnose` says at the timeout.
    fn wait_or<T>(
        &self,
        what: &str,
        mut ready: impl FnMut() -> Option<T>,
        diagnose: impl FnOnce() -> String,
    ) -> T {
        let end = Instant::now() + WAIT;
        loop {
            if let Some(value) = ready() {
                return value;
            }
            if Instant::now() >= end {
                panic!("timed out waiting for {what}\n{}", diagnose());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// mux-agent typed into the root pane; its JSON reply, whatever it says.
    fn run_any(&self, args: &[&str]) -> Value {
        self.run_any_in(&self.root, args)
    }

    /// `run_any` typed into `pane` (cascade-3d call 26: a person's command from a pane in the team's session).
    fn run_any_in(&self, pane: &str, args: &[&str]) -> Value {
        let done = self.dir.join("call.done");
        let out = self.dir.join("call.json");
        let _ = std::fs::remove_file(&done);
        let args = args
            .iter()
            .map(|s| format!("\"{s}\""))
            .collect::<Vec<_>>()
            .join(" ");
        self.line(
            pane,
            &format!(
                "\"{MUX_AGENT}\" {args} > \"{}\" & echo done> \"{}\"",
                out.display(),
                done.display()
            ),
        );
        self.wait_or(
            &format!("command reply to {args}"),
            || done.exists().then_some(()),
            || format!("pane {pane}:\n{}", self.screen(pane)),
        );
        serde_json::from_str(&std::fs::read_to_string(out).unwrap()).unwrap()
    }

    /// `run_any`, whose reply must be `ok`.
    fn run(&self, args: &[&str]) -> Value {
        let v = self.run_any(args);
        assert_eq!(v["ok"], true, "{v}");
        v
    }

    fn spawn(&self, name: &str) -> Value {
        self.spawn_with(name, "")
    }

    /// `spawn -Client claude -TaskFile <dir>\task.txt -Name <name> <extra>` typed into the root pane; its JSON reply,
    /// which must be `ok`.
    fn spawn_with(&self, name: &str, extra: &str) -> Value {
        let file = |ext: &str| self.dir.join(format!("{name}.{ext}"));
        let line = format!(
            "\"{MUX_AGENT}\" spawn -Client claude -TaskFile \"{}\" -Name {name} {extra} > \"{}\" 2> \"{}\" & echo done> \"{}\"",
            self.dir.join("task.txt").display(),
            file("json").display(),
            file("err").display(),
            file("done").display(),
        );
        self.line(&self.root, &line);
        self.wait(&format!("spawn {name}"), || {
            file("done").exists().then_some(())
        });
        let text = std::fs::read_to_string(file("json")).unwrap();
        let err = std::fs::read_to_string(file("err")).unwrap_or_default();
        let reply: Value = serde_json::from_str(&text)
            .unwrap_or_else(|_| panic!("spawn {name}: stdout {text:?}, stderr {err:?}"));
        assert_eq!(reply["ok"], true, "spawn {name}: {reply} {err}");
        reply
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        // The fake clients quit when this file appears; then the server and its panes go. Only then is the core stopped
        // and swept: a pane or client still running could make an hc call that starts the core again. The sweep runs
        // while the core's folder (inside `dir`) is still there; the folder is removed only after, and kept when the
        // core may still run.
        let _ = std::fs::write(self.dir.join("quit"), "");
        std::thread::sleep(Duration::from_millis(500));
        let _ = crate::bounded::output(self.rmux().arg("kill-server"), crate::bounded::LIMIT);
        // The server is gone once a client call that ran to its end is refused (no server to connect to). One that
        // still answers has panes that could start a core after the sweep, and a call that could not run or did not
        // end (no rmux to start, a timeout) shows nothing: either way the folder is kept and nothing is swept as if it
        // were done.
        // Gone means the call ran and was refused for want of a server to connect to: its endpoint is absent. Any other
        // failure (the client could not start, timed out, or failed some other way) shows nothing.
        let gone = (0..40).any(|_| {
            let absent =
                crate::bounded::output(self.rmux().arg("list-sessions"), crate::bounded::LIMIT)
                    .is_ok_and(|out| !out.status.success() && no_server(&out.stderr));
            if !absent {
                std::thread::sleep(Duration::from_millis(250));
            }
            absent
        });
        let mut core_stopped = gone;
        for core in self.others.iter_mut().chain([&mut self.core]) {
            core_stopped &= core.finish();
        }
        if !gone {
            private_core::keep(&self.dir, "the rmux server still answers");
        }
        if !core_stopped {
            let message = format!(
                "private core stop failed; fixture kept at {}",
                self.dir.display()
            );
            if std::thread::panicking() {
                private_core::note(&message);
                return;
            }
            panic!("{message}");
        }
        // Any core inside the folder that kept it (a second core a test started there) keeps the whole folder.
        if kept_core(&self.dir) {
            return;
        }
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.dir).is_ok() || !self.dir.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// Whether an rmux client's stderr says no server answers at its endpoint: "no server running", or a connect that
/// found no pipe or socket there ("error connecting to ..." with a not-found cause). Anything else is not proof.
fn no_server(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    text.contains("no server running")
        || (text.contains("error connecting")
            && [
                "no such file",
                "cannot find the file",
                "os error 2",
                "not found",
            ]
            .iter()
            .any(|cause| text.contains(cause)))
}

#[test]
fn no_server_reads_only_an_absent_endpoint() {
    for absent in [
        "no server running on \\\\.\\pipe\\rmux-x\n",
        "error connecting to \\\\.\\pipe\\rmux-x (The system cannot find the file specified. (os error 2))\n",
        "error connecting to /tmp/rmux-501/x (No such file or directory)\n",
    ] {
        assert!(no_server(absent.as_bytes()), "{absent:?}");
    }
    for other in [
        "",
        "access is denied\n",
        "error connecting to x (timed out)\n",
        "can't find session: s\n",
    ] {
        assert!(!no_server(other.as_bytes()), "{other:?}");
    }
}

/// Whether `dir`, or a folder directly inside it, holds a private core's `core-stop-failed` marker: that core may still
/// run, so its folder must stay.
fn kept_core(dir: &Path) -> bool {
    private_core::kept(dir)
        || std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.path().join("core-stop-failed").exists())
}

/// `NAME=value` for `new-session -e`.
fn assign(name: &str, value: &OsStr) -> OsString {
    let mut text = OsString::from(format!("{name}="));
    text.push(value);
    text
}

fn s(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_else(|| panic!("not a string: {value}"))
        .to_string()
}

/// `rmux -L <socket> <args>` that never panics: its stdout, or its status and stderr.
fn rmux_try(live: &Live, args: &[&str]) -> String {
    match crate::bounded::output(live.rmux().args(args), crate::bounded::LIMIT) {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        Ok(out) => format!("{:?}: {}", out.status, String::from_utf8_lossy(&out.stderr)),
        Err(e) => format!("not run: {e}"),
    }
}

/// diagnosis: None while `bar` is listed and alive; else what explains its exit: every pane with its dead flag
/// and start command, the bar's last screen (its `watch` reply names `ended`), and each spawned member's view.json.
fn bar_gone(live: &Live, bar: &str, spawned: &[&Value]) -> Option<String> {
    let panes = rmux_try(
        live,
        &[
            "list-panes",
            "-a",
            "-F",
            "#{pane_id}|#{pane_dead}|#{window_id}|#{pane_start_command}",
        ],
    );
    let alive = panes.lines().any(|l| l.split('|').take(2).eq([bar, "0"]));
    if alive {
        return None;
    }
    let mut report = format!("list-panes:\n{panes}\nbar screen:\n");
    report.push_str(&rmux_try(live, &["capture-pane", "-p", "-J", "-t", bar]));
    for reply in spawned {
        let id = reply["id"].as_str().unwrap_or("");
        let views: Vec<String> = std::fs::read_dir(live.dir.join("state"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path().join("agents").join(id).join("view.json"))
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .collect();
        report.push_str(&format!("\n{id} view.json: {views:?}"));
    }
    Some(report)
}

/// The 1-based line of `screen` whose second token is `name`: that agent's name line (`◉`/`◌`, then the name).
fn row_at(screen: &str, name: &str) -> Option<usize> {
    screen
        .lines()
        .position(|l| l.split_whitespace().nth(1) == Some(name))
        .map(|i| i + 1)
}

/// Polls `ready` up to `limit`; false when it never held.
fn eventually(limit: Duration, mut ready: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    loop {
        if ready() {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn the_harness_installs_both_client_aliases() {
    let Some(live) = Live::start() else { return };
    for alias in ["claude.exe", "copilot.exe"] {
        assert!(
            live.dir.join("bin").join(alias).is_file(),
            "{alias} alias installed"
        );
    }
}

#[test]
fn hc_worker_and_view_close_survives_focus_stop() {
    let Some(live) = Live::start() else {
        return;
    };
    live.run(&["sidebar", "-Close"]);
    let w = live.spawn("w1");
    let pid: u32 = live.wait("worker session", || {
        std::fs::read_to_string(live.dir.join("clients.log"))
            .ok()?
            .lines()
            .find_map(|p| {
                let r: Value = serde_json::from_str(
                    &std::fs::read_to_string(live.dir.join(format!("client.{p}.json"))).ok()?,
                )
                .ok()?;
                (r["sessionId"] == w["sessionId"])
                    .then(|| p.parse().ok())
                    .flatten()
            })
    });
    let worker: Value = serde_json::from_str(
        &std::fs::read_to_string(live.dir.join(format!("client.{pid}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(worker["env"]["HC_TERMINAL_ID"], w["hcAddress"]);
    assert_eq!(worker["env"]["MUX_AGENTS_GEN"], "0");
    assert!(worker["env"]["TMUX"].is_null() && worker["env"]["RMUX"].is_null());
    std::fs::write(live.dir.join("status.txt"), "checking core").unwrap();
    for (n, (command, key, want)) in [
        (
            "status\t-BodyFile\t{dir}/status.txt",
            "text",
            serde_json::json!("checking core"),
        ),
        (
            "report\tblocked\t-Kind\tquestion",
            "state",
            serde_json::json!("blocked"),
        ),
        (
            "send\tparent\t-BodyFile\t{dir}/status.txt",
            "from",
            serde_json::json!("w1"),
        ),
        ("read", "ids", serde_json::json!([])),
    ]
    .into_iter()
    .enumerate()
    {
        let held = live.dir.join(format!("cmd.{pid}.part"));
        std::fs::write(&held, format!("{command}\n")).unwrap();
        std::fs::rename(held, live.dir.join(format!("cmd.{pid}"))).unwrap();
        let text = live.wait("worker reply", || {
            std::fs::read_to_string(live.dir.join(format!("reply.{pid}.{}.json", n + 1))).ok()
        });
        let r: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r[key], want);
    }
    let first = live.run(&["read"]);
    assert_eq!(first["ids"].as_array().unwrap().len(), 1, "{first}");
    let address = s(&w["hcAddress"]);
    let get =
        || private_core::run(live.core.command(&["get", &address, "--json"]), &live.dir).unwrap();
    let before = get();
    live.call(&["kill-pane", "-t", &s(&w["pane"])]);
    let list = live.run(&["list", "-All"]);
    let row = &list["agents"][0];
    assert_eq!(row["life"], "running");
    assert_eq!(row["view"], "detached");
    assert!(row["pane"].is_null());
    // Nothing is consumed without an ack (4b-i): acking the first batch leaves nothing new.
    let batch = s(&first["batch"]);
    assert_eq!(
        live.run(&["read", "-Deliver", "-Ack", &batch])["ids"],
        serde_json::json!([])
    );
    assert_eq!(get()["state"], "live");
    let focus = live.run(&["focus", "w1"]);
    assert_ne!(focus["pane"], w["pane"]);
    assert_eq!(live.focused(), s(&focus["pane"]));
    let list = live.run(&["list"]);
    assert_eq!(list["agents"][0]["sessionId"], w["sessionId"]);
    assert_eq!(get()["argv"], before["argv"]);
    assert_eq!(
        live.run(&["stop", "w1"]),
        serde_json::json!({"ok":true,"verb":"stop","name":"w1","hcAddress":address,"life":"ended","stopped":true,"unresolved":[]})
    );
    live.wait("finished core terminal", || {
        (get()["state"] == "finished").then_some(())
    });
}

// A worker whose view is closed still reads its own mail (phase 1c): the person sends to it after the view pane
// is gone, and `read` run by the worker in its hc terminal, which has no TMUX or RMUX, returns that message.
#[test]
fn hc_worker_reads_after_its_view_closes() {
    let Some(live) = Live::start() else {
        return;
    };
    live.run(&["sidebar", "-Close"]);
    let w = live.spawn("w1");
    let pid: u32 = live.wait("worker session", || {
        std::fs::read_to_string(live.dir.join("clients.log"))
            .ok()?
            .lines()
            .find_map(|p| {
                let r: Value = serde_json::from_str(
                    &std::fs::read_to_string(live.dir.join(format!("client.{p}.json"))).ok()?,
                )
                .ok()?;
                (r["sessionId"] == w["sessionId"])
                    .then(|| p.parse().ok())
                    .flatten()
            })
    });
    let worker: Value = serde_json::from_str(
        &std::fs::read_to_string(live.dir.join(format!("client.{pid}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(worker["env"]["HC_TERMINAL_ID"], w["hcAddress"]);
    assert_eq!(worker["env"]["MUX_AGENTS_GEN"], "0");
    assert!(worker["env"]["TMUX"].is_null() && worker["env"]["RMUX"].is_null());
    live.call(&["kill-pane", "-t", &s(&w["pane"])]);
    live.wait("the view pane to close", || {
        (!live
            .call(&["list-panes", "-a", "-F", "#{pane_id}"])
            .lines()
            .any(|p| p == s(&w["pane"])))
        .then_some(())
    });
    live.run(&["send", "w1", "-Body", "after the view closed"]);
    // The worker runs `read` in its hc terminal, twice: the message, then (acking it) nothing left.
    let read = |n: u32, cmd: &str| -> Value {
        let held = live.dir.join(format!("cmd.{pid}.part"));
        std::fs::write(&held, format!("{cmd}\n")).unwrap();
        std::fs::rename(held, live.dir.join(format!("cmd.{pid}"))).unwrap();
        let text = live.wait("worker read", || {
            std::fs::read_to_string(live.dir.join(format!("reply.{pid}.{n}.json"))).ok()
        });
        serde_json::from_str(&text).unwrap()
    };
    let first = read(1, "read");
    assert_eq!(first["ok"], true, "{first}");
    // A served batch (4b-i) is one `text`: each entry starts at its header and ends in LF.
    let text = s(&first["text"]);
    let bodies: Vec<&str> = text
        .split("[mux-agent from ")
        .skip(1)
        .map(|e| {
            e.trim_end_matches('\n')
                .split_once('\n')
                .map_or("", |b| b.1)
        })
        .collect();
    assert_eq!(bodies, ["after the view closed"], "{first}");
    // Nothing is consumed without an ack: the second read acks the first batch and finds nothing new.
    let again = read(2, &format!("read\t-Deliver\t-Ack\t{}", s(&first["batch"])));
    assert_eq!(again["ok"], true, "{again}");
    assert_eq!(again["ids"], serde_json::json!([]), "{again}");
}

// Stop an agent, then resume it: the reply names X as `from` and the successor Y (same name, a new hc
// terminal); the client in Y's hc terminal runs `--resume <X's session>` as the last arguments, with no task after
// them; Y's record names X in `resumedFrom`; and the reply's `sidebar` is a live bar in the window of Y's view
// (a bar per window).
#[test]
fn hc_stop_then_resume_returns_with_its_conversation() {
    let Some(live) = Live::start() else {
        return;
    };
    let w = live.spawn("w1");
    let sid = s(&w["sessionId"]);
    ready::wait_conversation(&live.dir, &sid); // PM call 12
    let address = s(&w["hcAddress"]);
    let get = |address: &str| {
        private_core::run(live.core.command(&["get", address, "--json"]), &live.dir).unwrap()
    };
    assert_eq!(
        live.run(&["stop", "w1"]),
        serde_json::json!({"ok":true,"verb":"stop","name":"w1","hcAddress":address,"life":"ended","stopped":true,"unresolved":[]})
    );
    live.wait("finished core terminal", || {
        (get(&address)["state"] == "finished").then_some(())
    });
    let resumed = live.run(&["resume", "w1"]);
    assert_eq!(resumed["from"], w["id"], "{resumed}");
    let y = &resumed["agent"];
    assert_eq!(y["name"], "w1", "{resumed}");
    assert_ne!(y["id"], w["id"], "{resumed}");
    let y_address = s(&y["hcAddress"]);
    assert_ne!(y_address, address, "{resumed}");
    assert_eq!(get(&y_address)["state"], "live");
    // The client hc started in Y's terminal: the fake client's record whose HC_TERMINAL_ID is Y's address.
    let client: Value = live.wait("the resumed client", || {
        std::fs::read_to_string(live.dir.join("clients.log"))
            .ok()?
            .lines()
            .find_map(|p| {
                let r: Value = serde_json::from_str(
                    &std::fs::read_to_string(live.dir.join(format!("client.{}.json", p.trim())))
                        .ok()?,
                )
                .ok()?;
                (r["env"]["HC_TERMINAL_ID"] == y["hcAddress"]).then_some(r)
            })
    });
    let argv: Vec<String> = client["argv"].as_array().unwrap().iter().map(s).collect();
    // notebook-7b V1: the resumed turn is the notebook block.
    assert!(argv.len() >= 3, "{argv:?}");
    assert_eq!(
        argv[argv.len() - 3..],
        [
            "--resume".to_string(),
            sid.clone(),
            mux_agent::agents::notebook::news::HEAD.to_string()
        ],
        "{argv:?}"
    );
    assert!(!argv.iter().any(|a| a == "--fork-session"), "{argv:?}");
    // Y's record, in its server's folder of the state root.
    let record: Value = std::fs::read_dir(live.dir.join("state"))
        .unwrap()
        .find_map(|server| {
            let path = server
                .ok()?
                .path()
                .join("agents")
                .join(s(&y["id"]))
                .join("record.json");
            serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
        })
        .expect("Y's record");
    // V1: Y's view is in view.json, never in its record.
    let view = member_file(&live, &s(&y["id"]), "view.json");
    assert_eq!(record["resumedFrom"], w["id"]);
    assert_eq!(record["sessionId"], w["sessionId"]);
    // The bar kept by the resume: a live pane carrying the side-bar label, in the window of Y's view.
    let bar = s(&resumed["sidebar"]);
    assert!(resumed.get("sidebarError").is_none(), "{resumed}");
    assert_eq!(live.field(&bar, "#{pane_dead}"), "0", "{resumed}");
    assert_eq!(live.field(&bar, "#{@agent-role}"), "sidebar", "{resumed}");
    assert_eq!(
        live.field(&bar, "#{window_id}"),
        s(&view["window"]),
        "{resumed}"
    );
    assert_eq!(
        live.field(&s(&view["pane"]), "#{window_id}"),
        s(&view["window"])
    );
}

// A client whose running image an update renamed (claude.exe.old.<ms>.<pid>) is still the caller's client: `list` run
// by it answers ok instead of refusing `caller`.
#[test]
fn a_client_renamed_by_an_update_still_calls() {
    let Some(live) = Live::start() else {
        return;
    };
    live.line(&live.root, "claude");
    let log = live.dir.join("clients.log");
    let pid: u32 = live.wait("the client to start", || {
        std::fs::read_to_string(&log)
            .ok()?
            .lines()
            .next()?
            .trim()
            .parse()
            .ok()
    });
    let bin = live.dir.join("bin");
    std::fs::rename(
        bin.join("claude.exe"),
        bin.join(format!("claude.exe.old.1794521471990.{pid}")),
    )
    .unwrap();
    let held = live.dir.join(format!("cmd.{pid}.part"));
    std::fs::write(&held, "list\n").unwrap();
    std::fs::rename(&held, live.dir.join(format!("cmd.{pid}"))).unwrap();
    let reply = live.dir.join(format!("reply.{pid}.1.json"));
    let text = live.wait("the list reply", || std::fs::read_to_string(&reply).ok());
    let err =
        std::fs::read_to_string(live.dir.join(format!("reply.{pid}.1.err"))).unwrap_or_default();
    let answer: Value = serde_json::from_str(&text)
        .unwrap_or_else(|_| panic!("list: stdout {text:?}, stderr {err:?}"));
    assert_eq!(answer["ok"], true, "list: {answer} {err}");
}

// on Windows the bar reads its console: it turns mouse reports on, `j` then Enter focuses the first agent, and
// a left click on an agent's name line focuses that agent.
#[test]
fn bar_keys_and_a_click_focus_an_agent() {
    let Some(live) = Live::start() else {
        return;
    };
    let w1 = live.spawn("w1");
    let w2 = live.spawn("w2");
    let bar = s(&w1["sidebar"]);
    let (p1, p2) = (s(&w1["pane"]), s(&w2["pane"]));
    // diagnosis (CI only: rmux's daemon is refused locally): a bar that leaves keeps its last screen, which holds
    // its `watch` reply and so its `ended` reason; a bar gone or dead fails here with what it saw.
    let _ = rmux_try(
        &live,
        &["set-option", "-w", "-t", &bar, "remain-on-exit", "on"],
    );
    live.wait("both agents on the bar", || {
        if let Some(report) = bar_gone(&live, &bar, &[&w1, &w2]) {
            panic!("the bar {bar} left before both agents showed:\n{report}");
        }
        let screen = live.screen(&bar);
        (row_at(&screen, "w1").is_some() && row_at(&screen, "w2").is_some()).then_some(())
    });
    assert_eq!(
        live.field(&bar, MOUSE),
        "11",
        "the bar turned mouse reports on"
    );

    live.focus_root();
    live.keys(&bar, "j");
    live.call(&["send-keys", "-t", &bar, "Enter"]);
    live.wait("j then Enter to focus w1", || {
        (live.focused() == p1).then_some(())
    });

    // A press read within 50 ms of a frame is dropped, as the user may have aimed at the frame before it (sidebar.rs
    // PRESS_GAP). So each try presses just after a redraw, when the next frame is about 1.9 s away: the bar's text
    // changes with every frame while its agents' ages count seconds. A bar busy between frames can still read a press
    // late, so the tries go on until WAIT (the tree tests now run beside this one).
    let mut clicked = false;
    let deadline = Instant::now() + WAIT;
    while !clicked && Instant::now() < deadline {
        live.focus_root();
        let before = live.screen(&bar);
        eventually(Duration::from_secs(3), || live.screen(&bar) != before);
        std::thread::sleep(Duration::from_millis(100));
        let screen = live.screen(&bar);
        let y = row_at(&screen, "w2").unwrap_or_else(|| panic!("no w2 row:\n{screen}"));
        for end in ['M', 'm'] {
            live.keys(&bar, &format!("\x1b[<0;3;{y}{end}"));
        }
        clicked = eventually(Duration::from_secs(3), || live.focused() == p2);
    }
    assert!(
        clicked,
        "a click on w2's row never focused {p2}: {}",
        live.focused()
    );
    assert_eq!(live.field(&bar, MOUSE), "11", "the bar still reads clicks");
}

// Ctrl-C typed into a `watch` run by hand ends it `interrupted`, turns mouse reports off, and leaves the shell
// taking typed lines again.
#[test]
fn ctrl_c_ends_a_hand_run_watch_and_gives_the_console_back() {
    let Some(live) = Live::start() else {
        return;
    };
    let pane = live
        .call(&[
            "split-window",
            "-v",
            "-t",
            &live.root,
            "-P",
            "-F",
            "#{pane_id}",
            "cmd.exe",
        ])
        .trim()
        .to_string();
    live.prompt(&pane);
    // A split does not get the session's `-e` variables in rmux 0.10: the state root is set in the pane itself.
    live.line(
        &pane,
        &format!("set MUX_AGENTS_STATE={}", live.dir.join("state").display()),
    );
    live.line(&pane, &format!("\"{MUX_AGENT}\" watch"));
    live.wait("watch to turn mouse reports on", || {
        (live.field(&pane, MOUSE) == "11").then_some(())
    });

    live.call(&["send-keys", "-t", &pane, "C-c"]);
    live.wait("watch to end interrupted", || {
        live.screen(&pane)
            .contains(r#""ended":"interrupted""#)
            .then_some(())
    });
    assert_eq!(live.field(&pane, MOUSE), "00", "mouse reports off again");

    live.line(&pane, "echo typed-after-watch");
    live.wait("the shell to take a typed line", || {
        live.screen(&pane)
            .lines()
            .any(|l| l.trim() == "typed-after-watch")
            .then_some(())
    });
}

#[test]
fn private_core_windows() {
    let Some(live) = Live::start() else {
        return;
    };
    let out = live.dir.join("scope.txt");
    let done = live.dir.join("scope.done");
    live.line(
        &live.root,
        &format!(
            "set > \"{}\" & echo done> \"{}\"",
            out.display(),
            done.display()
        ),
    );
    live.wait("private core env", || done.exists().then_some(()));
    let env = std::fs::read_to_string(out).unwrap();
    for (key, value) in live
        .core
        .env
        .iter()
        .filter(|(k, _)| ["HC_SOCKET", "HC_SESSION", "HOME", "XDG_CONFIG_HOME"].contains(k))
    {
        assert!(
            env.lines()
                .any(|l| l.eq_ignore_ascii_case(&format!("{key}={}", value.to_string_lossy())))
        );
    }
    // The teardown ends the core before it removes the folder: once the fixture is gone, nothing serves its pipe and
    // the folder is gone too. Then the folder is made again for the probe, whose `server stop` (which never starts a
    // core) finds no core.
    let d = live.dir.clone();
    let pipe = live
        .core
        .env
        .iter()
        .find(|(k, _)| *k == "HC_SOCKET")
        .map(|(_, v)| PathBuf::from(v))
        .unwrap();
    let probe = live.core.command(&["server", "stop", "--json"]);
    drop(live);
    assert_eq!(
        private_core::pipe_server(&pipe).unwrap(),
        None,
        "a server still serves the fixture's pipe"
    );
    assert!(
        !d.exists(),
        "the fixture folder is removed once its core is gone"
    );
    // Made again here, new (it was shown gone above): only this folder is removed after.
    std::fs::create_dir(&d).unwrap();
    assert_eq!(private_core::run(probe, &d).unwrap()["stopped"], false);
    std::fs::remove_dir_all(d).unwrap();
}

/// The hostile settings: renumbered windows, kept dead panes, and a default command that leaves a marker.
fn hostile(live: &Live) -> PathBuf {
    let marker = live.dir.join("marker");
    live.call(&["set-option", "-g", "renumber-windows", "on"]);
    live.call(&["set-option", "-g", "remain-on-exit", "on"]);
    live.call(&[
        "set-option",
        "-g",
        "default-command",
        &format!("cmd /c type nul > \"{}\" & claude", marker.display()),
    ]);
    marker
}

/// The first fake client whose argv `matches`: its `client.<pid>.json` record.
fn client_where(live: &Live, what: &str, matches: impl Fn(&[String]) -> bool) -> Value {
    live.wait(what, || {
        std::fs::read_to_string(live.dir.join("clients.log"))
            .ok()?
            .lines()
            .find_map(|p| {
                let path = live.dir.join(format!("client.{}.json", p.trim()));
                let r: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
                let argv: Vec<String> = r["argv"].as_array()?.iter().map(s).collect();
                matches(&argv).then_some(r)
            })
    })
}

// options-6e E1 on rmux for Windows: an unknown flag makes no session; options, the recipe's session, then prompt.
#[test]
fn up_runs_the_leader_with_options_then_session_then_prompt() {
    let Some(live) = Live::start() else {
        return;
    };
    let sessions = || live.call(&["list-sessions", "-F", "#{session_id}"]);
    let before = sessions();
    let refused = live.run_any(&["up", "-Client", "claude", "--", "fix", "--frobnicate"]);
    assert_eq!(refused["check"], "usage", "{refused}");
    assert_eq!(sessions(), before, "a refused up makes no session");
    let up = live.run(&[
        "up",
        "-Client",
        "claude",
        "--",
        "fix",
        "--resume",
        "SEL9",
        "--model",
        "x",
        "--session-id=SEL8",
    ]);
    assert!(up["leader"]["id"].is_string(), "{up}");
    let leader = client_where(&live, "the leader", |a| a.iter().any(|t| t == "fix"));
    let sid = s(&leader["sessionId"]);
    assert_eq!(
        leader["argv"],
        serde_json::json!(["--model", "x", "--session-id", sid, "fix"])
    );
}

// occupy-3 H4.5 live: a claude.exe this user cannot open (an elevated client; here a fake-client copy whose queries
// are denied, the same Toolhelp-only row) blocks `mux-agent resume` of an ended Claude member, naming its pid; once
// it has left the Toolhelp table the resume is admitted. The deny comes before the server starts: `deny_queries`
// drops this process's SeDebugPrivilege, and the rmux server and the pane's mux-agent copy the token as it is then.
#[test]
fn an_unreadable_claude_exe_blocks_resume() {
    // A new folder of a fresh name: never one removed first, whose owner may still use it.
    let elevated = std::env::temp_dir().join(format!(
        "elevated-{}-{}",
        std::process::id(),
        mux_agent::util::hex_id().unwrap()
    ));
    std::fs::create_dir(&elevated).unwrap();
    std::fs::create_dir(elevated.join("it")).unwrap();
    let exe = elevated.join("claude.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_fake-client"), &exe).unwrap();
    let mut copy = std::process::Command::new(&exe);
    copy.env("MUX_IT_DIR", elevated.join("it"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // outcome-2 call 14: bounded; the watchdog kills it at 300 s if the test never does.
    let mut child = bounded::spawn(&mut copy, Duration::from_secs(300)).unwrap();
    let pid = child.id();
    native::deny_queries_on(child.handle());
    assert!(
        mux_agent::proc::host().row(pid).is_none(),
        "precondition, the deny took effect: {}",
        native::deny_report_on(child.handle(), pid)
    );
    let Some(live) = Live::start() else {
        return;
    };
    let w = live.spawn("w1");
    let address = s(&w["hcAddress"]);
    live.run(&["stop", "w1"]);
    live.wait("finished core terminal", || {
        let got = private_core::run(live.core.command(&["get", &address, "--json"]), &live.dir);
        (got.unwrap()["state"] == "finished").then_some(())
    });
    let refused = live.run_any(&["resume", "w1"]);
    assert_eq!(refused["check"], "session", "{refused}");
    // PM call 2: this copy's pid and image, and the unbound rule.
    let message = s(&refused["message"]);
    assert!(
        message.starts_with(&format!("process {pid} (claude.exe)")),
        "{message}"
    );
    assert!(
        message.contains(mux_agent::agents::occupancy::Rule::Unbound.phrase()),
        "{message}"
    );
    let _ = child.kill();
    let _ = child.wait();
    native::within_10_s("the copy leaves Toolhelp", || {
        (!mux_agent::proc::host()
            .table()
            .unwrap()
            .iter()
            .any(|r| r.pid == pid))
        .then_some(())
    });
    live.run(&["resume", "w1"]);
    let _ = std::fs::remove_dir_all(&elevated);
}

// occupy-3 H2 live on Windows: managed w2's newest report naming w1's ended conversation holds it. Copilot is not
// spawned by this harness (`spawn_with` passes `-Client claude`), so the twin of the Unix Copilot move uses a Claude
// member; the rule (the newest report of a managed client decides) is kind-independent. w1's terminal is finished
// first, so w1's own client is not the holder named.
#[test]
fn a_managed_member_resumed_into_a_conversation_holds_it() {
    let Some(live) = Live::start() else {
        return;
    };
    let (w1, w2) = (live.spawn("w1"), live.spawn("w2"));
    let (sid1, sid2) = (s(&w1["sessionId"]), s(&w2["sessionId"]));
    let address = s(&w1["hcAddress"]);
    live.run(&["stop", "w1"]);
    live.wait("finished core terminal", || {
        let got = private_core::run(live.core.command(&["get", &address, "--json"]), &live.dir);
        (got.unwrap()["state"] == "finished").then_some(())
    });
    let pid = native::client_at(&live.dir, &s(&w2["hcAddress"]));
    native::startup_report(&live.dir, pid);
    let line = |sid: &str| format!("report\t-Session\t{sid}\t-Source\tresume");
    let r = native::client_cmd(&live.dir, pid, &line(&sid1));
    assert_eq!(
        r["client"]["pid"], pid,
        "the walk found w2's own client: {r}"
    );
    let refused = live.run_any(&["resume", "w1"]);
    assert_eq!(refused["check"], "session", "{refused}");
    // PM call 2: w2's client, its image, and the managed rule.
    let message = s(&refused["message"]);
    assert!(
        message.starts_with(&format!("process {pid} (claude.exe)")),
        "{message}"
    );
    assert!(
        message.contains(mux_agent::agents::occupancy::Rule::Managed.phrase()),
        "{message}"
    );
    native::client_cmd(&live.dir, pid, &line(&sid2));
    live.run(&["resume", "w1"]);
}

// options-6e live on rmux for Windows: started with `--model x` and a task, stopped, its record seeded as in the
// task text, resumed: argv `--model x --resume <sid>`, no task.
#[test]
fn hc_stopped_member_resumes_with_its_stored_options_only() {
    let Some(live) = Live::start() else {
        return;
    };
    let w = live.spawn_with("w1", "-Model x");
    let (sid, address) = (s(&w["sessionId"]), s(&w["hcAddress"]));
    let first = client_where(&live, "the first client", |a| a.contains(&sid));
    let first: Vec<String> = first["argv"].as_array().unwrap().iter().map(s).collect();
    assert!(
        first.windows(2).any(|p| p[0] == "--model" && p[1] == "x"),
        "started with --model x: {first:?}"
    );
    ready::wait_conversation(&live.dir, &sid); // PM call 12
    let conv = live.dir.join(format!("conversation.{sid}.log"));
    let r = member_file(&live, &s(&w["id"]), "record.json");
    let options: Vec<String> = r["options"].as_array().unwrap().iter().map(s).collect();
    assert_eq!(r["lifecycle"], 1, "written by forward, not seeded");
    assert!(r["prompt"].is_array(), "{r}");
    assert!(
        options.windows(2).any(|p| p[0] == "--model" && p[1] == "x"),
        "--model x stored: {options:?}"
    );
    let get =
        |a: &str| private_core::run(live.core.command(&["get", a, "--json"]), &live.dir).unwrap();
    assert_eq!(live.run(&["stop", "w1"])["life"], "ended");
    live.wait("finished core terminal", || {
        (get(&address)["state"] == "finished").then_some(())
    });
    let resumed = live.run(&["resume", "w1"]);
    let resumed_client = client_where(&live, "the resumed client", |a| {
        a.windows(2).any(|p| p[0] == "--resume" && p[1] == sid)
    });
    let y = member_file(&live, &s(&resumed["agent"]["id"]), "record.json");
    assert_eq!(
        s(&y["sessionId"]),
        sid,
        "the successor keeps the conversation"
    );
    let mut want = options.clone();
    // notebook-7b: a resumed client's first text is the notebook news block.
    want.extend([
        "--resume".to_string(),
        sid.clone(),
        mux_agent::agents::notebook::news::HEAD.to_string(),
    ]);
    assert_eq!(
        resumed_client["argv"],
        serde_json::json!(want),
        "the stored options only"
    );
    let lines: Vec<String> = std::fs::read_to_string(&conv)
        .unwrap()
        .lines()
        .map(|l| l.split(' ').nth(1).unwrap_or("").to_string())
        .collect();
    assert_eq!(
        lines,
        ["start", "resume"],
        "reloaded, not refused: an unknown resume publishes no client"
    );
    assert_ne!(y["hcName"], r["hcName"], "a fresh hc name");
}

/// The member folders under every server key of the state root.
fn agents_of(live: &Live) -> Vec<PathBuf> {
    let state = live.dir.join("state");
    let keys = std::fs::read_dir(&state).into_iter().flatten().flatten();
    keys.flat_map(|k| {
        std::fs::read_dir(k.path().join("agents"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
    })
    .collect()
}

// launch-1 live on rmux for Windows (ambiguity 14): a dropped `hc run` reply. One child cmd sets MUX_AGENTS_CRASH=run
// and runs spawn, which dies after `hc run` returns. Nothing runs; the launcher gives up; a retry in the same console
// (no variable: it never leaked) runs exactly one client.
#[test]
fn a_dropped_run_reply_runs_nothing_then_a_retry_runs_once() {
    let Some(live) = Live::start() else {
        return;
    };
    std::fs::write(live.dir.join("task.txt"), "say hi").unwrap();
    let log = live.dir.join("clients.log");
    let clients = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .count()
    };
    let before = clients();
    let (script, out, done) = (
        live.dir.join("crash.cmd"),
        live.dir.join("crash.out"),
        live.dir.join("crash.done"),
    );
    let body = format!(
        "@set MUX_AGENTS_CRASH=run\r\n@\"{MUX_AGENT}\" spawn -Client claude -TaskFile \"{}\" -Name w1 > \"{}\" 2>&1\r\n",
        live.dir.join("task.txt").display(),
        out.display()
    );
    std::fs::write(&script, body).unwrap();
    live.line(
        &live.root,
        &format!(
            "cmd /c \"{}\" & echo done> \"{}\"",
            script.display(),
            done.display()
        ),
    );
    live.wait("the crashed spawn", || done.exists().then_some(()));
    let text = std::fs::read_to_string(&out).unwrap_or_default();
    assert!(
        serde_json::from_str::<Value>(&text).is_err(),
        "no reply: the spawn died after hc run: {text:?}"
    );
    let ids = agents_of(&live);
    assert_eq!(ids.len(), 1, "one member folder: {ids:?}");
    let commit = ids[0].join("gens").join("0").join("commit.json");
    live.wait("the launcher's give-up", || {
        let c: Value = serde_json::from_str(&std::fs::read_to_string(&commit).ok()?).ok()?;
        (c["aborted"] == true).then_some(())
    });
    assert_eq!(clients(), before, "nothing ran");
    live.spawn("w1");
    live.wait("the retry's client", || {
        (clients() == before + 1).then_some(())
    });
    assert_eq!(clients(), before + 1, "the retry ran exactly one client");
}

// proof-0b K2 on rmux for Windows (4to6 items 1, 3, 4, 19): a team, its leader spawns w2 with a brief; proof waited
// (PM call 26); with the server killed (RMUX unset in hc clients, only rmux on PATH) the leader sends a file, w2 reads
// and reports, focus is refused `views`; list and stop run with views down.
#[test]
fn members_mail_without_the_multiplexer() {
    let Some(live) = Live::start() else {
        return;
    };
    let file = |name: &str, text: &str| {
        let p = live.dir.join(name);
        std::fs::write(&p, text).unwrap();
        p.display().to_string()
    };
    let (task, brief, note) = (
        file("task.txt", "say hi"),
        file("brief.md", "brief"),
        file("note.md", "without the views"),
    );
    let lead = s(&live.run(&["up", "-Client", "claude"])["leader"]["id"]);
    let mut sent = HashMap::new();
    let args = [
        "spawn",
        "-Client",
        "claude",
        "-TaskFile",
        &task,
        "-BriefFile",
        &brief,
        "-Context",
        "brief",
        "-Name",
        "w2",
    ];
    let w2 = by(&live, &mut sent, &lead, &args);
    assert_eq!(w2["ok"], true, "{w2}");
    let w2 = s(&w2["id"]);
    for id in [&lead, &w2] {
        let dir = member_dir(&live, id);
        let client = ready::wait_proof(&dir, 0);
        assert!(client["pid"].is_u64(), "{id}: {client}");
        let launcher: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("gens").join("0").join("launcher.json")).unwrap(),
        )
        .unwrap();
        assert!(launcher.get("client").is_none(), "{id}: no client field");
    }
    let sid = |id: &str| s(&member_file(&live, id, "record.json")["sessionId"]);
    let (p1, p2) = (
        client_pid(&live, &sid(&lead), 0),
        client_pid(&live, &sid(&w2), 0),
    );
    // Checklist 12: every child here is bounded (o2 call 14's runner).
    let _ = bounded::output(live.rmux().arg("kill-server"), bounded::LIMIT);
    live.wait("the server gone", || {
        let out = bounded::output(live.rmux().arg("list-sessions"), bounded::LIMIT).ok()?;
        (!out.status.success()).then_some(())
    });
    let reply = by_pid(&live, &mut sent, p1, &["send", "w2", "-BodyFile", &note]);
    assert_eq!(reply["ok"], true, "{reply}");
    let read = by_pid(&live, &mut sent, p2, &["read"]);
    assert!(read.to_string().contains("without the views"), "{read}");
    assert_eq!(
        by_pid(
            &live,
            &mut sent,
            p2,
            &["report", "blocked", "-Kind", "question"]
        )["state"],
        "blocked"
    );
    assert_eq!(
        by_pid(&live, &mut sent, p1, &["focus", "w2"])["check"],
        "views"
    );
    let list = by_pid(&live, &mut sent, p1, &["list"]);
    let row = list["agents"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"] == "w2"))
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        list["ok"], true,
        "list runs with views down (PM call 18): {list}"
    );
    assert!(
        !row.is_null() && row["pane"].is_null() && row["window"].is_null(),
        "w2 listed without pane fields: {list}"
    );
    assert_eq!(
        by_pid(&live, &mut sent, p1, &["stop", "w2"])["life"],
        "ended",
        "stop needs no view (4to7re item 15)"
    );
}

#[test]
fn up_creates_a_team_in_a_new_session() {
    let Some(live) = Live::start() else {
        return;
    };
    let marker = hostile(&live);
    let up = live.run(&["up", "-Client", "claude"]);
    let get = private_core::run(
        live.core
            .command(&["get", &s(&up["leader"]["hcAddress"]), "--json"]),
        &live.dir,
    )
    .unwrap();
    assert!(get["state"] == "live" && up["sidebar"].is_string(), "{up}");
    // No client is attached here (the Windows harness has none), so only switch-client may warn: the bar and the
    // team record must not. The switch itself is covered by the unit tests and the Unix live test on tmux.
    assert!(
        up.get("sidebarError").is_none() && up.get("teamRecordError").is_none(),
        "{up}"
    );
    assert!(eventually(Duration::from_secs(10), || live
        .call(&[
            "list-windows",
            "-t",
            &s(&up["session"]),
            "-F",
            "#{window_name}|#{window_active}"
        ])
        .trim()
        == "leader|1"));
    assert!(!marker.exists());
    // 6b ambiguity 8 (r6b call 7): a second `up` reconciles the team; nothing is lost, nothing restored.
    let again = live.run_any(&["up", "-Client", "claude"]);
    // reentry-6a Task 9: it re-enters the team the index records.
    assert_eq!(
        (&again["created"], &again["reentered"], &again["restored"]),
        (
            &serde_json::json!(false),
            &serde_json::json!(true),
            &serde_json::json!([])
        ),
        "{again}"
    );
}

#[cfg(feature = "test-panic")]
#[test]
fn up_whose_view_panics_keeps_the_leader_under_hostile_settings() {
    let Some(live) = Live::start() else {
        return;
    };
    let marker = hostile(&live);
    live.line(&live.root, "set MUX_AGENTS_TEST_PANIC=launch");
    live.prompt(&live.root);
    let reply = live.run_any(&["up", "-Client", "claude"]);
    // The panic fires inside the view step, after the commit: up succeeds with viewError (PM calls 1, 10).
    assert_eq!(reply["ok"], serde_json::json!(true), "{reply}");
    assert!(
        reply["viewError"]
            .as_str()
            .is_some_and(|e| e.contains("panicked")),
        "{reply}"
    );
    assert!(!marker.exists());
    let leader = s(&reply["leader"]["id"]);
    assert!(
        member_dir(&live, &leader)
            .join("gens")
            .join("0")
            .join("commit.json")
            .is_file(),
        "the leader is committed: {reply}"
    );
    proof_of(&live, &leader);
    // PM call 16 (call 10: views need not survive; up restores them): on rmux the empty team session ends once up's
    // hold window closes. A second `up` without the panic finds the leader Running and shows its view; the hostile
    // default-command never runs.
    live.line(&live.root, "set MUX_AGENTS_TEST_PANIC=");
    live.prompt(&live.root);
    let again = live.run_any(&["up", "-Client", "claude"]);
    assert_eq!(again["ok"], serde_json::json!(true), "{again}");
    let life = again["members"]
        .as_array()
        .and_then(|m| m.iter().find(|m| s(&m["id"]) == leader))
        .map(|m| m["life"].clone());
    assert_eq!(
        life,
        Some(serde_json::json!("running")),
        "the leader is still Running: {again}"
    );
    let view = again["views"]
        .as_array()
        .and_then(|v| v.iter().find(|v| s(&v["id"]) == leader))
        .unwrap_or_else(|| panic!("the leader's view is shown: {again}"));
    let pane = s(&view["pane"]);
    assert!(
        eventually(Duration::from_secs(10), || live
            .call(&[
                "list-panes",
                "-s",
                "-t",
                &s(&again["session"]),
                "-F",
                "#{pane_id}"
            ])
            .lines()
            .any(|p| p.trim() == pane)),
        "the leader's view pane {pane} is in the team session: {again}"
    );
    assert!(!marker.exists(), "after the second up");
}

/// `file` of member `id`, under whichever server folder of the state root holds it.
fn member_file(live: &Live, id: &str, file: &str) -> Value {
    let state = live.dir.join("state");
    let path = std::fs::read_dir(&state)
        .unwrap()
        .map(|e| e.unwrap().path().join("agents").join(id).join(file))
        .find(|p| p.is_file())
        .unwrap();
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The folder of member `id`, under whichever server key of the state root holds it.
fn member_dir(live: &Live, id: &str) -> PathBuf {
    let state = live.dir.join("state");
    live.wait("member folder", || {
        let mut keys = std::fs::read_dir(&state).ok()?.flatten();
        keys.find_map(|k| {
            Some(k.path().join("agents").join(id)).filter(|p| p.join("record.json").is_file())
        })
    })
}

/// PM call 26: waits for member `id`'s proof evidence before it is commanded.
fn proof_of(live: &Live, id: &str) {
    ready::wait_member(&member_dir(live, id));
}

/// mux-agent run by member `id`'s fake client (found by its record's session); its reply.
fn by(live: &Live, sent: &mut HashMap<u32, usize>, id: &str, args: &[&str]) -> Value {
    proof_of(live, id);
    let session = s(&member_file(live, id, "record.json")["sessionId"]);
    by_pid(live, sent, client_pid(live, &session, 0), args)
}

/// The pid of the newest fake client of `session` (by `sessionId` or argv) other than `skip` (`msg-plan-4b-i-3.md`
/// F20): a resumed member's client answers, never its dead predecessor.
fn client_pid(live: &Live, session: &str, skip: u32) -> u32 {
    live.wait("member client", || {
        let log = std::fs::read_to_string(live.dir.join("clients.log")).ok()?;
        log.lines().rev().find_map(|p| {
            let text = std::fs::read_to_string(live.dir.join(format!("client.{p}.json"))).ok()?;
            let r: Value = serde_json::from_str(&text).ok()?;
            let mine = r["sessionId"] == session
                || r["argv"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|x| x == session));
            let pid: u32 = p.parse().ok()?;
            (mine && pid != skip).then_some(pid)
        })
    })
}

/// An open handle to process `pid`, so Windows cannot give its pid to another process until this is dropped: a
/// resumed or restored member's new client is told from its stopped or killed predecessor by pid alone
/// (`client_pid`'s `skip`), and a predecessor whose pid were reused by its successor would hide the successor until
/// the wait ran out. Open it while the predecessor still runs and keep it until every successor is found.
struct Pinned(windows_sys::Win32::Foundation::HANDLE);

impl Pinned {
    fn pid(pid: u32) -> Pinned {
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        // SAFETY: OpenProcess only reads its arguments; a null handle is checked below.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!handle.is_null(), "open process {pid}");
        Pinned(handle)
    }
}

impl Drop for Pinned {
    fn drop(&mut self) {
        // SAFETY: a handle this value opened and owns.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// `by` for a known client pid.
fn by_pid(live: &Live, sent: &mut HashMap<u32, usize>, pid: u32, args: &[&str]) -> Value {
    let n = sent.entry(pid).or_default();
    *n += 1;
    let held = live.dir.join(format!("cmd.{pid}.part"));
    std::fs::write(&held, format!("{}\n", args.join("\t"))).unwrap();
    std::fs::rename(held, live.dir.join(format!("cmd.{pid}"))).unwrap();
    let reply = live.dir.join(format!("reply.{pid}.{n}.json"));
    serde_json::from_str(&live.wait("member reply", || std::fs::read_to_string(&reply).ok()))
        .unwrap()
}
#[test]
fn members_spawn_and_act_only_down_the_tree() {
    let Some(live) = Live::start() else { return };
    let (task, brief) = (live.dir.join("task.txt"), live.dir.join("brief.md"));
    std::fs::write(&task, "say hi").unwrap();
    std::fs::write(&brief, "brief").unwrap();
    let (task, brief) = (task.display().to_string(), brief.display().to_string());
    let leader = s(&live.run(&["up", "-Client", "claude"])["leader"]["id"]);
    let mut sent = HashMap::new();
    let spawn = |sent: &mut HashMap<u32, usize>, who: &str, name: &str| {
        by(
            &live,
            sent,
            who,
            &[
                "spawn",
                "-Client",
                "claude",
                "-TaskFile",
                &task,
                "-BriefFile",
                &brief,
                "-Context",
                "brief",
                "-Name",
                name,
            ],
        )
    };
    let ok = |sent: &mut HashMap<u32, usize>, who: &str, name: &str| {
        let r = spawn(sent, who, name);
        assert_eq!(r["ok"], true, "{name}: {r}");
        s(&r["id"])
    };
    let c1 = ok(&mut sent, &leader, "c1");
    let flags = member_file(&live, &c1, "gens/0/spec.json")["flags"].clone();
    assert!(
        !flags
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "--dangerously-skip-permissions"),
        "no bypass: {flags}"
    );
    let c2 = ok(&mut sent, &leader, "c2");
    let g1 = ok(&mut sent, &c1, "g1");
    let h1 = ok(&mut sent, &g1, "h1");
    assert_eq!(member_file(&live, &h1, "record.json")["depth"], 3);
    assert_eq!(spawn(&mut sent, &h1, "x")["check"], "depth");
    for verb in ["stop", "read"] {
        assert_eq!(
            by(&live, &mut sent, &c2, &[verb, "c1"])["check"],
            "authority",
            "a sibling's {verb}"
        );
    }
    assert_eq!(
        by(&live, &mut sent, &leader, &["stop", "g1"])["ok"],
        true,
        "the leader stops a grandchild"
    );
    // cascade-3d: stopping g1 stops its sub-tree; h1 is ended and noticed too.
    let notice = member_file(&live, &h1, "gens/0/notice.json");
    assert_eq!(notice["kind"], "stopped", "h1 stopped with g1");
    // Live besides the leader: c1, c2; eight more make ten (`MAX_MEMBERS`), an 11th refuses.
    for name in ["c3", "c4", "c5", "c6", "c7", "c8", "c9", "c10"] {
        ok(&mut sent, &leader, name);
    }
    assert_eq!(spawn(&mut sent, &leader, "c11")["check"], "limit");
}

/// Each named row on a bar screen: (line, column-0 mark, glyph column).
fn tree_rows(screen: &str, names: &[&str]) -> Option<Vec<(usize, char, usize)>> {
    names
        .iter()
        .map(|name| {
            screen.lines().enumerate().find_map(|(at, l)| {
                let c: Vec<char> = l.chars().collect();
                let glyph = (1..c.len()).find(|&i| c[i] != ' ' && c[i] != '^')?;
                let word: String = c
                    .get(glyph + 2..)?
                    .iter()
                    .take_while(|x| **x != ' ')
                    .collect();
                (word == *name).then_some((at, c[0], glyph))
            })
        })
        .collect()
}

#[test]
fn team_bar_draws_the_tree_and_opens_any_row() {
    let Some(live) = Live::start() else { return };
    let up = live.run(&["up", "-Client", "claude"]);
    std::fs::write(live.dir.join("brief.md"), "brief").unwrap();
    // Harness prerequisite (rmux 0.10.0): the bar's own popup command, run as the bar runs it (`run-shell -b -C`) with no client,
    // answers 0 and leaves its peek file; else the bar deletes the file unseen and the output check below fails for another reason.
    let file = live.dir.join("peek-probe.txt");
    std::fs::write(&file, "probe").unwrap();
    let command = mux_agent::sidebar::popup_command(&s(&up["sidebar"]), file.to_str().unwrap());
    let probe = crate::bounded::output(
        live.rmux().args(["run-shell", "-b", "-C", &command]),
        crate::bounded::LIMIT,
    )
    .unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        probe.status.success() && file.exists(),
        "the popup command without a client: {probe:?}"
    );
    std::fs::remove_file(&file).unwrap();
    let record = |id: &str| -> Value {
        let f = std::fs::read_dir(live.dir.join("state"))
            .unwrap()
            .flatten()
            .map(|d| d.path().join("agents").join(id).join("record.json"))
            .find(|p| p.exists())
            .unwrap();
        serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap()
    };
    let pid_of = |sid: &Value| -> u64 {
        live.wait("the client", || {
            std::fs::read_to_string(live.dir.join("clients.log"))
                .ok()?
                .lines()
                .find_map(|p| {
                    let r: Value = serde_json::from_str(
                        &std::fs::read_to_string(
                            live.dir.join(format!("client.{}.json", p.trim())),
                        )
                        .ok()?,
                    )
                    .ok()?;
                    (&r["sessionId"] == sid)
                        .then(|| p.trim().parse().ok())
                        .flatten()
                })
        })
    };
    let mut replies = std::collections::HashMap::new();
    let mut agent = |pid: u64, args: &[&str]| -> Value {
        let n = {
            let n = replies.entry(pid).or_insert(0);
            *n += 1;
            *n
        };
        let held = live.dir.join(format!("cmd.{pid}.part"));
        std::fs::write(&held, format!("{}\n", args.join("\t"))).unwrap();
        std::fs::rename(&held, live.dir.join(format!("cmd.{pid}"))).unwrap();
        let v: Value = serde_json::from_str(&live.wait("the reply", || {
            std::fs::read_to_string(live.dir.join(format!("reply.{pid}.{n}.json"))).ok()
        }))
        .unwrap();
        assert_eq!(v["ok"], true, "{args:?}: {v}");
        v
    };
    let (task, brief, session) = (
        live.dir.join("task.txt").display().to_string(),
        live.dir.join("brief.md").display().to_string(),
        s(&up["session"]),
    );
    let child = agent(
        pid_of(&record(&s(&up["leader"]["id"]))["sessionId"]),
        &[
            "spawn",
            "-Client",
            "claude",
            "-TaskFile",
            &task,
            "-BriefFile",
            &brief,
            "-Context",
            "brief",
            "-Name",
            "child",
        ],
    );
    let child_pid = pid_of(&child["sessionId"]);
    let grand = agent(
        child_pid,
        &[
            "spawn",
            "-Client",
            "claude",
            "-TaskFile",
            &task,
            "-BriefFile",
            &brief,
            "-Context",
            "brief",
            "-Name",
            "grand",
        ],
    );
    assert_eq!(record(&s(&grand["id"]))["depth"], 2);
    let bars = [
        s(&up["sidebar"]),
        s(&child["sidebar"]),
        s(&grand["sidebar"]),
    ];
    for bar in &bars {
        live.wait("the tree indented, no mark", || {
            let r = tree_rows(&live.screen(bar), &["leader", "child", "grand"])?;
            (r[0].0 < r[1].0
                && r[1].0 < r[2].0
                && r.iter().map(|x| x.2).eq([1, 3, 5])
                && r.iter().all(|x| x.1 != '\u{25cf}'))
            .then_some(())
        });
    }
    live.keys(&bars[0], "jjj");
    live.call(&["send-keys", "-t", &bars[0], "Enter"]);
    live.wait("j to grand, Enter", || {
        (live.field(&session, "#{pane_id}") == s(&grand["pane"])).then_some(())
    });
    // Grand prints a marker on its own terminal (the fake client prints nothing else), and hc keeps it before grand
    // stops: the output the peek file must hold.
    let marker = format!("grand-said-{}", std::process::id());
    let grand_pid = pid_of(&grand["sessionId"]);
    agent(grand_pid, &["@say", &marker]);
    let read = || {
        String::from_utf8(
            crate::bounded::output(
                &mut live
                    .core
                    .command(&["read", &s(&grand["hcAddress"]), "--lines", "200"]),
                crate::bounded::LIMIT,
            )
            .unwrap()
            .stdout,
        )
        .unwrap()
    };
    live.wait("hc keeps grand's marker", || {
        read().contains(&marker).then_some(())
    });
    // o2 call 35: grand is ready before its stop, so the bar shows `stopped`, not `recover`.
    wait_ready(&live, &s(&grand["id"]));
    agent(child_pid, &["stop", "grand"]);
    let line = live.wait("grand stays, stopped", || {
        live.call(&["capture-pane", "-e", "-p", "-t", &bars[0]])
            .lines()
            .find(|l| l.contains("grand") && l.contains("stopped"))
            .map(str::to_string)
    });
    let dim = line.split("\u{1b}[").skip(1).any(|p| {
        p.split("m")
            .next()
            .unwrap_or("")
            .split(";")
            .any(|n| n == "2")
    });
    assert!(
        dim || !line.contains("\u{1b}"),
        "the ended row is dimmed where SGR is drawn: {line:?}"
    );
    let kept = read();
    assert!(
        kept.contains(&marker),
        "the stopped grand keeps its marker: {kept:?}"
    );
    // `p` on the ended grand shows its retained output; Enter would resume it as a tab.
    live.keys(&bars[0], "jjjp");
    let text = live.wait("the peek file", || {
        std::fs::read_dir(live.dir.join("state"))
            .ok()?
            .flatten()
            .flat_map(|d| std::fs::read_dir(d.path()).into_iter().flatten().flatten())
            .find(|f| f.file_name().to_string_lossy().starts_with("peek-"))
            .and_then(|f| std::fs::read_to_string(f.path()).ok())
    });
    assert!(
        text.contains(&marker),
        "the peek file holds grand's marker: {text:?}"
    );
    assert_eq!(text, format!("{kept}\n-- peek: grand (q closes) --\n"));
    assert!(
        !live.screen(&bars[0]).contains("focus failed"),
        "no popup error"
    );
    assert_eq!(
        private_core::run(
            live.core
                .command(&["get", &s(&grand["hcAddress"]), "--json"]),
            &live.dir
        )
        .unwrap()["state"],
        "finished"
    );
}

impl Live {
    /// mux-agent typed into `pane` after `cd /d <dir>`; its JSON reply.
    fn run_at(&self, pane: &str, dir: &Path, args: &[&str]) -> Value {
        std::fs::create_dir_all(dir).unwrap();
        let (done, out) = (self.dir.join("at.done"), self.dir.join("at.json"));
        let _ = std::fs::remove_file(&done);
        self.line(pane, &self.at_line(dir, args));
        self.wait("reply in pane", || done.exists().then_some(()));
        let text = std::fs::read_to_string(out).unwrap();
        serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{e}: {text:?}\n{}", self.no_reply(pane)))
    }

    /// why `run_at` read no reply. The exit code and MUX_AGENTS_CRASH of the pane's shell (`echo` keeps
    /// ERRORLEVEL), its screen, and every pane; each read answers its own failure rather than panicking.
    fn no_reply(&self, pane: &str) -> String {
        let probe = self.dir.join("at.why");
        let _ = std::fs::remove_file(&probe);
        let typed = format!(
            ">\"{}\" echo code=%errorlevel% crash=[%MUX_AGENTS_CRASH%]",
            probe.display()
        );
        let tried = |args: &[&str]| match crate::bounded::output(
            self.rmux().args(args),
            crate::bounded::LIMIT,
        ) {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
            other => format!("rmux {args:?}: {other:?}"),
        };
        let sent = tried(&["send-keys", "-t", pane, "-l", &typed])
            + &tried(&["send-keys", "-t", pane, "Enter"]);
        let end = Instant::now() + Duration::from_secs(10);
        while !probe.exists() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(200));
        format!(
            "shell: {:?} {sent}\nscreen of {pane}:\n{}\npanes:\n{}",
            std::fs::read_to_string(&probe),
            tried(&["capture-pane", "-p", "-J", "-t", pane]),
            tried(&[
                "list-panes",
                "-a",
                "-F",
                "#{pane_id} #{pane_dead} #{pane_start_command}"
            ])
        )
    }

    /// The line `run_at` types: a test comparing a pane's screen expects exactly it.
    fn at_line(&self, dir: &Path, args: &[&str]) -> String {
        let (done, out) = (self.dir.join("at.done"), self.dir.join("at.json"));
        let args = args
            .iter()
            .map(|a| format!("\"{a}\""))
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "cd /d \"{}\" & \"{MUX_AGENT}\" {args} > \"{}\" & echo done> \"{}\"",
            dir.display(),
            out.display(),
            done.display()
        )
    }

    /// A `cmd.exe` pane split into `target` (focus kept) with the core's environment and this test's state root, as
    /// `new_session` gives a session; its id, once the prompt shows.
    fn pane_in(&self, target: &str) -> String {
        let mut split = self.rmux();
        split.args([
            "split-window",
            "-d",
            "-v",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            target,
        ]);
        for (key, value) in &self.core.env {
            split.arg("-e").arg(assign(key, value));
        }
        split.arg("-e").arg(assign(
            "MUX_AGENTS_STATE",
            self.dir.join("state").as_os_str(),
        ));
        let out = crate::bounded::output(split.arg("cmd.exe"), crate::bounded::LIMIT).unwrap();
        assert!(out.status.success(), "split-window in {target}: {out:?}");
        let pane = String::from_utf8_lossy(&out.stdout).trim().to_string();
        self.prompt(&pane);
        pane
    }
}

/// Phase 7a on rmux for Windows: as `live.rs`'s scenario of the same name. No client attaches here, so client
/// selection is observed as `list-clients` answers it (checklist 14); every pane is inventoried after the bars
/// close (9), each member's client is proven raw by a canary byte (10) and then receives no byte (8).
#[test]
fn notebook_and_peek_stay_in_the_team() {
    let Some(live) = Live::start() else { return };
    let (task, brief, body) = (
        live.dir.join("task.txt"),
        live.dir.join("brief.md"),
        live.dir.join("note.md"),
    );
    for (p, t) in [(&task, "say hi"), (&brief, "brief"), (&body, "the plan")] {
        std::fs::write(p, t).unwrap();
    }
    let (task, brief, body) = (
        task.display().to_string(),
        brief.display().to_string(),
        body.display().to_string(),
    );
    // PM call 10: every fake client of this scenario keeps the bytes it receives in `input.<pid>.raw`.
    std::fs::write(live.dir.join("raw-input"), "").unwrap();
    let up = live.run(&["up", "-Client", "claude"]);
    let (leader, session) = (s(&up["leader"]["id"]), s(&up["session"]));
    let mut sent = HashMap::new();
    let spawn = |sent: &mut HashMap<u32, usize>, who: &str, name: &str| {
        let r = by(
            &live,
            sent,
            who,
            &[
                "spawn",
                "-Client",
                "claude",
                "-TaskFile",
                &task,
                "-BriefFile",
                &brief,
                "-Context",
                "brief",
                "-Name",
                name,
            ],
        );
        assert_eq!(r["ok"], json!(true), "{name}: {r}");
        s(&r["id"])
    };
    let a = spawn(&mut sent, &leader, "a");
    let b = spawn(&mut sent, &a, "b");
    let c = spawn(&mut sent, &leader, "c");
    let mut notices = Vec::new();
    for title in ["first", "second"] {
        let r = by(
            &live,
            &mut sent,
            &a,
            &["note", "-Title", title, "-BodyFile", &body],
        );
        assert_eq!(r["ok"], json!(true), "{r}");
        notices.push(format!("note-{}", s(&r["id"])));
    }
    // 7b V2: b's next read serves each note's notice once.
    let got = by(&live, &mut sent, &b, &["read"]);
    let ids: Vec<String> = got["ids"].as_array().unwrap().iter().map(s).collect();
    assert_eq!(ids, notices, "the notices: {got}");
    let r = by(&live, &mut sent, &b, &["notes"]);
    let titles: Vec<String> = r["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| s(&n["title"]))
        .collect();
    assert_eq!(titles, ["second", "first"], "newest first: {r}");
    let person = live.pane_in(&session);
    let t2 = live.new_session("t2");
    let up2 = live.run_at(&t2, &live.dir.join("t2"), &["up", "-Client", "claude"]);
    assert_eq!(up2["ok"], json!(true), "{up2}");
    let t2_leader = s(&up2["leader"]["id"]);
    let t2_person = live.pane_in(&s(&up2["session"]));
    // o2 call 35: the spawned members are ready before anything is sent to them (the canary proves each client).
    for id in [&a, &b, &c] {
        wait_ready(&live, id);
    }
    let panes = |format: &str| -> Vec<String> {
        live.call(&["list-panes", "-a", "-F", format])
            .lines()
            .map(str::to_string)
            .collect()
    };
    // Checklist 9: every bar closes through the public command, from a shell pane of its own session.
    let shells = [
        live.root.clone(),
        t2.clone(),
        person.clone(),
        t2_person.clone(),
    ];
    let bar_sessions: std::collections::BTreeSet<String> = panes("#{session_id}|#{@agent-role}")
        .into_iter()
        .filter_map(|r| r.strip_suffix("|sidebar").map(str::to_string))
        .collect();
    for bar_session in bar_sessions {
        let from = shells
            .iter()
            .find(|p| live.field(p, "#{session_id}") == bar_session)
            .unwrap_or_else(|| panic!("no shell pane in {bar_session}"));
        let close = live.run_at(from, &live.dir, &["sidebar", "-Close"]);
        assert_eq!(close["ok"], json!(true), "{close}");
        for bar in close["panes"].as_array().into_iter().flatten() {
            let bar = s(bar);
            live.wait(&format!("bar {bar} to close"), || {
                (!panes("#{pane_id}").contains(&bar)).then_some(())
            });
        }
    }
    // b's pane, then another pane of b's window made active: a peek that selects b would show.
    let seen = by(&live, &mut sent, &leader, &["peek", "b"]);
    assert_eq!(
        seen["ok"],
        json!(true),
        "the leader peeks its grandchild: {seen}"
    );
    let pane = s(&seen["pane"]);
    let other = live
        .call(&[
            "split-window",
            "-d",
            "-h",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            &pane,
            "cmd.exe",
        ])
        .trim()
        .to_string();
    live.call(&["select-pane", "-t", &other]);
    live.prompt(&other);
    // Checklist 9: every pane is a member of either team or one of the five known shells.
    let (quiet, commands) = (
        [live.root.clone(), other, t2],
        [person.clone(), t2_person.clone()],
    );
    let mut tagged: Vec<(String, String)> = Vec::new();
    for row in panes("#{pane_id}|#{@agent-id}") {
        let (p, agent) = row.split_once('|').unwrap();
        if agent.is_empty() {
            assert!(
                quiet.iter().chain(&commands).any(|q| q == p),
                "pane {p} is neither a member nor a known shell"
            );
        } else {
            tagged.push((agent.to_string(), p.to_string()));
        }
    }
    let mut got: Vec<String> = tagged.iter().map(|(i, _)| i.clone()).collect();
    let mut want: Vec<String> = [&leader, &a, &b, &c, &t2_leader]
        .iter()
        .map(|i| i.to_string())
        .collect();
    got.sort();
    want.sort();
    assert_eq!(got, want, "the tagged panes are the members of both teams");
    let raw = |id: &str| {
        let pid = client_pid(
            &live,
            &s(&member_file(&live, id, "record.json")["sessionId"]),
            0,
        );
        live.dir.join(format!("input.{pid}.raw"))
    };
    // Checklist 10: raw mode on each member's console: one byte without Enter is logged before the baseline (a
    // cooked fallback never delivers it, and the wait fails). Only an absent first log is empty.
    for (agent, p) in &tagged {
        let path = raw(agent);
        let mut want = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => panic!("{}: {e}", path.display()),
        };
        want.push(b'x');
        live.call(&["send-keys", "-t", p, "-l", "x"]);
        live.wait(&format!("the canary byte in {}", path.display()), || {
            (std::fs::read(&path).ok()? == want).then_some(())
        });
    }
    // Checklist 8: bytes, read strictly (every log exists now).
    let typed = || -> Vec<Vec<u8>> {
        let read = |path: PathBuf| {
            std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        };
        tagged.iter().map(|(agent, _)| read(raw(agent))).collect()
    };
    let screen = |p: &str| -> Vec<String> {
        let mut lines: Vec<String> = live
            .screen(p)
            .lines()
            .map(|l| l.trim_end().to_string())
            .collect();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines
    };
    for p in quiet.iter().chain(&commands) {
        live.wait(&format!("a prompt in {p}"), || {
            screen(p)
                .last()
                .is_some_and(|l| l.ends_with('>'))
                .then_some(())
        });
    }
    let focus = || {
        let format = "#{session_id}|#{window_id}|#{pane_id}|#{pane_active}|#{window_active}";
        (
            live.call(&["list-panes", "-a", "-F", format]),
            live.call(&["list-clients"]),
        )
    };
    let input = typed();
    let screens: Vec<Vec<String>> = quiet.iter().chain(&commands).map(|p| screen(p)).collect();
    let before = focus();
    assert!(
        before.0.contains(&format!("|{pane}|0|")),
        "b's pane is not active: {}",
        before.0
    );
    let r = by(&live, &mut sent, &leader, &["peek", "b"]);
    assert_eq!(
        (&r["ok"], r["pane"].as_str()),
        (&json!(true), Some(pane.as_str())),
        "the leader again: {r}"
    );
    let asked: [&[&str]; 2] = [&["peek", "b", "-Lines", "5"], &["peek", "b"]];
    let r = live.run_at(&person, &live.dir, asked[0]);
    assert_eq!(
        (&r["ok"], r["pane"].as_str()),
        (&json!(true), Some(pane.as_str())),
        "a person: {r}"
    );
    let r = by(&live, &mut sent, &c, &["peek", "b"]);
    assert_eq!(
        r["check"].as_str(),
        Some("authority"),
        "a sibling of b's parent: {r}"
    );
    let r = live.run_at(&t2_person, &live.dir, asked[1]);
    assert_eq!(
        r["check"].as_str(),
        Some("target"),
        "another team's person: {r}"
    );
    assert_eq!(focus(), before, "panes, windows and clients stay put");
    assert_eq!(typed(), input, "no member's client received a byte");
    // A command pane gains exactly `run_at`'s line after the prompt it showed, then one prompt (blank lines aside);
    // a quiet shell gains nothing.
    for (n, p) in quiet.iter().chain(&commands).enumerate() {
        let (was, now) = (&screens[n], screen(p));
        if n < quiet.len() {
            assert_eq!(&now, was, "shell pane {p} changed");
            continue;
        }
        let line = live.at_line(&live.dir, asked[n - quiet.len()]);
        assert!(
            harness_only(was, &now, &line),
            "command pane {p} gained more than the harness's line:\n{was:#?}\n{now:#?}"
        );
    }
}

/// Team messaging end to end on Windows (4a): leader > a > b, and team T2 in another session. A broadcast is
/// one id each; a reply is hop 1; another team is refused; `children` is only the leader's own; the 121st send of
/// the hour refuses with `retryAt`.
#[test]
fn team_messaging_stays_in_the_team() {
    let Some(live) = Live::start() else { return };
    let (task, brief, body) = (
        live.dir.join("task.txt"),
        live.dir.join("brief.md"),
        live.dir.join("body.md"),
    );
    for (p, t) in [(&task, "say hi"), (&brief, "brief"), (&body, "hello")] {
        std::fs::write(p, t).unwrap();
    }
    let (task, brief, body) = (
        task.display().to_string(),
        brief.display().to_string(),
        body.display().to_string(),
    );
    let leader = s(&live.run(&["up", "-Client", "claude"])["leader"]["id"]);
    let mut sent = HashMap::new();
    let spawn = |sent: &mut HashMap<u32, usize>, who: &str, name: &str| {
        let r = by(
            &live,
            sent,
            who,
            &[
                "spawn",
                "-Client",
                "claude",
                "-TaskFile",
                &task,
                "-BriefFile",
                &brief,
                "-Context",
                "brief",
                "-Name",
                name,
            ],
        );
        assert_eq!(r["ok"], true, "{name}: {r}");
        s(&r["id"])
    };
    let a = spawn(&mut sent, &leader, "a");
    let b = spawn(&mut sent, &a, "b");
    // T2's session gets the first session's environment and state root (QA round 2, finding 3).
    let pane = live.new_session("t2");
    let up2 = live.run_at(&pane, &live.dir.join("t2"), &["up", "-Client", "claude"]);
    assert_eq!(up2["ok"], true, "{up2}");
    spawn(&mut sent, &s(&up2["leader"]["id"]), "x");
    let r = by(&live, &mut sent, &a, &["send", "team", "-BodyFile", &body]);
    let id = s(&r["id"]);
    for who in [&leader, &b] {
        let got = by(&live, &mut sent, who, &["read"]);
        // The ids a read served (4b-i, `msg-plan-4b-i-3.md` F25, finding 15).
        let ids: Vec<String> = got["ids"].as_array().unwrap().iter().map(s).collect();
        assert_eq!(ids, std::slice::from_ref(&id), "one id each");
    }
    assert_eq!(
        by(
            &live,
            &mut sent,
            &b,
            &["send", "a", "-BodyFile", &body, "-Re", &id]
        )["hop"],
        1
    );
    assert_eq!(
        by(&live, &mut sent, &b, &["send", "x", "-BodyFile", &body])["check"],
        "target"
    );
    let kids = by(
        &live,
        &mut sent,
        &leader,
        &["send", "children", "-BodyFile", &body],
    );
    assert_eq!(
        kids["recipients"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| s(&x["id"]))
            .collect::<Vec<_>>(),
        std::slice::from_ref(&a)
    );
    // The quota through the live client (F22): a has sent one (team); 119 more fill the hour, the 121st refuses.
    for n in 0..119 {
        assert_eq!(
            by(
                &live,
                &mut sent,
                &a,
                &["send", "leader", "-BodyFile", &body]
            )["ok"],
            true,
            "send {}",
            n + 2
        );
    }
    let r = by(
        &live,
        &mut sent,
        &a,
        &["send", "leader", "-BodyFile", &body],
    );
    assert_eq!(
        (r["check"].as_str(), r["retryAt"].is_string()),
        (Some("quota"), true),
        "the 121st: {r}"
    );
}

/// Receipts end to end on Windows (4b-i): b's unacked batch is served again, then acked; a resumed b (another
/// process) gets a rebuilt batch for unacked mail.
#[test]
fn an_unacked_batch_is_served_again_and_rebuilt_for_a_successor() {
    let Some(live) = Live::start() else { return };
    let (task, brief, body) = (
        live.dir.join("task.txt"),
        live.dir.join("brief.md"),
        live.dir.join("body.md"),
    );
    for (p, t) in [(&task, "say hi"), (&brief, "brief"), (&body, "hello")] {
        std::fs::write(p, t).unwrap();
    }
    let (task, brief, body) = (
        task.display().to_string(),
        brief.display().to_string(),
        body.display().to_string(),
    );
    let leader = s(&live.run(&["up", "-Client", "claude"])["leader"]["id"]);
    let mut sent = HashMap::new();
    let spawn = |sent: &mut HashMap<u32, usize>, name: &str| {
        let r = by(
            &live,
            sent,
            &leader,
            &[
                "spawn",
                "-Client",
                "claude",
                "-TaskFile",
                &task,
                "-BriefFile",
                &brief,
                "-Context",
                "brief",
                "-Name",
                name,
            ],
        );
        assert_eq!(r["ok"], true, "{name}: {r}");
        s(&r["id"])
    };
    let (a, b) = (spawn(&mut sent, "a"), spawn(&mut sent, "b"));
    for _ in 0..2 {
        assert_eq!(
            by(&live, &mut sent, &a, &["send", "b", "-BodyFile", &body])["ok"],
            true
        );
    }
    let first = by(&live, &mut sent, &b, &["read", "-Deliver"]);
    assert_eq!(first["ids"].as_array().map(Vec::len), Some(2), "{first}");
    assert_eq!(
        by(&live, &mut sent, &b, &["read", "-Deliver"])["batch"],
        first["batch"]
    );
    assert_eq!(
        by(&live, &mut sent, &b, &["read", "-Ack", &s(&first["batch"])])["acked"],
        true
    );
    by(&live, &mut sent, &a, &["send", "b", "-BodyFile", &body]);
    let pending = by(&live, &mut sent, &b, &["read", "-Deliver"]);
    let sid = s(&member_file(&live, &b, "record.json")["sessionId"]);
    let old = client_pid(&live, &sid, 0);
    // Held across the stop until the successor is found: its pid cannot be the predecessor's.
    let pinned = Pinned::pid(old);
    ready::wait_conversation(&live.dir, &sid); // PM call 12
    assert_eq!(by(&live, &mut sent, &leader, &["stop", "b"])["ok"], true);
    let resumed = by(&live, &mut sent, &leader, &["resume", "b"]);
    assert_eq!(resumed["ok"], true, "{resumed}");
    proof_of(&live, &s(&resumed["agent"]["id"]));
    // The resumed B: matched by session id or argv as on Unix, another process than its predecessor (F20).
    let new = client_pid(&live, &sid, old);
    drop(pinned);
    assert_ne!(new, old, "a new process");
    let rebuilt = by_pid(&live, &mut sent, new, &["read", "-Deliver"]);
    assert_eq!(rebuilt["ids"], pending["ids"]);
    assert_ne!(rebuilt["batch"], pending["batch"]);
}

/// Posts a background line (`@bg`) to member `id`, once its client took the previous command; the path of its reply.
fn post_bg(live: &Live, sent: &mut HashMap<u32, usize>, id: &str, args: &[&str]) -> PathBuf {
    proof_of(live, id);
    let pid = client_pid(
        live,
        &s(&member_file(live, id, "record.json")["sessionId"]),
        0,
    );
    let n = sent.entry(pid).or_default();
    *n += 1;
    let cmd = live.dir.join(format!("cmd.{pid}"));
    live.wait("client took its last command", || {
        (!cmd.exists()).then_some(())
    });
    let held = live.dir.join(format!("cmd.{pid}.part"));
    std::fs::write(&held, format!("@bg {}\n", args.join("\t"))).unwrap();
    std::fs::rename(held, &cmd).unwrap();
    live.dir.join(format!("reply.{pid}.{n}.json"))
}

/// What an "on call" timeout shows, with no further call through the root pane (it may be the one stuck): the last
/// `list -All` the poll saw (`last`), member `id`'s folder files with their text, the background reply `reply` (json,
/// err, code) so far, and the root pane's screen.
fn on_call_diagnosis(live: &Live, id: &str, last: &str, reply: &Path) -> String {
    let folders = std::fs::read_dir(live.dir.join("state"))
        .map(|d| {
            d.filter_map(Result::ok)
                .map(|e| e.path().join("agents").join(id))
                .filter(|p| p.is_dir())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut out = format!("last list -All: {last}\n");
    for folder in folders {
        for e in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let text = std::fs::read_to_string(e.path()).unwrap_or_default();
            out.push_str(&format!("{}: {}\n", e.path().display(), text.trim()));
        }
    }
    for ext in ["json", "err", "code"] {
        let file = reply.with_extension(ext);
        let text = std::fs::read_to_string(&file).unwrap_or_else(|e| format!("<{e}>"));
        out.push_str(&format!("{}: {}\n", file.display(), text.trim()));
    }
    out.push_str(&format!("root pane:\n{}", live.screen(&live.root)));
    out
}

#[test]
fn a_copilot_member_reports_done_then_listens_on_call() {
    let Some(live) = Live::start() else { return };
    let (task, brief, body) = (
        live.dir.join("task.txt"),
        live.dir.join("brief.md"),
        live.dir.join("body.md"),
    );
    for (p, t) in [(&task, "say hi"), (&brief, "brief"), (&body, "nonce-7f3a")] {
        std::fs::write(p, t).unwrap();
    }
    let (task, brief, body) = (
        task.display().to_string(),
        brief.display().to_string(),
        body.display().to_string(),
    );
    let leader = s(&live.run(&["up", "-Client", "claude"])["leader"]["id"]);
    let mut sent = HashMap::new();
    let spawn = |sent: &mut HashMap<u32, usize>, client: &str, name: &str| {
        s(&by(
            &live,
            sent,
            &leader,
            &[
                "spawn",
                "-Client",
                client,
                "-TaskFile",
                &task,
                "-BriefFile",
                &brief,
                "-Context",
                "brief",
                "-Name",
                name,
            ],
        )["id"])
    };
    let (a, b) = (
        spawn(&mut sent, "claude", "a"),
        spawn(&mut sent, "copilot", "b"),
    );
    // The last `list -All` row of b and how long the call took, for a timeout's diagnosis.
    let last = std::cell::RefCell::new(String::new());
    // Listed by the leader: a board holds only its caller's team (`membership::locals` skips other sessions), and the
    // root pane is not in the team `up` made.
    let on_call = |sent: &mut HashMap<u32, usize>| {
        let t = Instant::now();
        let list = by(&live, sent, &leader, &["list", "-All"]);
        let row = list["agents"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["name"] == "b").cloned());
        *last.borrow_mut() = format!("{:?} {}", t.elapsed(), row.as_ref().unwrap_or(&list));
        row.is_some_and(|x| x["activity"] == "on call")
    };
    assert_eq!(
        by(&live, &mut sent, &b, &["report", "done"])["state"],
        "done"
    );
    let reply = post_bg(&live, &mut sent, &b, &["read", "-Wait", "600"]);
    live.wait_or(
        "on call (first wait)",
        || on_call(&mut sent).then_some(()),
        || on_call_diagnosis(&live, &b, &last.borrow(), &reply),
    );
    by(&live, &mut sent, &a, &["send", "b", "-BodyFile", &body]);
    // Sender exit: A leaves before B collects; the mail is durable, the wait still returns it.
    let a_pid = client_pid(
        &live,
        &s(&member_file(&live, &a, "record.json")["sessionId"]),
        0,
    );
    std::fs::write(live.dir.join(format!("quit.{a_pid}")), "0").unwrap();
    live.wait("sender exit", || {
        live.dir
            .join(format!("exited.{a_pid}"))
            .exists()
            .then_some(())
    });
    let got: Value =
        serde_json::from_str(&live.wait("batch", || std::fs::read_to_string(&reply).ok())).unwrap();
    assert!(s(&got["text"]).contains("nonce-7f3a"), "{got}");
    let t = by(
        &live,
        &mut sent,
        &b,
        &["read", "-Wait", "1", "-Ack", &s(&got["batch"])],
    );
    assert_eq!(
        (&t["acked"], &t["timeout"]),
        (&serde_json::json!(true), &serde_json::json!(true)),
        "{t}"
    );
    let reply = post_bg(&live, &mut sent, &b, &["read", "-Wait", "600"]);
    live.wait_or(
        "on call (second wait)",
        || on_call(&mut sent).then_some(()),
        || on_call_diagnosis(&live, &b, &last.borrow(), &reply),
    );
    assert_eq!(
        by(&live, &mut sent, &b, &["read", "-Cancel"])["cancelled"],
        true
    );
    let c: Value =
        serde_json::from_str(&live.wait("cancelled", || std::fs::read_to_string(&reply).ok()))
            .unwrap();
    assert_eq!(c["cancelled"], true);
    by(
        &live,
        &mut sent,
        &leader,
        &["send", "b", "-BodyFile", &body],
    );
    let d1 = by(&live, &mut sent, &b, &["read", "-Deliver"]);
    assert_eq!(
        by(&live, &mut sent, &b, &["read", "-Deliver"])["batch"],
        d1["batch"],
        "no -Ack: re-served"
    );
    let mail = std::fs::read_dir(live.dir.join("state"))
        .unwrap()
        .map(|e| e.unwrap().path().join("mail"))
        .find(|p| p.is_dir())
        .unwrap();
    std::fs::write(mail.join("fault-file"), "").unwrap();
    assert_eq!(
        by(&live, &mut sent, &b, &["read", "-Ack", &s(&d1["batch"])])["check"],
        "mail"
    );
    std::fs::write(mail.join("fault-folder"), "").unwrap();
    assert_eq!(
        by(&live, &mut sent, &b, &["read", "-Ack", &s(&d1["batch"])])["check"],
        "mail"
    );
    assert_eq!(
        by(&live, &mut sent, &b, &["read", "-Ack", &s(&d1["batch"])])["duplicate"],
        true
    );
    // A tagged hook: a process with the terminal id of b, outside its client chain and outside rmux.
    let addr = s(&member_file(&live, &b, "record.json")["hcAddress"]);
    let (script, out, done) = (
        live.dir.join("tagged.cmd"),
        live.dir.join("tagged.json"),
        live.dir.join("tagged.done"),
    );
    std::fs::write(
        &script,
        [
            "@echo off",
            "set RMUX=",
            "set TMUX=",
            &format!("set HC_TERMINAL_ID={addr}"),
            &format!("\"{MUX_AGENT}\" read -Count > \"{}\"", out.display()),
            &format!("echo done> \"{}\"", done.display()),
        ]
        .join("\r\n"),
    )
    .unwrap();
    live.line(&live.root, &format!("cmd /d /c \"{}\"", script.display()));
    live.wait("tagged hook", || done.exists().then_some(()));
    assert_eq!(
        serde_json::from_str::<Value>(&std::fs::read_to_string(&out).unwrap()).unwrap()["check"],
        "tagged"
    );
    let screen = live.call(&["capture-pane", "-p", "-t", &live.root]);
    assert!(!screen.contains("mail from"), "no notice typed: {screen}");
    // No keystrokes reach a recipient either: b (the one recipient here) got the body only through `read`, never
    // typed into its client's stdin or drawn on its pane.
    let record = member_file(&live, &b, "record.json");
    let b_pid = client_pid(&live, &s(&record["sessionId"]), 0);
    let typed =
        std::fs::read_to_string(live.dir.join(format!("input.{b_pid}.log"))).unwrap_or_default();
    assert!(!typed.contains("nonce-7f3a"), "typed into b: {typed}");
    let b_screen = live.screen(&s(&member_file(&live, &b, "view.json")["pane"]));
    assert!(
        !b_screen.contains("nonce-7f3a") && !b_screen.contains("mail from"),
        "drawn on b: {b_screen}"
    );
}

/// A `cmd.exe` pane split into `session` (cascade-3d call 26: `up`'s team session), with the private core's
/// environment and this test's state root set in the pane itself (a split does not get the session's `-e` variables
/// in rmux 0.10).
fn team_pane(live: &Live, session: &str) -> String {
    let pane = live
        .call(&[
            "split-window",
            "-v",
            "-t",
            session,
            "-P",
            "-F",
            "#{pane_id}",
            "cmd.exe",
        ])
        .trim()
        .to_string();
    live.prompt(&pane);
    for (key, value) in &live.core.env {
        live.line(&pane, &format!("set {key}={}", value.to_string_lossy()));
    }
    let state = live.dir.join("state");
    live.line(&pane, &format!("set MUX_AGENTS_STATE={}", state.display()));
    // (CI d14aeb2): rmux 0.10 (dfd68c77) gives a split the base environment of the pane it splits, and a
    // session's first panes the whole environment of the client that ran `new-session`. After `crash_up`, that
    // client is the crashed `up`, so a pane split in its session inherits MUX_AGENTS_CRASH, and an `up` typed there
    // halts at the same step (exit 86, no reply).
    live.line(&pane, "set MUX_AGENTS_CRASH=");
    pane
}

/// cascade-3d live on rmux (Windows): the Unix scenario through the same public paths (calls 12, 26). A person's
/// commands run from a pane in `up`'s team session, whose bar is closed (and proven closed) before the crash.
#[test]
fn a_cascade_stop_ends_b_before_a_and_a_second_stop_finishes() {
    let Some(mut live) = Live::start() else {
        return;
    };
    let (task, brief) = (live.dir.join("task.txt"), live.dir.join("brief.md"));
    std::fs::write(&task, "say hi").unwrap();
    std::fs::write(&brief, "brief").unwrap();
    let (task, brief) = (task.display().to_string(), brief.display().to_string());
    let up = live.run(&["up", "-Client", "claude"]);
    let leader = s(&up["leader"]["id"]);
    let team = team_pane(&live, &s(&up["session"]));
    let close = live.run_any_in(&team, &["sidebar", "-Close"]);
    assert_eq!(close["ok"], true, "{close}");
    let again = live.run_any_in(&team, &["sidebar", "-Close"]);
    let none = again["panes"].as_array().is_none_or(Vec::is_empty);
    assert!(
        again["ok"] == true && none,
        "the team's bar is closed: {again}"
    );
    let mut sent = HashMap::new();
    let args = |name: &str| -> Vec<String> {
        [
            "spawn",
            "-Client",
            "claude",
            "-TaskFile",
            &task,
            "-BriefFile",
            &brief,
            "-Context",
            "brief",
            "-Name",
            name,
        ]
        .map(String::from)
        .to_vec()
    };
    let spawn = |live: &Live, sent: &mut HashMap<u32, usize>, who: &str, name: &str| {
        let a = args(name);
        let r = by(
            live,
            sent,
            who,
            &a.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        assert_eq!(r["ok"], true, "{name}: {r}");
        // o2 call 35 (integration): ready before any stop ends it, so it ends an ordinary member.
        wait_ready(live, &s(&r["id"]));
        s(&r["id"])
    };
    let left = |live: &Live, id: &str| {
        let teams = agent_dir(live, id)
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("teams");
        std::fs::read_dir(teams).is_ok_and(|d| {
            d.flatten()
                .any(|e| e.path().join(format!("{id}.json")).exists())
        })
    };
    // 1. The leader stops a1 by name, inside the tree: b1, then a1; every notice; no journal left.
    let a1 = spawn(&live, &mut sent, &leader, "a1");
    let b1 = spawn(&live, &mut sent, &a1, "b1");
    let r = by(&live, &mut sent, &leader, &["stop", "a1"]);
    let got = (&r["stopped"], &r["unresolved"]);
    assert_eq!(
        got,
        (&serde_json::json!(true), &serde_json::json!([])),
        "{r}"
    );
    assert!(agent_dir(&live, &b1).join("gens/0/notice.json").exists() && !left(&live, &a1));
    // 2. A person stops a2 from the team's pane, killed right after b2's notice.
    let a2 = spawn(&live, &mut sent, &leader, "a2");
    let b2 = spawn(&live, &mut sent, &a2, "b2");
    let step = format!("cascade-noticed-{b2}");
    let code = run_crashed_in(&live, &team, &step, &["stop", "a2"]);
    assert_eq!(code, 86, "killed after b2's notice");
    let address = |id: &str| s(&member_file(&live, id, "record.json")["hcAddress"]);
    assert_eq!(
        hc_get(&live, &address(&b2))["state"],
        "finished",
        "b2 ended first"
    );
    assert_eq!(hc_get(&live, &address(&a2))["state"], "live", "a2 after b2");
    assert!(left(&live, &a2), "the journal is kept");
    let a = args("c2");
    let r = by(
        &live,
        &mut sent,
        &a2,
        &a.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert_eq!(r["check"], "closed", "a spawn under a2: {r}");
    // 3. The private core restarts; the journal is still there; a second person stop finishes it.
    assert!(live.core.stop(), "core stop");
    live.core.start();
    assert!(left(&live, &a2), "kept across the restart");
    live.wait("a second stop finished the cascade", || {
        let _ = live.run_any_in(&team, &["stop", "a2"]);
        (!left(&live, &a2)).then_some(())
    });
    assert!(
        agent_dir(&live, &a2).join("gens/0/notice.json").exists(),
        "a2 noticed"
    );
}

/// `<state>/<server key>/agents/<id>`: the one server key folder that holds member `id`.
fn agent_dir(live: &Live, id: &str) -> PathBuf {
    let found: Vec<PathBuf> = std::fs::read_dir(live.dir.join("state"))
        .unwrap()
        .map(|e| e.unwrap().path().join("agents").join(id))
        .filter(|p| p.is_dir())
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    found.into_iter().next().unwrap()
}

/// `hc get <address> --json` on the private core.
fn hc_get(live: &Live, address: &str) -> Value {
    private_core::run(live.core.command(&["get", address, "--json"]), &live.dir).unwrap()
}

/// release-1d live on rmux (Windows): stop the core so hc keeps the terminal as PowerShell's recovery shell (Lost),
/// then release it: the shell stays live carrying exactly mux.kept and mux.keptName; released.json exists.
#[test]
fn a_lost_member_is_released_and_keeps_only_its_kept_labels() {
    let Some(mut live) = Live::start() else {
        return;
    };
    let w = live.spawn("w1");
    let id = w["id"].as_str().unwrap().to_string();
    let address = w["hcAddress"].as_str().unwrap().to_string();
    let seeded = live.run(&["__life", "seed", &id, "0"]);
    assert_eq!(seeded["ok"], true, "{seeded}");
    let before = hc_get(&live, &address)["labels"].clone();
    assert!(live.core.stop(), "core stop");
    live.core.start();
    live.wait("the terminal is Lost", || {
        (hc_get(&live, &address)["argv"][1] == "-NoExit").then_some(())
    });
    let out = live.run(&["__life", "release", &id, "0"]);
    assert_eq!(out["released"], true, "{out}");
    let t = hc_get(&live, &address);
    assert_eq!(t["state"], "live");
    let want =
        serde_json::json!({"mux.kept": before["mux.team"], "mux.keptName": before["mux.name"]});
    assert_eq!(t["labels"], want);
    assert!(agent_dir(&live, &id).join("gens/0/released.json").exists());
}

/// `mux-agent <args>` in the root pane with MUX_AGENTS_CRASH=<step> for that process only; its exit code.
fn run_crashed(live: &Live, step: &str, args: &[&str]) -> i32 {
    run_crashed_in(live, &live.root, step, args)
}

/// `run_crashed` typed into `pane` (cascade-3d call 26).
fn run_crashed_in(live: &Live, pane: &str, step: &str, args: &[&str]) -> i32 {
    let (script, code, done) = (
        live.dir.join("crash.cmd"),
        live.dir.join("crash.code"),
        live.dir.join("crash.done"),
    );
    let _ = std::fs::remove_file(&done);
    let args = args
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(" ");
    let body = format!(
        "@setlocal\r\n@set MUX_AGENTS_CRASH={step}\r\n@\"{MUX_AGENT}\" {args} > nul\r\n@echo %errorlevel%> \"{}\"\r\n@echo done> \"{}\"\r\n",
        code.display(),
        done.display()
    );
    std::fs::write(&script, body).unwrap();
    live.line(pane, &format!("\"{}\"", script.display()));
    live.wait("the crashed command", || done.exists().then_some(()));
    std::fs::read_to_string(code)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// settle-1b live on rmux (Windows), b-calls 38: a forward killed at `promote` leaves generation 0 orphan-running;
/// G11 ends it; hc shows it finished.
#[test]
fn an_orphan_left_by_a_forward_crash_is_ended_by_terminate() {
    let Some(live) = Live::start() else {
        return;
    };
    let w = live.spawn("w1");
    let id = w["id"].as_str().unwrap().to_string();
    let address = w["hcAddress"].as_str().unwrap().to_string();
    let seeded = live.run(&["__life", "seed", &id, "0"]);
    assert_eq!(seeded["ok"], true, "{seeded}");
    assert_eq!(
        run_crashed(&live, "promote", &["__life", "forward", &id, "1"]),
        86,
        "killed at promote"
    );
    let record = std::fs::read(agent_dir(&live, &id).join("record.json")).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&record).unwrap();
    assert_eq!(
        record["generation"], "1",
        "generation 1 was promoted before the kill"
    );
    assert_eq!(
        hc_get(&live, &address)["state"],
        "live",
        "orphan 0 still runs"
    );
    live.wait("terminate ended the orphan", || {
        let out = live.run_any(&["__life", "terminate", &id, "0"]);
        (out["ok"] == true && out["ended"] == true).then_some(())
    });
    assert_eq!(hc_get(&live, &address)["state"], "finished");
    assert!(agent_dir(&live, &id).join("gens/0/ended.json").exists());
}

/// report-2b live on Windows (rmux), as tests/live.rs: without and with the launcher barrier (PM call 18).
#[test]
fn a_new_member_reports_ready_within_150_s() {
    for barrier in [false, true] {
        let Some(live) = Live::start() else {
            return;
        };
        let state = live.dir.join("state");
        if barrier {
            native::private_root(&state);
            std::fs::write(state.join("test-client-barrier"), "").unwrap();
        }
        // r2b call 35: one deadline from the launch boundary; the spawn and every wait up to ready.json spend it.
        let deadline = native::Deadline::start(native::READY);
        let y = live.spawn("w1");
        let (id, sid) = (s(&y["id"]), s(&y["sessionId"]));
        let (c, r) = deadline.wait(
            "client.json and ready.json",
            || {
                Some((
                    gen0_file(&live, &id, "client.json")?,
                    gen0_file(&live, &id, "ready.json")?,
                ))
            },
            || {
                format!(
                    "barrier {barrier}: client {:?} ready {:?}",
                    gen0_file(&live, &id, "client.json"),
                    gen0_file(&live, &id, "ready.json")
                )
            },
        );
        assert_eq!(
            (&r["pid"], &r["start"]),
            (&c["pid"], &c["start"]),
            "barrier {barrier}"
        );
        // After ready.json: the client lookup waits on its own, outside the readiness deadline.
        let client = client_of(&live, &sid);
        assert!(
            client["env"]["HC_TERMINAL_ID"]
                .as_str()
                .is_some_and(|v| !v.is_empty()),
            "{client}"
        );
        assert!(
            client["env"]["TMUX"].is_null() && client["env"]["RMUX"].is_null(),
            "{client}"
        );
        if barrier {
            let marks: Vec<String> = std::fs::read_dir(&state)
                .unwrap()
                .filter_map(|e| {
                    let e = e.ok()?;
                    let n = e.file_name().to_string_lossy().into_owned();
                    n.starts_with("test-barrier-")
                        .then(|| std::fs::read_to_string(e.path()).unwrap())
                })
                .collect();
            assert_eq!(marks, ["report-first"], "report.json before client.json");
        }
    }
}

/// The fake client record (`client.<pid>.json`) whose `sessionId` is `sid`, through `clients.log`; waited for.
fn client_of(live: &Live, sid: &str) -> Value {
    live.wait("the client of the new member", || {
        let log = std::fs::read_to_string(live.dir.join("clients.log")).ok()?;
        log.lines().find_map(|pid| {
            let text =
                std::fs::read_to_string(live.dir.join(format!("client.{}.json", pid.trim())))
                    .ok()?;
            let v: Value = serde_json::from_str(&text).ok()?;
            (v["sessionId"] == sid).then_some(v)
        })
    })
}

/// o2 calls 33/35: waits for member `id`'s `ready.json` in its record's generation (its fake client's startup report
/// promoted it), so a test that then stops it ends an ordinary member, not one failed before readiness.
fn wait_ready(live: &Live, id: &str) {
    let path = || {
        let folder = agent_dir(live, id);
        let r = member_file(live, id, "record.json");
        let n = r["generation"].as_str().unwrap_or("0").to_string();
        folder.join("gens").join(n).join("ready.json")
    };
    native::Deadline::start(native::READY).wait(
        "ready.json",
        || path().exists().then_some(()),
        || format!("{id}: {}", path().display()),
    );
}

/// `gens/0/<file>` of member `id` (found by `agent_dir`); None until it is whole.
fn gen0_file(live: &Live, id: &str, file: &str) -> Option<Value> {
    let p = agent_dir(live, id).join("gens").join("0").join(file);
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

/// Quits member `id`'s fake client and waits for its exit marker.
fn quit_member(live: &Live, id: &str) {
    let pid = client_pid(
        live,
        &s(&member_file(live, id, "record.json")["sessionId"]),
        0,
    );
    std::fs::write(live.dir.join(format!("quit.{pid}")), "0").unwrap();
    live.wait("client exit", || {
        live.dir
            .join(format!("exited.{pid}"))
            .exists()
            .then_some(())
    });
}
fn finished(live: &Live, id: &str) -> bool {
    let address = s(&member_file(live, id, "record.json")["hcAddress"]);
    eventually(Duration::from_secs(60), || {
        hc_get(live, &address)["state"] == "finished"
    })
}
fn parent_and_depth(live: &Live, id: &str) -> (Value, Value) {
    let r = member_file(live, id, "record.json");
    (r["parentAgent"]["id"].clone(), r["depth"].clone())
}
/// The bodies in member `id`'s mailbox (`<state>/<key>/mail/<mailbox>.jsonl`; an inherited `mailbox` honoured).
fn mail_bodies(live: &Live, id: &str) -> Vec<Value> {
    let r = member_file(live, id, "record.json");
    let key = r
        .get("mailbox")
        .and_then(Value::as_str)
        .unwrap_or(id)
        .to_string();
    let keyed = agent_dir(live, id)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let text = std::fs::read_to_string(keyed.join("mail").join(format!("{key}.jsonl")))
        .unwrap_or_default();
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|m| m["body"].clone())
        .collect()
}
/// A person's command typed into the team's pane; its reply must be `ok`.
fn team_run(live: &Live, team: &str, args: &[&str]) -> Value {
    let v = live.run_any_in(team, args);
    assert_eq!(v["ok"], true, "{args:?}: {v}");
    v
}

/// adopt-3e live on rmux (Windows): the Unix scenario through the same public commands (calls 3, 16, 23). A person's
/// commands run from a pane in `up`'s team session, whose bar is closed.
#[test]
fn adoption_moves_b_and_a_resumed_successor_stops_its_child() {
    use serde_json::json;
    let Some(live) = Live::start() else { return };
    let (task, brief) = (live.dir.join("task.txt"), live.dir.join("brief.md"));
    std::fs::write(&task, "say hi").unwrap();
    std::fs::write(&brief, "brief").unwrap();
    let (task, brief) = (task.display().to_string(), brief.display().to_string());
    let up = live.run(&["up", "-Client", "claude"]);
    let x = s(&up["leader"]["id"]);
    let team = team_pane(&live, &s(&up["session"]));
    team_run(&live, &team, &["sidebar", "-Close"]);
    let mut sent = HashMap::new();
    let spawn = |live: &Live, sent: &mut HashMap<u32, usize>, who: &str, name: &str| {
        let args = [
            "spawn",
            "-Client",
            "claude",
            "-TaskFile",
            task.as_str(),
            "-BriefFile",
            brief.as_str(),
            "-Context",
            "brief",
            "-Name",
            name,
        ];
        let r = by(live, sent, who, &args);
        assert_eq!(r["ok"], true, "{name}: {r}");
        s(&r["id"])
    };
    let a = spawn(&live, &mut sent, &x, "a1");
    let b = spawn(&live, &mut sent, &a, "b1");
    quit_member(&live, &a);
    assert!(finished(&live, &a), "A finished");
    team_run(&live, &team, &["list"]); // reaps A
    team_run(&live, &team, &["list"]); // sweeps: X adopts B
    assert_eq!(
        parent_and_depth(&live, &b),
        (json!(x), json!(1)),
        "X adopted B"
    );
    let up_md = live.dir.join("up.md");
    std::fs::write(&up_md, "from b1").unwrap();
    let up_md = up_md.display().to_string();
    let r = by(
        &live,
        &mut sent,
        &b,
        &["send", "parent", "-BodyFile", up_md.as_str()],
    );
    assert_eq!(r["ok"], true, "{r}");
    assert!(
        mail_bodies(&live, &x).contains(&json!("from b1")),
        "X's mailbox"
    );
    let address = |id: &str| s(&member_file(&live, id, "record.json")["hcAddress"]);
    assert_eq!(hc_get(&live, &address(&b))["state"], "live", "B works");

    let c = spawn(&live, &mut sent, &x, "c1");
    let d = spawn(&live, &mut sent, &c, "d1");
    team_run(&live, &team, &["sidebar", "-Close"]); // nothing sweeps D under X before the resume
    quit_member(&live, &c);
    assert!(finished(&live, &c), "C finished");
    team_run(&live, &team, &["list"]); // records C's end (its sweep ran before the reap)
    let c2 = s(&team_run(&live, &team, &["resume", "c1"])["agent"]["id"]);
    assert_ne!(c2, c, "a successor");
    assert_eq!(
        parent_and_depth(&live, &d).0,
        json!(c),
        "D still names C (C0 resolves it)"
    );
    team_run(&live, &team, &["stop", "c1"]);
    assert!(finished(&live, &d), "stop C′ stopped D");

    let x_name = member_file(&live, &x, "record.json")["name"].clone();
    quit_member(&live, &x);
    team_run(&live, &team, &["list"]);
    let rows = team_run(&live, &team, &["list", "-All"]);
    let row = rows["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == x_name)
        .cloned();
    assert_eq!(
        row.unwrap()["life"],
        "ended",
        "the root's row ended: {rows}"
    );
    assert_eq!(
        parent_and_depth(&live, &b),
        (json!(x), json!(1)),
        "B under the ended root"
    );
    assert_eq!(
        hc_get(&live, &address(&b))["state"],
        "live",
        "B still works"
    );
    let up2 = live.dir.join("up2.md");
    std::fs::write(&up2, "after x ended").unwrap();
    let up2 = up2.display().to_string();
    let r = by(
        &live,
        &mut sent,
        &b,
        &["send", "parent", "-BodyFile", up2.as_str()],
    );
    assert_eq!(r["ok"], true, "{r}");
    assert!(
        mail_bodies(&live, &x).contains(&json!("after x ended")),
        "X's mailbox after X ended"
    );
}

/// restore-6b: `member_file` that waits: None until the file exists.
fn member_file_opt(live: &Live, id: &str, file: &str) -> Option<()> {
    let state = live.dir.join("state");
    std::fs::read_dir(&state)
        .ok()?
        .flatten()
        .any(|e| e.path().join("agents").join(id).join(file).is_file())
        .then_some(())
}

/// restore-6b: `up`, then A (claude) and B (copilot) spawned by the leader with markers; each first generation ready.
fn team_of_three(live: &Live, sent: &mut HashMap<u32, usize>) -> Vec<String> {
    let up = live.run(&["up", "-Client", "claude"]);
    let lead = s(&up["leader"]["id"]);
    std::fs::write(live.dir.join("brief.md"), "brief").unwrap();
    let brief = live.dir.join("brief.md").display().to_string();
    let mut ids = vec![lead.clone()];
    for (client, name, marker) in [("claude", "a", "MARKER-A"), ("copilot", "b", "MARKER-B")] {
        let task = live.dir.join(format!("task-{name}.txt"));
        std::fs::write(&task, format!("say {marker}")).unwrap();
        let task = task.display().to_string();
        let args = [
            "spawn",
            "-Client",
            client,
            "-TaskFile",
            &task,
            "-BriefFile",
            &brief,
            "-Context",
            "brief",
            "-Name",
            name,
        ];
        let r = by(live, sent, &lead, &args);
        ids.push(s(&r["id"]));
    }
    for id in &ids {
        live.wait("ready", || member_file_opt(live, id, "gens/0/ready.json"));
    }
    ids
}

/// restore-6b ambiguity 14: the core killed (`taskkill /F`, never `/T`); waits until hc shows every member terminal
/// Lost. Returns the records before the kill and the predecessor client pids, captured before the kill (r6b call 9).
fn lose(live: &mut Live, ids: &[String]) -> (Vec<Value>, Vec<u32>, Vec<Pinned>) {
    let before: Vec<Value> = ids
        .iter()
        .map(|id| member_file(live, id, "record.json"))
        .collect();
    let old: Vec<u32> = before
        .iter()
        .map(|r| client_pid(live, &s(&r["sessionId"]), 0))
        .collect();
    // Opened before the kill and returned, so a caller finding each successor by `client_pid(.., old)` cannot meet a
    // successor that Windows gave its predecessor's pid.
    let pinned: Vec<Pinned> = old.iter().map(|&pid| Pinned::pid(pid)).collect();
    // r6b-calls "how a live test produces a Lost member": the core and each member's terminal (client and `hold`, by
    // pid, `taskkill /F` never `/T`); a core kill alone loses nothing.
    let terminals: Vec<(u32, Option<i64>)> = old
        .iter()
        .flat_map(|&pid| live.core.terminal_of(pid))
        .collect();
    live.core.kill_hard_with(&terminals);
    let live: &Live = live;
    // (CI d14aeb2): the wait reads what reconcile reads (`gens::find`: the generation's labels, then each
    // terminal) and asks for the shell `lifecycle::classify` calls Lost, for every member in one pass, twice running.
    // "Live and not the launcher" passed while `up`'s own read of b still answered Unknown("hc"); an hc error (the
    // restarted core still adopting, a89bacc) is "not yet".
    let mut settled = 0;
    live.wait_or(
        "every member Lost",
        || {
            let all = before
                .iter()
                .all(|r| matches!(hc_view(live, r).as_deref(), Ok([t]) if lost_shell(t)));
            settled = if all { settled + 1 } else { 0 };
            (settled >= 2).then_some(())
        },
        || hc_report(live, &before),
    );
    (before, old, pinned)
}

/// What reconcile reads of member `r`'s active generation: `hc ls --all` by its `mux.id` and `mux.gen` labels, then
/// `hc get` of each terminal listed; an hc failure as its error text.
fn hc_view(live: &Live, r: &Value) -> Result<Vec<Value>, String> {
    let (id, generation) = (s(&r["id"]), s(&r["generation"]));
    let (by_id, by_gen) = (format!("mux.id={id}"), format!("mux.gen={generation}"));
    let ls = [
        "ls", "--all", "--label", &by_id, "--label", &by_gen, "--json",
    ];
    let listed =
        private_core::run(live.core.command(&ls), &live.dir).map_err(|e| format!("ls: {e}"))?;
    listed["terminals"]
        .as_array()
        .ok_or_else(|| format!("ls: {listed}"))?
        .iter()
        .map(|t| {
            let a = s(&t["address"]);
            private_core::run(live.core.command(&["get", &a, "--json"]), &live.dir)
                .map_err(|e| format!("get {a}: {e}"))
        })
        .collect()
}

/// Every member's `hc_view` and the core's `server status`, for a failure message.
fn hc_report(live: &Live, records: &[Value]) -> String {
    let mut out: Vec<String> = records
        .iter()
        .map(|r| {
            format!(
                "{} gen {}: {:?}",
                r["id"],
                r["generation"],
                hc_view(live, r)
            )
        })
        .collect();
    let status = private_core::run(
        live.core.command(&["server", "status", "--json"]),
        &live.dir,
    );
    out.push(format!("server status: {status:?}"));
    out.join("\n")
}

/// The ids of an `up` reply array, sorted.
fn sorted_ids(reply: &Value, key: &str) -> Vec<String> {
    let mut v: Vec<String> = reply[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| s(&e["id"]))
        .collect();
    v.sort();
    v
}

/// restore-6b spec live "Abrupt loss", "Ready after restore" and "Ended" on Windows (r6b call 9). The adjudicating
/// `list` runs as the restored leader (checklist 22).
#[test]
fn restore_resumes_every_lost_member_after_a_core_kill_on_windows() {
    let Some(mut live) = Live::start() else {
        return;
    };
    let mut sent = HashMap::new();
    let ids = team_of_three(&live, &mut sent);
    let (before, old, _pinned) = lose(&mut live, &ids);
    let up = live.run(&["up", "-Client", "claude"]);
    assert_eq!(up["created"], json!(false), "{up}");
    let mut want = ids.clone();
    want.sort();
    assert_eq!(
        sorted_ids(&up, "restored"),
        want,
        "every lost member restored: {up}\nhc now:\n{}",
        hc_report(&live, &before)
    );
    let mut news = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let r = member_file(&live, id, "record.json");
        assert_eq!(
            (&r["generation"], &r["sessionId"]),
            (&json!("1"), &before[i]["sessionId"]),
            "{id}"
        );
        let sid = s(&r["sessionId"]);
        let new = client_pid(&live, &sid, old[i]); // newest first, the predecessor skipped: the successor
        news.push(new);
        let path = live.dir.join(format!("client.{new}.json"));
        let c: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let argv = c["argv"].as_array().unwrap();
        assert!(
            argv.windows(2)
                .any(|w| w[0] == "--resume" && w[1] == sid.as_str()),
            "{c}"
        );
        if i > 0 {
            let marker = if i == 1 { "MARKER-A" } else { "MARKER-B" };
            assert!(
                !c["argv"].to_string().contains(marker),
                "the task is never resent"
            );
            assert!(
                c["recalled"].to_string().contains(marker),
                "the same conversation"
            );
        }
        live.wait("ready again", || {
            member_file_opt(&live, id, "gens/1/ready.json")
        });
        let kept = hc_get(&live, &s(&before[i]["hcAddress"]));
        let mut keys: Vec<&String> = kept["labels"].as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["mux.kept", "mux.keptName"]);
    }
    // the list of the restored leader adjudicates what it shows (outcome-2; checklist 22)
    let listed = by_pid(&live, &mut sent, news[0], &["list"]);
    assert_eq!(listed["ok"], true, "{listed}");
    for id in &ids {
        assert_eq!(
            member_file(&live, id, "gens/1/outcome.json")["outcome"],
            "ok",
            "{id}"
        );
    }
    let again = live.run(&["up", "-Client", "claude"]);
    assert_eq!(again["restored"], json!([]), "a second up starts nothing");
    // Ended: the restored A quits on its own; no up brings it back.
    std::fs::write(live.dir.join(format!("quit.{}", news[1])), "0").unwrap();
    live.wait("A exited", || {
        live.dir
            .join(format!("exited.{}", news[1]))
            .is_file()
            .then_some(())
    });
    by_pid(&live, &mut sent, news[0], &["list"]); // reaps the end (registry)
    let third = live.run(&["up", "-Client", "claude"]);
    assert_eq!(
        third["restored"],
        json!([]),
        "an ended member stays ended: {third}"
    );
    assert_eq!(
        member_file(&live, &ids[1], "record.json")["generation"],
        "1"
    );
}

/// restore-6b spec live "Managed vs unmanaged" on Windows. Clients this team did not start hold only the conversations
/// they are on: a Claude and a Copilot on unrelated conversations hold nothing; a Claude resumed into A's conversation
/// holds A and names its pid, a Copilot resumed into B's holds B, and each quit frees its member.
#[test]
fn restore_resume_is_held_by_an_unmanaged_client_until_it_quits_on_windows() {
    let Some(mut live) = Live::start() else {
        return;
    };
    let mut sent = HashMap::new();
    let ids = team_of_three(&live, &mut sent);
    let (before, old, _pinned) = lose(&mut live, &ids);
    let (a_sid, b_sid) = (s(&before[1]["sessionId"]), s(&before[2]["sessionId"]));
    // Unrelated clients: another Claude Code and another Copilot session on this machine hold nothing.
    for (exe, other) in [
        ("claude.exe", "5e55fc2f-2032-48ef-a920-4af2a8e5af55"),
        ("copilot.exe", "6e66fc2f-2032-48ef-a920-4af2a8e5af56"),
    ] {
        // rmux reads a `.` in a target as window.pane: the session is named without the extension.
        let pane = live.new_session(&format!("other-{}", exe.trim_end_matches(".exe")));
        live.line(&pane, &format!("{exe} --session-id {other}"));
        client_pid(&live, other, 0);
    }
    // Strays resumed into A's and B's conversations hold exactly those.
    let mut strays = Vec::new();
    for (exe, on, was) in [
        ("claude.exe", &a_sid, old[1]),
        ("copilot.exe", &b_sid, old[2]),
    ] {
        let pane = live.new_session(&format!("stray-{}", exe.trim_end_matches(".exe")));
        live.line(&pane, &format!("{exe} --resume {on}"));
        strays.push(client_pid(&live, on, was));
    }
    let up = live.run(&["up", "-Client", "claude"]);
    assert_eq!(
        sorted_ids(&up, "restored"),
        [ids[0].clone()],
        "only the leader is free: {up}"
    );
    let held = up["held"].as_array().unwrap();
    assert_eq!(held.len(), 2, "{up}");
    for h in held {
        assert_eq!(h["reason"], "occupied", "{h}");
        let pid = strays[if h["id"] == json!(ids[1]) { 0 } else { 1 }];
        assert!(h["holder"].to_string().contains(&pid.to_string()), "{h}");
    }
    std::fs::write(live.dir.join(format!("quit.{}", strays[0])), "0").unwrap();
    live.wait("stray claude gone", || {
        live.dir
            .join(format!("exited.{}", strays[0]))
            .is_file()
            .then_some(())
    });
    let second = live.run(&["up", "-Client", "claude"]);
    assert_eq!(
        sorted_ids(&second, "restored"),
        [ids[1].clone()],
        "A is free once its stray quit: {second}"
    );
    assert_eq!(
        sorted_ids(&second, "held"),
        [ids[2].clone()],
        "the Copilot stray still holds B"
    );
    std::fs::write(live.dir.join(format!("quit.{}", strays[1])), "0").unwrap();
    live.wait("stray copilot gone", || {
        live.dir
            .join(format!("exited.{}", strays[1]))
            .is_file()
            .then_some(())
    });
    let third = live.run(&["up", "-Client", "claude"]);
    assert_eq!(sorted_ids(&third, "restored"), [ids[2].clone()], "{third}");
    for id in &ids {
        assert_eq!(
            member_file(&live, id, "record.json")["generation"],
            "1",
            "{id}"
        );
    }
}

/// Whether command pane screen `now` is `was` plus only the harness's `line` typed after `was`'s last prompt, then one
/// prompt (blank lines aside). A full pane scrolls: `was`'s first lines may be gone from the top, so every line above
/// the harness's line must be the end of `was` before its prompt, unchanged and in order.
fn harness_only(was: &[String], now: &[String], line: &str) -> bool {
    let (keep, prompt) = (was.len() - 1, &was[was.len() - 1]);
    let typed = format!("{prompt}{line}");
    let Some(k) = now.iter().rposition(|l| *l == typed) else {
        return false;
    };
    let rest: Vec<&String> = now[k + 1..].iter().filter(|l| !l.is_empty()).collect();
    k <= keep && now[..k] == was[keep - k..keep] && rest.len() == 1 && rest[0].ends_with('>')
}

// (CI integration-windows, 0450551): the exact screens of command pane %10. The pane was full, so its first line
// scrolled off when the peek's line and its prompt arrived; only the harness's line was added.
#[test]
fn a_scrolled_command_pane_gained_only_the_harness_line() {
    let s = |v: &[&str]| v.iter().map(|l| l.to_string()).collect::<Vec<_>>();
    let was = s(&[
        "3674]",
        "(c) Microsoft Corporation. All rights reserved.",
        "",
        "D:\\a\\mux-agents\\mux-agents>cd /d \"D:\\a\\_temp\\mxit-5496-10\" & \"D:\\a\\mux-agents\\mux-agents\\target\\debug\\mux-agent.exe\" \"sidebar\" \"-Close\" > \"D:\\a\\_temp\\mxit-5496-10\\at.json\" & echo done> \"D:\\a\\_temp\\mxit-5496-10\\at.done\"",
        "",
        "D:\\a\\_temp\\mxit-5496-10>",
    ]);
    let now = s(&[
        "(c) Microsoft Corporation. All rights reserved.",
        "",
        "D:\\a\\mux-agents\\mux-agents>cd /d \"D:\\a\\_temp\\mxit-5496-10\" & \"D:\\a\\mux-agents\\mux-agents\\target\\debug\\mux-agent.exe\" \"sidebar\" \"-Close\" > \"D:\\a\\_temp\\mxit-5496-10\\at.json\" & echo done> \"D:\\a\\_temp\\mxit-5496-10\\at.done\"",
        "",
        "D:\\a\\_temp\\mxit-5496-10>cd /d \"D:\\a\\_temp\\mxit-5496-10\" & \"D:\\a\\mux-agents\\mux-agents\\target\\debug\\mux-agent.exe\" \"peek\" \"b\" \"-Lines\" \"5\" > \"D:\\a\\_temp\\mxit-5496-10\\at.json\" & echo done> \"D:\\a\\_temp\\mxit-5496-10\\at.done\"",
        "",
        "D:\\a\\_temp\\mxit-5496-10>",
    ]);
    let line = "cd /d \"D:\\a\\_temp\\mxit-5496-10\" & \"D:\\a\\mux-agents\\mux-agents\\target\\debug\\mux-agent.exe\" \"peek\" \"b\" \"-Lines\" \"5\" > \"D:\\a\\_temp\\mxit-5496-10\\at.json\" & echo done> \"D:\\a\\_temp\\mxit-5496-10\\at.done\"";
    assert!(
        harness_only(&was, &now, line),
        "scrolled, harness line only"
    );
    let mut extra = now.clone();
    extra.insert(extra.len() - 1, "typed by peek".to_string());
    assert!(
        !harness_only(&was, &extra, line),
        "a line besides the harness's"
    );
    let mut lost = now.clone();
    lost.remove(0);
    lost.insert(0, "something else".to_string());
    assert!(!harness_only(&was, &lost, line), "a changed earlier line");
    assert!(!harness_only(&was, &was, line), "no harness line");
}

impl Live {
    /// reentry-6a live (call 4): `kill-server`, then a new root session on the same pipe: a new server pid, so a new
    /// key. The private core keeps running.
    fn restart(&mut self) {
        let _ = crate::bounded::output(self.rmux().arg("kill-server"), crate::bounded::LIMIT);
        self.wait("the old server to exit", || {
            let out =
                crate::bounded::output(self.rmux().arg("list-sessions"), crate::bounded::LIMIT);
            matches!(out, Ok(o) if !o.status.success()).then_some(())
        });
        self.root = self.new_session("it");
    }
}

/// The one folder every `up` of a reentry test runs in (the team is the folder's).
fn proj(live: &Live) -> PathBuf {
    live.dir.join("proj")
}

/// `up` in `proj` with `MUX_AGENTS_CRASH=<step>` set inside one script (`run_crashed`'s `setlocal`, so the console
/// never keeps it; A3c ambiguity 14); its exit code.
fn crash_up(live: &Live, step: &str) -> i32 {
    std::fs::create_dir_all(proj(live)).unwrap();
    live.line(&live.root, &format!("cd /d \"{}\"", proj(live).display()));
    run_crashed(live, step, &["up", "-Client", "claude"])
}

/// The anchor key: the one state folder that holds `agents/<id>` (no key is hashed in the test; finding 11-14 item 7).
fn anchor_key(live: &Live, id: &str) -> String {
    let keys: Vec<String> = std::fs::read_dir(live.dir.join("state"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().join("agents").join(id).is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(keys.len(), 1, "one folder holds {id}: {keys:?}");
    keys[0].clone()
}

/// `up` from the root pane in `proj`, then the leader spawns `a`; both ready before any test ends a member (o2 call
/// 35): (leader, a, session, anchor key).
fn team_of_two(live: &Live) -> (String, String, String, String) {
    let up = live.run_at(&live.root, &proj(live), &["up", "-Client", "claude"]);
    assert_eq!(up["ok"], true, "{up}");
    assert!(up.get("sidebarError").is_none(), "F6: {up}");
    let (lead, session) = (s(&up["leader"]["id"]), s(&up["session"]));
    let (task, brief) = (live.dir.join("task.txt"), live.dir.join("brief.md"));
    std::fs::write(&brief, "a child of the reentry test").unwrap();
    let (task, brief) = (task.display().to_string(), brief.display().to_string());
    let mut sent = HashMap::new();
    // Finding F12: the fake leader has no interactive Claude environment to fork, so the child is brief-only.
    let args = [
        "spawn",
        "-Client",
        "claude",
        "-TaskFile",
        &task,
        "-BriefFile",
        &brief,
        "-Context",
        "brief",
        "-Name",
        "a",
    ];
    let r = by(live, &mut sent, &lead, &args);
    assert_eq!(r["ok"], true, "spawn a: {r}");
    let a = s(&r["id"]);
    wait_ready(live, &lead);
    wait_ready(live, &a);
    let key = anchor_key(live, &lead);
    (lead, a, session, key)
}

fn views_of(reply: &Value) -> usize {
    reply["views"].as_array().map_or(0, Vec::len)
}

/// F6 (checklist 37): the reply's bar is opened and proven: `sidebar` is a pane of the reply's session, and no
/// `sidebarError`.
fn bar_shown(live: &Live, reply: &Value) {
    assert!(
        reply.get("sidebarError").is_none(),
        "no sidebarError: {reply}"
    );
    assert!(reply["sidebar"].is_string(), "the bar: {reply}");
    let panes = live.call(&[
        "list-panes",
        "-s",
        "-t",
        &s(&reply["session"]),
        "-F",
        "#{pane_id}",
    ]);
    assert!(
        panes.lines().any(|p| p.trim() == s(&reply["sidebar"])),
        "the bar is in the session: {panes} {reply}"
    );
}

/// Findings 11-14 item 32, F19: each reply entry's own `pane` and `window` are a real pane of that window in `session`
/// attaching its member's current address (`attach_program`, F11); no member is listed twice; its descriptor names
/// the current generation. Answers how many panes of `session` attach a member address.
fn views_are_panes(live: &Live, reply: &Value, key: &str, session: &str) -> usize {
    use mux_agent::agents::core_identity::attach_program;
    use mux_agent::state::root::OsKind;
    let panes = live.call(&[
        "list-panes",
        "-s",
        "-t",
        session,
        "-F",
        "#{pane_id} #{window_id} #{pane_start_command}",
    ]);
    let rows: Vec<(&str, &str, &str)> = panes
        .lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, ' ');
            Some((f.next()?, f.next()?, f.next().unwrap_or("")))
        })
        .collect();
    let views = reply["views"].as_array().expect("views");
    let mut ids: Vec<String> = views.iter().map(|v| s(&v["id"])).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), views.len(), "each member once: {reply}");
    let mut attaching = 0;
    for v in views {
        let folder = live
            .dir
            .join("state")
            .join(key)
            .join("agents")
            .join(s(&v["id"]));
        let rec: Value =
            serde_json::from_slice(&std::fs::read(folder.join("record.json")).unwrap()).unwrap();
        let desc: Value =
            serde_json::from_slice(&std::fs::read(folder.join("view.json")).unwrap()).unwrap();
        let (pane, window, address) = (s(&v["pane"]), s(&v["window"]), s(&rec["hcAddress"]));
        let attaches = |c: &str| attach_program(c, &address, OsKind::Windows).is_some();
        assert!(
            rows.iter()
                .any(|(p, w, c)| *p == pane && *w == window && attaches(c)),
            "{pane} in {window} attaches {address} in {session}: {panes}"
        );
        attaching += rows.iter().filter(|(_, _, c)| attaches(c)).count();
        assert_eq!(
            desc["gen"].to_string(),
            s(&rec["generation"]),
            "the view is the current generation's"
        );
    }
    attaching
}

/// The session that is not the root's (the team's, after a crashed `up`).
fn team_session(live: &Live) -> String {
    let root = live.field(&live.root, "#{session_id}");
    let listed = live.call(&["list-sessions", "-F", "#{session_id}"]);
    listed
        .lines()
        .map(str::trim)
        .find(|l| *l != root)
        .unwrap_or_else(|| panic!("no team session: {listed}"))
        .to_string()
}

/// A person's `team_pane` split from `session`'s first pane that is not `up`'s `hold` (its window ends with the
/// release; checklist 50).
fn person_pane(live: &Live, session: &str) -> String {
    let panes = live.call(&[
        "list-panes",
        "-s",
        "-t",
        session,
        "-F",
        "#{pane_id} #{pane_start_command}",
    ]);
    let pane = panes
        .lines()
        .find(|l| !l.split_once(' ').is_some_and(|(_, c)| runs(c, "hold")))
        .and_then(|l| l.split(' ').next())
        .unwrap_or_else(|| panic!("no pane to split in {session}: {panes}"))
        .to_string();
    team_pane(live, &pane)
}

#[test]
fn up_restores_closed_views_on_windows() {
    let Some(live) = Live::start() else { return };
    let (lead, a, session, key) = team_of_two(&live);
    let shell = person_pane(&live, &session);
    for id in [&lead, &a] {
        let at = live
            .dir
            .join("state")
            .join(&key)
            .join("agents")
            .join(id)
            .join("view.json");
        let v: Value = serde_json::from_slice(&std::fs::read(at).unwrap()).unwrap();
        live.call(&["kill-pane", "-t", &s(&v["pane"])]);
    }
    let again = live.run_at(&shell, &proj(&live), &["up", "-Client", "claude"]);
    assert_eq!(
        (&again["reentered"], &again["created"]),
        (&json!(true), &json!(false)),
        "{again}"
    );
    assert_eq!(views_of(&again), 2, "{again}");
    bar_shown(&live, &again);
    let before = views_are_panes(&live, &again, &key, &session);
    let again2 = live.run_at(&shell, &proj(&live), &["up", "-Client", "claude"]);
    assert_eq!(
        (views_of(&again2), &again2["duplicates"]),
        (2, &json!(0)),
        "row 13.1: nothing added {again2}"
    );
    bar_shown(&live, &again2);
    assert_eq!(
        views_are_panes(&live, &again2, &key, &session),
        before,
        "finding F19: no attaching pane added"
    );
}

#[test]
fn up_after_kill_server_makes_a_new_session_with_both_views_and_the_bar_on_windows() {
    let Some(mut live) = Live::start() else {
        return;
    };
    let (lead, _, _, key) = team_of_two(&live);
    let view = |live: &Live| -> Value {
        let at = live
            .dir
            .join("state")
            .join(&key)
            .join("agents")
            .join(&lead)
            .join("view.json");
        serde_json::from_slice(&std::fs::read(at).unwrap()).unwrap()
    };
    let before = view(&live)["serverKey"].clone();
    live.restart();
    let again = live.run_at(&live.root, &proj(&live), &["up", "-Client", "claude"]);
    assert_eq!(
        (&again["reentered"], &again["created"]),
        (&json!(true), &json!(false)),
        "{again}"
    );
    assert_eq!(views_of(&again), 2, "{again}");
    bar_shown(&live, &again);
    assert_ne!(
        view(&live)["serverKey"],
        before,
        "the view is on the new server"
    );
    views_are_panes(&live, &again, &key, &s(&again["session"]));
    assert_eq!(anchor_key(&live, &lead), key, "state stays at the anchor");
}

#[test]
fn up_after_a_core_loss_restores_members_and_opens_their_views_on_windows() {
    let Some(mut live) = Live::start() else {
        return;
    };
    let (lead, a, session, key) = team_of_two(&live);
    // Opened before the loss: the views end with the core.
    let shell = person_pane(&live, &session);
    lose(&mut live, &[lead.clone(), a.clone()]);
    let again = live.run_at(&shell, &proj(&live), &["up", "-Client", "claude"]);
    let mut want = vec![lead.clone(), a.clone()];
    want.sort();
    assert_eq!(sorted_ids(&again, "restored"), want, "{again}");
    assert_eq!(views_of(&again), 2, "{again}");
    bar_shown(&live, &again);
    views_are_panes(&live, &again, &key, &session);
    for id in [&lead, &a] {
        wait_ready(&live, id);
    }
}

#[test]
fn a_crash_after_the_index_then_up_makes_one_team_on_windows() {
    let Some(live) = Live::start() else { return };
    assert_eq!(crash_up(&live, "index"), 86, "crashed after the index");
    let indexes = || {
        std::fs::read_dir(live.dir.join("state").join("up")).map_or(0, |d| {
            d.filter(|e| {
                e.as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|x| x == "json")
            })
            .count()
        })
    };
    assert_eq!(
        indexes(),
        1,
        "row 13.5: the index exists right after the crash"
    );
    let up = live.run_at(&live.root, &proj(&live), &["up", "-Client", "claude"]);
    assert_eq!(up["created"], json!(true), "{up}");
    let lead = s(&up["leader"]["id"]);
    let key = anchor_key(&live, &lead);
    let leaders = std::fs::read_dir(live.dir.join("state").join(key).join("agents"))
        .unwrap()
        .count();
    assert_eq!(leaders, 1, "one leader folder");
    let sessions = live
        .call(&["list-sessions", "-F", "#{session_name}"])
        .lines()
        .count();
    assert_eq!((sessions, indexes()), (2, 1), "it, one team, one index");
    wait_ready(&live, &lead);
}

// Call 5: the hold window still exists when the first view opens (a crash at `presented`); the next `up`, from a
// person's pane in that session (checklist 50), releases it.
#[test]
fn the_hold_window_outlives_the_first_view_on_windows() {
    let Some(live) = Live::start() else { return };
    assert_eq!(
        crash_up(&live, "presented"),
        86,
        "crashed after the views, before the release"
    );
    // Row 14.6: five of `hold`'s polls, so a release published before the crash would have ended it by now.
    std::thread::sleep(mux_agent::hold::POLL * 5);
    let commands = live.call(&["list-panes", "-a", "-F", "#{pane_start_command}"]);
    assert!(
        commands.lines().any(|c| runs(c, "hold")),
        "the hold window is still there: {commands}"
    );
    assert!(
        commands.lines().any(|c| runs(c, "attach")),
        "and the first view is open: {commands}"
    );
    let shell = person_pane(&live, &team_session(&live));
    let again = live.run_at(&shell, &proj(&live), &["up", "-Client", "claude"]);
    assert_eq!(again["ok"], true, "{again}");
    live.wait("the hold window to end", || {
        let now = live.call(&["list-panes", "-a", "-F", "#{pane_start_command}"]);
        (!now.lines().any(|c| runs(c, "hold"))).then_some(())
    });
    wait_ready(&live, &s(&again["leader"]["id"]));
}

/// Whether an rmux refusal says the pane index it resolved is not in its window: the transient a sibling pane's
/// close leaves, which a retried `send-keys` outlasts.
fn stale_pane_index(stderr: &str) -> bool {
    stderr.contains("pane index does not exist in window")
}

#[test]
fn stale_pane_index_reads_only_that_refusal() {
    assert!(stale_pane_index(
        "invalid target 'mux-agents-76c1:1.1': pane index does not exist in window\n"
    ));
    for other in [
        "",
        "can't find session: s",
        "no server running",
        "invalid target 'x'",
    ] {
        assert!(!stale_pane_index(other), "{other:?}");
    }
}

/// Whether a pane's start command runs `verb` as one of its words. rmux reports a start command of several
/// arguments as its argv, each part percent-encoded and joined by 0x1F, so it holds no space; a plain
/// command is split on spaces.
fn runs(command: &str, verb: &str) -> bool {
    if !command.contains('\u{1f}') {
        return command.split(' ').any(|w| w == verb);
    }
    command.split('\u{1f}').any(|part| {
        let b = part.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            let escaped = (b[i] == b'%' && i + 2 < b.len())
                .then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok())
                .flatten()
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            match escaped {
                Some(v) => {
                    out.push(v);
                    i += 3;
                }
                None => {
                    out.push(b[i]);
                    i += 1;
                }
            }
        }
        out == verb.as_bytes()
    })
}

/// Whether hc's `get --json` shows the shell hc 0.1.21 keeps on Windows in place of a lost program: live,
/// `<pwsh|powershell>[.exe] -NoExit -Command <hook>` (the shape `lifecycle::classify` reads as Lost).
fn lost_shell(t: &Value) -> bool {
    let Some(argv) = t["argv"].as_array() else {
        return false;
    };
    let name = argv
        .first()
        .and_then(Value::as_str)
        .and_then(|a| a.rsplit(['/', '\\']).next())
        .unwrap_or("")
        .to_ascii_lowercase();
    t["state"] == "live"
        && argv.len() == 4
        && argv[1] == "-NoExit"
        && argv[2] == "-Command"
        && ["pwsh", "pwsh.exe", "powershell", "powershell.exe"].contains(&name.as_str())
}

// (CI d14aeb2): `lose` waits until hc shows what reconcile reads as Lost, not merely "not the launcher".
#[test]
fn lost_shell_is_only_hc_keeps_powershell_live() {
    let pwsh = |state: &str, argv: Value| json!({"state": state, "argv": argv});
    let kept = json!([
        r"C:\Program Files\PowerShell\7\pwsh.exe",
        "-NoExit",
        "-Command",
        "hook"
    ]);
    assert!(lost_shell(&pwsh("live", kept.clone())));
    assert!(!lost_shell(&pwsh("finished", kept)));
    assert!(!lost_shell(&pwsh("live", json!(["pwsh.exe"]))));
    assert!(!lost_shell(&pwsh(
        "live",
        json!(["claude.exe", "--resume", "x"])
    )));
    assert!(!lost_shell(&pwsh("live", Value::Null)));
    assert!(!lost_shell(&json!({})));
}

// (CI 85d70b5): one hc holder carried every member's terminal. Killing a client while it lived let it record
// the launcher's exit (Ended, exit 1, never Lost), and the shared holder came up twice (taskkill 128 the second time).
#[test]
fn kill_order_ends_each_hold_once_before_any_client() {
    let (c1, c2, c3, hold) = ((10, Some(1)), (20, Some(2)), (30, Some(3)), (99, Some(9)));
    assert_eq!(
        private_core::kill_order(&[c1, hold, c2, hold, c3, hold]),
        [hold, c1, c2, c3]
    );
    let (h1, h2) = ((91, Some(7)), (92, Some(8)));
    assert_eq!(
        private_core::kill_order(&[c1, h1, c2, h2]),
        [h1, h2, c1, c2]
    );
}

#[test]
fn runs_reads_a_plain_and_an_rmux_encoded_start_command() {
    let encoded = "D:%5Cx%5Cmux-agent.exe\u{1f}hold\u{1f}D:%5Cs%5Cup%5Ct.release";
    assert!(runs(encoded, "hold"));
    assert!(!runs(encoded, "attach"));
    assert!(runs(
        "D:%5Cx%5Cherdr-core.exe\u{1f}attach\u{1f}t1",
        "attach"
    ));
    assert!(runs("mux-agent hold x.release", "hold"));
    assert!(!runs("cmd.exe", "hold"));
    assert!(!runs("D:%5Cholder.exe\u{1f}x", "hold"));
}

/// restore-6c Task 13: member `id`'s record.
fn record(live: &Live, id: &str) -> Value {
    member_file(live, id, "record.json")
}

/// The recorded generation (a decimal string).
fn gen_of(live: &Live, id: &str) -> u64 {
    s(&record(live, id)["generation"]).parse().unwrap()
}

/// Generation n's own client pid (`gens/<n>/client.json`), never a lookup by session (call 25).
fn gen_pid(live: &Live, id: &str, n: u64) -> u32 {
    let path = agent_dir(live, id)
        .join("gens")
        .join(n.to_string())
        .join("client.json");
    assert!(
        eventually(Duration::from_secs(150), || path.is_file()),
        "{}",
        path.display()
    );
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    u32::try_from(v["pid"].as_u64().unwrap()).unwrap()
}

/// A member file, `None` while absent or not yet whole: polling never panics (`member_file` unwraps).
fn member_opt(live: &Live, id: &str, file: &str) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(agent_dir(live, id).join(file)).ok()?).ok()
}

/// The leader spawns `name` (task, brief, `-Context brief`), then waits for ready.
fn child(live: &Live, sent: &mut HashMap<u32, usize>, leader: &str, name: &str) -> Value {
    let task = live.dir.join("task.txt").display().to_string();
    let brief = live.dir.join("brief.md");
    std::fs::write(&brief, "brief").unwrap();
    let brief = brief.display().to_string();
    let got = by(
        live,
        sent,
        leader,
        &[
            "spawn",
            "-Client",
            "claude",
            "-TaskFile",
            &task,
            "-BriefFile",
            &brief,
            "-Context",
            "brief",
            "-Name",
            name,
        ],
    );
    assert_eq!(got["ok"], true, "{got}");
    wait_ready(live, &s(&got["id"]));
    got
}

/// What a failed restore-6c assertion shows: the `list -All` reply from `pane` and every pane.
fn seen_from(live: &Live, pane: &str) -> String {
    let list = live.run_at(pane, &proj(live), &["list", "-All"]);
    let panes = live.call(&[
        "list-panes",
        "-a",
        "-F",
        "#{session_name} #{pane_id} #{pane_start_command}",
    ]);
    format!("list: {list}\npanes:\n{panes}")
}

/// Spec live 1, call 23 (fresh leg; the retry lifecycle is Unix's): `recover` in `list`, a retry's failure recorded,
/// then `-Fresh` takes a new session id, reports ready and clears recovery.
#[test]
fn a_client_rejecting_resume_needs_recovery_and_fresh_clears_it_on_windows() {
    let Some(live) = Live::start() else { return };
    let up = live.run_at(&live.root, &proj(&live), &["up", "-Client", "claude"]);
    assert_eq!(up["ok"], true, "{up}");
    let leader = s(&up["leader"]["id"]);
    wait_ready(&live, &leader);
    let pane = person_pane(&live, &s(&up["session"]));
    let mut sent = HashMap::new();
    child(&live, &mut sent, &leader, "w1");
    let stopped = by(&live, &mut sent, &leader, &["stop", "w1"]);
    assert_eq!(stopped["ok"], true, "{stopped}");
    std::fs::write(live.dir.join("resume-gone"), "").unwrap();
    let resumed = live.run_at(&pane, &proj(&live), &["resume", "w1"]);
    let y = s(&resumed["agent"]["id"]);
    assert!(!y.is_empty(), "{resumed}");
    let flagged = |live: &Live| {
        let address = record(live, &y)["hcAddress"].clone(); // the current generation's address, read each time
        live.run_at(&pane, &proj(live), &["list", "-All"])["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|r| r["hcAddress"] == address && r["needsRecovery"] == true)
    };
    assert!(
        eventually(Duration::from_secs(150), || flagged(&live)),
        "needs recovery\n{}",
        seen_from(&live, &pane)
    );
    let retried = live.run_at(&pane, &proj(&live), &["resume", "w1"]);
    assert_eq!(retried["agent"]["kind"], "retry", "{retried}");
    let n = retried["agent"]["generation"].as_u64().unwrap();
    let failed = eventually(Duration::from_secs(150), || {
        live.run_at(&pane, &proj(&live), &["list"]);
        member_opt(&live, &y, &format!("gens/{n}/outcome.json"))
            .is_some_and(|o| o["outcome"] == "failed")
    });
    assert!(
        failed,
        "the retry's failure is recorded\n{}",
        seen_from(&live, &pane)
    );
    let before = s(&record(&live, &y)["sessionId"]);
    std::fs::remove_file(live.dir.join("resume-gone")).unwrap();
    let fresh = live.run_at(&pane, &proj(&live), &["resume", "w1", "-Fresh"]);
    assert_eq!(fresh["agent"]["kind"], "fresh", "{fresh}");
    assert_ne!(s(&fresh["agent"]["sessionId"]), before, "a new session id");
    let m = fresh["agent"]["generation"].as_u64().unwrap();
    assert!(
        eventually(Duration::from_secs(150), || {
            member_opt(&live, &y, &format!("gens/{m}/ready.json")).is_some()
        }),
        "the fresh generation reports ready\n{}",
        seen_from(&live, &pane)
    );
    assert!(
        eventually(Duration::from_secs(150), || !flagged(&live)),
        "fresh clears recovery\n{}",
        seen_from(&live, &pane)
    );
}

/// Spec live 2: the leader exits; `up` resumes it as n+1 of the same id; it messages its child. The parentless
/// leader's exit is its generation's notice, recorded once (checklist 62: a field set, not an order).
#[test]
fn an_exited_leader_is_resumed_by_up_and_messages_its_child_on_windows() {
    let Some(live) = Live::start() else { return };
    let up = live.run_at(&live.root, &proj(&live), &["up", "-Client", "claude"]);
    assert_eq!(up["ok"], true, "{up}");
    let leader = s(&up["leader"]["id"]);
    wait_ready(&live, &leader);
    let pane = person_pane(&live, &s(&up["session"]));
    let mut sent = HashMap::new();
    let w1 = child(&live, &mut sent, &leader, "w1");
    let n = gen_of(&live, &leader);
    let old = gen_pid(&live, &leader, n);
    std::fs::write(live.dir.join(format!("quit.{old}")), "0").unwrap();
    let notice = format!("gens/{n}/notice.json");
    let recorded = eventually(Duration::from_secs(150), || {
        live.run_at(&pane, &proj(&live), &["list"]);
        member_opt(&live, &leader, &notice).is_some()
    });
    assert!(
        recorded,
        "the leader's notice is recorded\n{}",
        seen_from(&live, &pane)
    );
    let first = std::fs::read(agent_dir(&live, &leader).join(&notice)).unwrap();
    let marker: Value = serde_json::from_slice(&first).unwrap();
    let keys: std::collections::BTreeSet<&str> = marker
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        (keys, &marker["kind"]),
        (
            std::collections::BTreeSet::from(["at", "exitCode", "kind"]),
            &json!("exited")
        ),
        "the marker's own contents: {marker}"
    );
    let again = live.run_at(&pane, &proj(&live), &["up", "-Client", "claude"]);
    assert_eq!(
        (
            &again["created"],
            &again["leaderResume"]["resumed"]["generation"]
        ),
        (&json!(false), &json!(n + 1)),
        "{again}\n{}",
        seen_from(&live, &pane)
    );
    let now = std::fs::read(agent_dir(&live, &leader).join(&notice)).unwrap();
    assert_eq!(now, first, "recorded once");
    wait_ready(&live, &leader);
    let new = gen_pid(&live, &leader, n + 1); // the successor's own client, never the dead predecessor
    assert_ne!(new, old, "a new client");
    let body = live.dir.join("to-w1.md");
    std::fs::write(&body, "hello again").unwrap();
    let msg = by_pid(
        &live,
        &mut sent,
        new,
        &["send", "w1", "-BodyFile", body.to_str().unwrap()],
    );
    assert_eq!(msg["ok"], true, "{msg}");
    let mail = by(&live, &mut sent, &s(&w1["id"]), &["read"]);
    assert!(mail.to_string().contains("hello again"), "{mail}");
}

/// Spec live 3: stop the leader; `up` makes a new team; old members stay stopped; the old session's team is
/// retired, so a person verb there answers `moved` (D20, r6c call 34).
#[test]
fn stopping_the_leader_then_up_makes_a_new_team_on_windows() {
    let Some(live) = Live::start() else { return };
    let up = live.run_at(&live.root, &proj(&live), &["up", "-Client", "claude"]);
    assert_eq!(up["ok"], true, "{up}");
    let (leader, session) = (s(&up["leader"]["id"]), s(&up["session"]));
    wait_ready(&live, &leader);
    let pane = person_pane(&live, &session);
    let mut sent = HashMap::new();
    let w1 = s(&child(&live, &mut sent, &leader, "w1")["id"]);
    let stopped = live.run_at(&pane, &proj(&live), &["stop", "leader"]);
    assert_eq!(stopped["stopped"], true, "{stopped}");
    let next = live.run_at(&pane, &proj(&live), &["up", "-Client", "claude"]);
    assert_eq!(next["created"], true, "{next}\n{}", seen_from(&live, &pane));
    assert_ne!(next["session"], up["session"], "a new session");
    assert!(
        s(&next["retired"]).ends_with(&format!(":{session}")),
        "{next}"
    );
    for id in [&leader, &w1] {
        assert_eq!(
            member_file(&live, id, "desired.json")["desired"],
            "stopped",
            "{id}"
        );
    }
    let restored = live.run_at(&pane, &proj(&live), &["restore"]);
    assert_eq!(
        restored["check"], "moved",
        "the old session's team is retired: {restored}"
    );
    wait_ready(&live, &s(&next["leader"]["id"]));
}

// A member's view reaches the core the member runs on: the session's environment names the test's own core A, the
// caller names a second private core B by its pipe, and A runs a decoy at the address the member gets on B. The view,
// given B's pipe, shows the member's marker and never the decoy.
#[test]
fn a_view_reaches_the_core_its_member_runs_on() {
    let Some(mut live) = Live::start() else {
        return;
    };
    live.run(&["sidebar", "-Close"]);
    let other = live.dir.join("core-b");
    std::fs::create_dir(&other).unwrap();
    let path = live
        .core
        .env
        .iter()
        .find(|(k, _)| *k == "PATH")
        .map(|(_, v)| v.clone())
        .unwrap();
    let mut b =
        private_core::PrivateCore::new(private_core::PrivateCore::installed(), &other, &path);
    b.start();
    let pipe = b
        .env
        .iter()
        .find(|(k, _)| *k == "HC_SOCKET")
        .map(|(_, v)| v.to_string_lossy().into_owned())
        .unwrap();
    // Finished by the teardown after the server and its panes are gone, whether the test passes or unwinds.
    live.others.push(b);
    let decoy = private_core::run(
        live.core.command(&[
            "run",
            "--bg",
            "--json",
            "--",
            "cmd.exe",
            "/c",
            "echo DECOY-ON-A & ping -n 600 127.0.0.1 >nul",
        ]),
        &live.dir,
    )
    .unwrap();
    live.line(&live.root, &format!("set HC_SOCKET={pipe}"));
    let w = live.spawn("w1");
    assert_eq!(
        s(&w["hcAddress"]),
        s(&decoy["address"]),
        "one address on both cores"
    );
    // A terminal B runs has B's folder as its MUX_IT_DIR, so the client's record and commands are there.
    let sid = s(&w["sessionId"]);
    let pid = live.wait("B's member client", || {
        let log = std::fs::read_to_string(other.join("clients.log")).ok()?;
        log.lines().find_map(|p| {
            let r: Value = serde_json::from_str(
                &std::fs::read_to_string(other.join(format!("client.{}.json", p.trim()))).ok()?,
            )
            .ok()?;
            (r["sessionId"] == sid.as_str()).then(|| p.trim().to_string())
        })
    });
    let held = other.join(format!("cmd.{pid}.part"));
    std::fs::write(&held, "@say\tMEMBER-ON-B\n").unwrap();
    std::fs::rename(&held, other.join(format!("cmd.{pid}"))).unwrap();
    let pane = s(&w["pane"]);
    live.wait("the view shows B's member", || {
        let shown = live.screen(&pane);
        assert!(
            !shown.contains("DECOY-ON-A"),
            "the view shows A's decoy:\n{shown}"
        );
        shown.contains("MEMBER-ON-B").then_some(())
    });
    let again = live.run(&["focus", "w1"]);
    assert_eq!(
        s(&again["pane"]),
        pane,
        "a second focus keeps the view: {again}"
    );
    live.run(&["stop", "w1"]);
    live.line(&live.root, "set HC_SOCKET=");
    // B lives in a folder inside the test's own: the teardown finishes it after the server is gone, before that folder
    // is removed, and a B that may still run keeps the whole folder (`kept_core`).
    drop(live);
    assert!(
        !other.join("core-stop-failed").exists(),
        "core B stopped and swept"
    );
}
