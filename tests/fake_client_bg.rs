#![cfg(feature = "live")]
//! The fake client runs a background line beside its loop (live harness support).
use std::time::{Duration, Instant};

#[path = "support/bounded.rs"]
mod bounded;
#[path = "support/teardown.rs"]
mod teardown;

fn wait_for(p: &std::path::Path) {
    let end = Instant::now() + Duration::from_secs(20);
    while !p.exists() {
        assert!(Instant::now() < end, "{}", p.display());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn the_fake_client_runs_a_bg_line_without_blocking() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("fake-bg-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_fake-client"))
        .env("MUX_IT_DIR", &dir)
        .stdin(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let cmd = dir.join(format!("cmd.{pid}"));
    std::fs::write(&cmd, "@bg @sleep\t5000\n").unwrap();
    wait_for(&dir.join(format!("cmd.{pid}.taken.1")));
    std::fs::write(&cmd, "@sleep\t1\n").unwrap();
    wait_for(&dir.join(format!("reply.{pid}.2.json")));
    let still = !dir.join(format!("reply.{pid}.1.json")).exists();
    if still {
        wait_for(&dir.join(format!("reply.{pid}.1.json")));
    }
    // Stop the client and remove its folder before asserting, so a failure leaves nothing running.
    std::fs::write(dir.join(format!("quit.{pid}")), "0").unwrap();
    child.wait().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(still, "the background line is still running");
}

// O5: with `<MUX_IT_DIR>/resume-gone`, `--resume <id>` prints the client's own message (by its file stem, so
// `claude.exe` on Windows) and exits 1 before it records itself. Bounded: a client that never exits fails in 20 s.
#[test]
fn a_resume_of_a_gone_conversation_exits_1_with_the_clients_message() {
    let id = "7d1c0e5a-9b1f-4d0e-8f7a-3c2b1a0e9d8c";
    for (name, want) in [
        (
            "claude",
            format!("No conversation found with session ID: {id}"),
        ),
        (
            "copilot",
            format!("Error: No session, task, or name matched '{id}'."),
        ),
    ] {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("fake-gone-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let exe = dir
            .join("bin")
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        std::fs::copy(env!("CARGO_BIN_EXE_fake-client"), &exe).unwrap();
        std::fs::write(dir.join("resume-gone"), "").unwrap();
        let mut child = start(&exe, &dir, id);
        let end = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(s) = child.try_wait().unwrap() {
                break s;
            }
            if Instant::now() > end {
                child.kill().unwrap();
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&dir);
                panic!("{name}: a resume of a gone conversation never exited");
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let mut err = String::new();
        std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err).unwrap();
        let recorded = std::fs::read_dir(&dir).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("client.")
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            (status.code(), err.trim(), recorded),
            (Some(1), want.as_str(), false),
            "{name}"
        );
    }
}

/// Starts the copy; a copy just written can be refused "text file busy" on Linux: retried 20 ms apart.
fn start(exe: &std::path::Path, dir: &std::path::Path, id: &str) -> std::process::Child {
    for _ in 0..50 {
        let spawned = std::process::Command::new(exe)
            .args(["--resume", id])
            .env("MUX_IT_DIR", dir)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn();
        match spawned {
            Err(e) if e.raw_os_error() == Some(26) => std::thread::sleep(Duration::from_millis(20)),
            other => return other.unwrap(),
        }
    }
    panic!("{} stayed busy", exe.display());
}

// A fake client in a fresh folder with piped stdin; `raw` writes the `raw-input` marker first.
fn piped(name: &str, raw: bool) -> (std::path::PathBuf, std::process::Child) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("fake-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    if raw {
        std::fs::write(dir.join("raw-input"), "").unwrap();
    }
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_fake-client"))
        .env("MUX_IT_DIR", &dir)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    (dir, child)
}

