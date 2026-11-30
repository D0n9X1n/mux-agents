//! The goal keeper (R11, as the parent bounded it): one per core by lock; it follows its core's events and nudges
//! idle agents toward their goals. It never starts a core: it reaches the core only by a raw connect to its socket
//! (a stopped core refuses it and starts nothing, measured), never through `hc server status|start|events`, which
//! start one. It ends when no goals remain and when its core is gone.

/// How the keeper may reach its core: the argv of every hc CLI call it makes. None may start a core.
pub fn starts_a_core(argv: &[&str]) -> bool {
    // Measured (hc 0.1.22): `server start`, `server status` and `events` start a core when none runs; `run` starts
    // a terminal in one. Only calls on a terminal of a running core (`send`, `get`, `read`) are safe.
    !matches!(argv.first(), Some(&("send" | "get" | "read")))
}

/// Whether the keeper keeps running: goals remain and its core answers (or answered within the grace).
pub fn keeps_running(goals_left: bool, core_answers: bool, down_ms: u64, grace_ms: u64) -> bool {
    goals_left && (core_answers || down_ms < grace_ms)
}

/// The socket of the core named `session` (`HC_SESSION`; `default` when unset), as hc places it (measured, hc 0.1.22,
/// macOS): `$XDG_RUNTIME_DIR/herdr-core/<s>.sock`, else `$HOME/.local/state/herdr-core/<s>/<s>.sock`. `HC_SOCKET`,
/// when set, is used as it is.
pub fn socket_path(env: &crate::ctx::Env, session: Option<&str>) -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    if let Some(socket) = env.get("HC_SOCKET").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(socket));
    }
    let s = session.unwrap_or("default");
    if let Some(run) = env.get("XDG_RUNTIME_DIR").filter(|r| !r.is_empty()) {
        return Some(
            PathBuf::from(run)
                .join("herdr-core")
                .join(format!("{s}.sock")),
        );
    }
    let home = env.get("HOME").filter(|h| !h.is_empty())?;
    Some(
        PathBuf::from(home)
            .join(".local/state/herdr-core")
            .join(s)
            .join(format!("{s}.sock")),
    )
}

