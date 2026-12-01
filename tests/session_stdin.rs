//! The Copilot `sessionStart` hook exactly as hooks.json states it, with Copilot's JSON on stdin (report-2b K3),
//! through each shell that may run it. Outside tmux, rmux and hc no client is above the test process (the walk stops
//! at this test binary, neither a shell nor a client), so the reply echoes the session and nothing is written.
use std::io::{Read, Write};
use std::process::{Command, Stdio};

#[path = "support/bounded.rs"]
mod bounded;
#[path = "support/private_env.rs"]
mod private_env;
#[path = "support/teardown.rs"]
mod teardown;
use private_env::{fixture_dir, private_env};

use serde_json::{Value, json};

#[path = "support/pty_host.rs"]
mod pty_host;

const SID: &str = "0f11fc2f-2032-48ef-a920-4af2a8e5af50";

/// hooks.json's `sessionStart` command for `field` (`bash` or `command`), without `-Quiet` so the reply can be read.
/// An invalid manifest (a bad escape) fails here.
fn hook(field: &str) -> String {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/hooks.json")).unwrap();
    let v: Value = serde_json::from_str(&text).expect("hooks.json is valid JSON");
    let cmd = v["hooks"]["sessionStart"][0][field]
        .as_str()
        .unwrap()
        .to_string();
    assert!(cmd.ends_with(" -Stdin -Quiet"), "{cmd}");
    cmd.trim_end_matches(" -Quiet").to_string()
}

/// Runs `command` from the plugin root with `body` on stdin; the exit code, the reply, whether `live/` exists.
fn run(mut command: Command, label: &str, body: &[u8]) -> (Option<i32>, Value, bool) {
    let root = teardown::Root::make("mxr-");
    let dir = root.path().to_path_buf();
    private_env(&mut command, &dir);
    for v in [
        "TMUX",
        "RMUX",
        "TMUX_PANE",
        "HC_TERMINAL_ID",
        "SANDBOX_RUNTIME",
        // A Claude Code background job's marker: the sidebar hook would refuse `background`, not `endpoint`.
        "CLAUDE_JOB_DIR",
    ] {
        command.env_remove(v);
    }
    command
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("MUX_AGENTS_BIN", env!("CARGO_BIN_EXE_mux-agent"))
        .env("MUX_AGENTS_STATE", dir.join("state"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = bounded::start(&mut command).unwrap();
    let (mut out, mut err) = (child.stdout().unwrap(), child.stderr().unwrap());
    let readers = (
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = out.read_to_end(&mut b);
            b
        }),
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = err.read_to_end(&mut b);
            b
        }),
    );
    // A child that stops reading past its cap may close the pipe first: that write error is expected.
    let _ = child.stdin().unwrap().write_all(body);
    let status = bounded::finish(child, bounded::LIMIT).unwrap();
    let (stdout, stderr) = (readers.0.join().unwrap(), readers.1.join().unwrap());
    let text = String::from_utf8_lossy(&stdout).into_owned();
    let live = dir.join("state").join("live").exists();
    drop(root);
    let reply = serde_json::from_str(text.trim())
        .unwrap_or_else(|_| panic!("{label}: {text} {}", String::from_utf8_lossy(&stderr)));
    (status.code(), reply, live)
}

fn body() -> Vec<u8> {
    json!({"sessionId": SID, "timestamp": 1, "cwd": "/w", "source": "startup"})
        .to_string()
        .into_bytes()
}