// The bytes of `path` once they equal `want`, or what it holds after 20 s.
fn settled(path: &std::path::Path, want: &[u8]) -> Vec<u8> {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let got = std::fs::read(path).unwrap_or_default();
        if got == want || Instant::now() > end {
            return got;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// Stops the client and removes its folder, so a failure leaves nothing running.
fn stop(dir: &std::path::Path, mut child: std::process::Child) {
    std::fs::write(dir.join(format!("quit.{}", child.id())), "0").unwrap();
    child.wait().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

// PM call 10: with `raw-input`, a key sent without Enter is recorded as the byte received.
#[test]
fn the_fake_client_records_raw_input_bytes() {
    use std::io::Write;
    let (dir, mut child) = piped("raw", true);
    let pid = child.id();
    let stdin = child.stdin.as_mut().unwrap();
    stdin.write_all(b"x").unwrap();
    stdin.flush().unwrap();
    let got = settled(&dir.join(format!("input.{pid}.raw")), b"x");
    stop(&dir, child);
    assert_eq!(got, b"x", "the byte, with no Enter");
}

// Checklist 11 (F6): without the marker the line log is as before, an unterminated last line included at EOF, and no
// raw log is kept.
#[test]
fn line_mode_records_an_unterminated_last_line_at_eof() {
    use std::io::Write;
    let (dir, mut child) = piped("line", false);
    let pid = child.id();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"one\r\ntail-without-newline")
        .unwrap();
    let got = settled(
        &dir.join(format!("input.{pid}.log")),
        b"one\ntail-without-newline\n",
    );
    let raw = dir.join(format!("input.{pid}.raw")).exists();
    stop(&dir, child);
    assert_eq!(String::from_utf8_lossy(&got), "one\ntail-without-newline\n");
    assert!(!raw, "no raw log without the marker");
}

// Checklist 11 (F6): with the marker the line log is kept beside the raw bytes, an unterminated last line included.
#[test]
fn raw_mode_keeps_its_line_log() {
    use std::io::Write;
    let (dir, mut child) = piped("both", true);
    let pid = child.id();
    child.stdin.take().unwrap().write_all(b"a\nb").unwrap();
    let lines = settled(&dir.join(format!("input.{pid}.log")), b"a\nb\n");
    let raw = settled(&dir.join(format!("input.{pid}.raw")), b"a\nb");
    stop(&dir, child);
    assert_eq!(
        (lines.as_slice(), raw.as_slice()),
        (&b"a\nb\n"[..], &b"a\nb"[..])
    );
}

/// The fake client keeps its first argv per session; a resume start recalls it (6b ambiguity 15).
#[test]
fn a_resumed_client_recalls_its_first_conversation() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("fake-conv-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("quit"), "").unwrap(); // leave at once
    let sid = "3e33fc2f-2032-48ef-a920-4af2a8e5af53";
    let start = |args: &[&str]| -> serde_json::Value {
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_fake-client"));
        // The startup report runs no real mux-agent: its entry does not exist.
        c.args(args)
            .env("MUX_IT_DIR", &dir)
            .env("MUX_IT_ENTRY", dir.join("no-entry"));
        let out = bounded::output(&mut c, bounded::LIMIT).unwrap();
        assert!(out.status.success(), "{out:?}");
        let log = std::fs::read_to_string(dir.join("clients.log")).unwrap();
        let pid = log.lines().last().unwrap().trim().to_string();
        let record = std::fs::read_to_string(dir.join(format!("client.{pid}.json"))).unwrap();
        serde_json::from_str(&record).unwrap()
    };
    let first = start(&["--session-id", sid, "say MARKER-7"]);
    start(&["--session-id", sid, "say OTHER"]); // a second first-start never replaces the stored conversation
    let again = start(&["--resume", sid]);
    let unknown = start(&["--resume", "4e44fc2f-2032-48ef-a920-4af2a8e5af54"]);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(first["recalled"], serde_json::Value::Null);
    assert_eq!(
        again["recalled"],
        serde_json::json!(["--session-id", sid, "say MARKER-7"])
    );
    assert_eq!(
        unknown["recalled"],
        serde_json::Value::Null,
        "an unknown conversation recalls nothing"
    );
}

// The `@detach` child is never signalled by a fixture (nothing may signal a process it did not spawn), so it ends on its
// own: as soon as the fixture's `quit` file appears, and at its own bound at the latest.
#[cfg(unix)]
#[test]
fn a_detached_child_ends_by_itself_with_the_quit_file() {
    let root = teardown::Root::make("mxh-");
    let child = bounded::start(
        std::process::Command::new(env!("CARGO_BIN_EXE_fake-client"))
            .env("MUX_IT_DIR", root.path())
            .stdin(std::process::Stdio::null()),
    )
    .unwrap();
    let pid = child.id();
    std::fs::write(root.join(format!("cmd.{pid}")), "@detach\n").unwrap();
    let reply = root.join(format!("reply.{pid}.1.json"));
    wait_for(&reply);
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&reply).unwrap()).unwrap();
    let detached = v["pid"].as_u64().expect("the detached pid") as u32;
    let host = mux_agent::proc::host();
    assert!(host.row(detached).is_some(), "the detached child is not running");
    std::fs::write(root.join("quit"), "").unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while host.row(detached).is_some_and(|r| !host.ended(&r)) {
        assert!(Instant::now() < end, "the detached child {detached} outlived the quit file");
        std::thread::sleep(Duration::from_millis(50));
    }
    bounded::finish(child, bounded::LIMIT).expect("the client ends with the quit file");
    assert_eq!(root.release(), teardown::Verdict::Gone);
}