/// The core id at `socket` by one raw `hello` (newline JSON-RPC), never through the hc CLI: a stopped core refuses
/// the connect and nothing starts. None when it does not answer.
#[cfg(unix)]
pub fn hello(socket: &std::path::Path, timeout: std::time::Duration) -> Option<String> {
    use std::io::{Read, Write};
    let deadline = std::time::Instant::now() + timeout;
    let left = || {
        deadline
            .checked_duration_since(std::time::Instant::now())
            .filter(|d| !d.is_zero())
    };
    let mut stream = std::os::unix::net::UnixStream::connect(socket).ok()?;
    stream.set_write_timeout(left()).ok()?;
    stream
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\",\"params\":{}}\n")
        .ok()?;
    // One reply line, read against one deadline (each read waits only what is left), bounded in size.
    let mut line = Vec::new();
    let mut buf = [0u8; 4096];
    while !line.contains(&b'\n') {
        stream.set_read_timeout(Some(left()?)).ok()?;
        let n = stream.read(&mut buf).ok()?;
        if n == 0 || line.len() + n > 64 * 1024 {
            return None;
        }
        line.extend_from_slice(&buf[..n]);
    }
    let end = line.iter().position(|&b| b == b'\n')?;
    let v: serde_json::Value = serde_json::from_slice(&line[..end]).ok()?;
    // The response to this request: JSON-RPC 2.0, id 1, a result.
    if v["jsonrpc"] != "2.0" || v["id"] != 1 {
        return None;
    }
    v["result"]["core"]["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_the_keeper_runs_may_start_a_core() {
        for argv in [
            &["server", "start"][..],
            &["server", "status", "--json"],
            &["events", "--json"],
            &["run", "--", "x"],
        ] {
            assert!(starts_a_core(argv), "{argv:?} may start a core");
        }
        for argv in [
            &["send", "t1", "/goal x", "--json"][..],
            &["get", "t1", "--json"],
        ] {
            assert!(!starts_a_core(argv), "{argv:?}");
        }
    }

    #[test]
    fn the_keeper_ends_with_its_goals_or_its_core() {
        assert!(keeps_running(true, true, 0, 30_000));
        assert!(
            !keeps_running(false, true, 0, 30_000),
            "no goals left: it ends"
        );
        assert!(
            keeps_running(true, false, 10_000, 30_000),
            "the core is down: it waits, it starts nothing"
        );
        assert!(
            !keeps_running(true, false, 30_000, 30_000),
            "the core is gone: it ends"
        );
    }

    #[test]
    fn the_socket_is_where_hc_puts_it() {
        use crate::ctx::Env;
        let p = |pairs: &[(&str, &str)], s: Option<&str>| {
            socket_path(&Env::from_pairs(pairs.iter().copied()), s)
        };
        assert_eq!(
            p(&[("XDG_RUNTIME_DIR", "/run/u"), ("HOME", "/h")], None).unwrap(),
            std::path::PathBuf::from("/run/u/herdr-core/default.sock")
        );
        assert_eq!(
            p(&[("XDG_RUNTIME_DIR", "/run/u")], Some("sw-0123abcd")).unwrap(),
            std::path::PathBuf::from("/run/u/herdr-core/sw-0123abcd.sock")
        );
        assert_eq!(
            p(&[("HOME", "/h")], Some("eng")).unwrap(),
            std::path::PathBuf::from("/h/.local/state/herdr-core/eng/eng.sock")
        );
        assert_eq!(
            p(
                &[("HC_SOCKET", "/x/h.sock"), ("XDG_RUNTIME_DIR", "/run/u")],
                None
            )
            .unwrap(),
            std::path::PathBuf::from("/x/h.sock")
        );
        assert_eq!(p(&[], None), None);
    }

    #[cfg(unix)]
    #[test]
    fn hello_reads_the_core_id_and_a_stopped_core_answers_nothing() {
        use std::io::{BufRead, Write};
        let dir = std::env::temp_dir().join(format!("mxk-{}", crate::util::hex_id().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("c.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert!(line.contains("\"hello\""), "{line}");
            let mut w = stream;
            w.write_all(
                b"{\"id\":1,\"jsonrpc\":\"2.0\",\"result\":{\"core\":{\"id\":\"core-a\"}}}\n",
            )
            .unwrap();
        });
        assert_eq!(
            hello(&sock, std::time::Duration::from_secs(3)).as_deref(),
            Some("core-a")
        );
        server.join().unwrap();
        std::fs::remove_file(&sock).unwrap();
        assert_eq!(
            hello(&sock, std::time::Duration::from_secs(1)),
            None,
            "a stopped core answers nothing"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // A reply that is not the response to this hello (another id, not JSON-RPC 2.0) is no hello; a stalled endpoint
    // is given up at the deadline, however it trickles.
    #[cfg(unix)]
    #[test]
    fn hello_takes_only_its_own_reply_within_its_deadline() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("mxk-{}", crate::util::hex_id().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        for reply in [
            &b"{\"id\":7,\"jsonrpc\":\"2.0\",\"result\":{\"core\":{\"id\":\"core-a\"}}}\n"[..],
            b"{\"id\":1,\"result\":{\"core\":{\"id\":\"core-a\"}}}\n",
        ] {
            let sock = dir.join("c.sock");
            let _ = std::fs::remove_file(&sock);
            let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
            let reply = reply.to_vec();
            let t = std::thread::spawn(move || {
                let (mut s, _) = listener.accept().unwrap();
                let _ = s.write_all(&reply);
            });
            assert_eq!(hello(&sock, std::time::Duration::from_secs(2)), None);
            t.join().unwrap();
        }
        // A byte every 300 ms, never a line: given up at the 1 s deadline, not after.
        let sock = dir.join("slow.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let _t = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            for _ in 0..20 {
                if s.write_all(b" ").is_err() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
        });
        let started = std::time::Instant::now();
        assert_eq!(hello(&sock, std::time::Duration::from_secs(1)), None);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(1800),
            "{:?}",
            started.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