/// (fix 1, audit 5-9 item 11) A `{sessionId, pad}` body of exactly `n` bytes.
fn sized(n: usize) -> Vec<u8> {
    let tail = r#""}"#;
    let mut b = format!(r#"{{"sessionId":"{SID}","pad":""#).into_bytes();
    b.resize(n - tail.len(), b'x');
    b.extend_from_slice(tail.as_bytes());
    assert_eq!(b.len(), n);
    b
}

fn check(label: &str, (code, reply, live): (Option<i32>, Value, bool)) {
    assert_eq!(code, Some(0), "{label}: {reply}");
    assert_eq!(
        (&reply["ok"], &reply["sessionId"]),
        (&json!(true), &json!(SID)),
        "{label}"
    );
    assert_eq!(
        (&reply["client"], &reply["seq"]),
        (&Value::Null, &Value::Null),
        "{label}: no client above the test"
    );
    assert!(!live, "{label}: nothing written");
}

fn binary() -> Command {
    let mut bin = Command::new(env!("CARGO_BIN_EXE_mux-agent"));
    private_env(&mut bin, &fixture_dir("mxit-"));
    bin.args(["report", "-Session", "-Stdin"]);
    bin
}

#[cfg(unix)]
#[test]
fn the_unix_hook_reads_its_session_from_stdin() {
    let mut sh = Command::new("sh");
    sh.arg("-c").arg(hook("bash"));
    check("sh", run(sh, "sh", &body()));
}

// Copilot runs `command` under its Windows shell (PowerShell, per the hooks reference); cmd.exe, powershell.exe,
// pwsh and the .ps1 entry each pass the JSON to the binary.
#[cfg(windows)]
#[test]
fn the_windows_hook_reads_its_session_from_stdin_through_each_shell() {
    use std::os::windows::process::CommandExt;
    let line = hook("command");
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/d", "/c"]).raw_arg(&line);
    check("cmd", run(cmd, "cmd", &body()));
    for shell in ["powershell.exe", "pwsh.exe"] {
        let mut ps = Command::new(shell);
        ps.args(["-NoProfile", "-NonInteractive", "-Command", &line]);
        check(shell, run(ps, shell, &body()));
    }
    let mut ps1 = Command::new("pwsh.exe");
    ps1.args([
        "-NoProfile",
        "-NonInteractive",
        "-File",
        r"scripts\mux-agent.ps1",
        "report",
        "-Session",
        "-Stdin",
    ]);
    check("mux-agent.ps1", run(ps1, "ps1", &body()));
}

// (fix 1, audit 5-9 item 11) Ambiguity 17: at most 64 KiB is accepted; 64 KiB + 1 and an empty body are usage.
#[test]
fn stdin_of_exactly_64_kib_is_read_and_one_byte_more_is_usage() {
    let (code, reply, _) = run(binary(), "at-cap", &sized(65_536));
    assert_eq!(
        (code, &reply["sessionId"]),
        (Some(0), &json!(SID)),
        "exactly 64 KiB: {reply}"
    );
    for (label, input) in [("over-cap", sized(65_537)), ("empty", Vec::new())] {
        let (code, reply, live) = run(binary(), label, &input);
        assert_eq!(
            (code, &reply["check"]),
            (Some(2), &json!("usage")),
            "{label}"
        );
        assert!(!live, "{label}");
    }
}

// (fix 1, audit 5-9 item 12) The production `IsTerminal` branch on a real terminal: a pty's slave as stdin is refused at
// once (usage), never read. Windows: CI has no console to give a child; the manual check is in Step 4.
#[cfg(unix)]
#[test]
fn a_terminal_stdin_is_refused_without_reading() {
    use std::os::fd::FromRawFd;
    let (mut master, mut slave) = (0, 0);
    // SAFETY: two valid out pointers; the name, termios and window size are not asked for.
    let made = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(made, 0, "openpty");
    // SAFETY: openpty returned these descriptors and nothing else owns them.
    let (master, slave) = unsafe {
        (
            std::fs::File::from_raw_fd(master),
            std::fs::File::from_raw_fd(slave),
        )
    };
    let root = teardown::Root::make("mxr-");
    let dir = root.path().to_path_buf();
    let child = bounded::start(
        binary()
            .env("MUX_AGENTS_STATE", dir.join("state"))
            .env_remove("TMUX")
            .env_remove("RMUX")
            .env_remove("HC_TERMINAL_ID")
            .stdin(Stdio::from(slave))
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    )
    .unwrap();
    let status = bounded::finish(child, std::time::Duration::from_secs(10))
        .unwrap_or_else(|e| panic!("blocked reading a terminal stdin: {e}"));
    drop(master);
    assert_eq!(status.code(), Some(2), "a terminal stdin is usage");
    assert!(!dir.join("state").join("live").exists());
    drop(root);
}

// The second `sessionStart` hook runs the side bar by default from the same JSON. Outside tmux and rmux the caller
// resolves to no pane and the verb refuses `endpoint` (nothing opened); a `compact` start is skipped before any lookup.
#[cfg(unix)]
#[test]
fn the_unix_sidebar_hook_reads_its_source_from_stdin() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/hooks.json")).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    let cmd = v["hooks"]["sessionStart"][1]["bash"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(cmd, "sh scripts/mux-agent sidebar -Auto -Stdin -Quiet");
    let line = cmd.trim_end_matches(" -Quiet").to_string();
    let compact = json!({"sessionId": SID, "source": "compact"}).to_string();
    let mut sh = Command::new("sh");
    sh.arg("-c").arg(&line);
    let (code, reply, _) = run(sh, "sidebar-compact", compact.as_bytes());
    // Run from a Claude Code background session, the start refuses `background` before it skips its source.
    let want = match pty_host::below_pty_host() {
        true => (Some(1), json!(null), json!("background")),
        false => (Some(0), json!("source"), json!(null)),
    };
    assert_eq!(
        (code, reply["skipped"].clone(), reply["check"].clone()),
        want,
        "{reply}"
    );
    let mut sh = Command::new("sh");
    sh.arg("-c").arg(&line);
    let (code, reply, _) = run(sh, "sidebar-startup", &body());
    // Run from a Claude Code background session, the same verb refuses `background`: right there too, compared as is.
    let want = match pty_host::below_pty_host() {
        true => json!("background"),
        false => json!("endpoint"),
    };
    assert_eq!((code, &reply["check"]), (Some(1), &want), "{reply}");
    // As Copilot runs it: quiet, and success whatever happens.
    let mut sh = Command::new("sh");
    sh.arg("-c").arg(&cmd);
    let root = teardown::Root::make("mxr-");
    private_env(&mut sh, root.path());
    let out = bounded::output(
        sh.current_dir(env!("CARGO_MANIFEST_DIR"))
            .env("MUX_AGENTS_BIN", env!("CARGO_BIN_EXE_mux-agent"))
            .env("MUX_AGENTS_STATE", root.join("state"))
            .env_remove("TMUX")
            .env_remove("RMUX")
            .env_remove("HC_TERMINAL_ID"),
        bounded::LIMIT,
    )
    .unwrap();
    drop(root);
    assert_eq!((out.status.code(), out.stdout.len()), (Some(0), 0));
}
