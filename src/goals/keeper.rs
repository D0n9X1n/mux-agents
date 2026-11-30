//! The goal keeper (R11, as the parent bounded it): one per core by lock; it follows its core's events and nudges
//! idle agents toward their goals. It never starts a core: it reaches the core only by a raw connect to its socket
//! (a stopped core refuses it and starts nothing, measured), never through `hc server status|start|events`, which
//! start one. It ends when no goals remain and when its core is gone.

/// The variable that sets the idle time before a nudge, in milliseconds (default `nudge::IDLE_MS`, 5 minutes). `goal`
/// passes its own value to the keeper it starts.
pub const IDLE_VAR: &str = "MUX_AGENTS_GOAL_IDLE_MS";

/// `mux-agent goal-keeper <canonical core id>`: the keeper of that core, under its one-keeper lock (`lock_key`). A
/// keeper that finds the lock held exits 0 at once, asking the core nothing. Its exit code: 0 when it ended (no goals,
/// another core, or its core gone for the grace), 2 for arguments that are not `goal-keeper <canonical id>`, 1 when
/// its core's endpoint is unknown or the lock cannot be taken.
pub fn main(ctx: &crate::ctx::Ctx, args: &[String]) -> u8 {
    let Some(core) = crate::goals::start::args(args) else {
        return 2;
    };
    let idle = idle_ms(&ctx.env);
    let Ok(endpoint) = crate::hc::endpoint(ctx) else {
        return 1;
    };
    let key = crate::goals::keeper_spec::lock_key(core);
    let ran = crate::agents::try_lock(ctx, &key, || {
        let link = crate::goals::link::Link::new(endpoint);
        let mut host = crate::goals::host::Real::new(ctx, core, link);
        Ok(crate::goals::driver::Driver::new(core, idle).run(&mut host))
    });
    match ran {
        // Ended, or another keeper holds the lock.
        Ok(_) => 0,
        Err(_) => 1,
    }
}

/// The idle time before a nudge: `MUX_AGENTS_GOAL_IDLE_MS` when it is a positive number of milliseconds, else
/// `nudge::IDLE_MS` (5 minutes).
pub fn idle_ms(env: &crate::ctx::Env) -> u64 {
    env.get(IDLE_VAR)
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .unwrap_or(crate::goals::nudge::IDLE_MS)
}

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
    hello_with(socket, timeout, &mut connect_within)
}

/// One non-blocking connect to `socket`, waited on with poll for at most `wait`: a core whose accept queue is full
/// never holds the caller past its deadline. A connect the kernel answers would-block at once (Linux, a full queue)
/// is `WouldBlock`, for `hello_with` to try again. The stream is blocking again when returned.
#[cfg(unix)]
fn connect_within(
    socket: &std::path::Path,
    wait: std::time::Duration,
) -> std::io::Result<std::os::unix::net::UnixStream> {
    use std::io::{Error, ErrorKind};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: a zeroed sockaddr_un is a valid value.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let path = socket.as_os_str().as_bytes();
    if path.is_empty() || path.contains(&0) || path.len() >= addr.sun_path.len() {
        return Err(ErrorKind::InvalidInput.into());
    }
    for (to, from) in addr.sun_path.iter_mut().zip(path) {
        *to = *from as libc::c_char;
    }
    // SAFETY: plain socket creation; a failure is -1.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: a fresh descriptor nothing else owns; dropping it closes it on every path below.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: fcntl on a live descriptor.
    let set = unsafe {
        libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) == 0
            && libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) == 0
    };
    if !set {
        return Err(Error::last_os_error());
    }
    // SAFETY: `addr` is a valid sockaddr_un of the size given.
    let connected = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&raw const addr).cast(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if connected != 0 {
        let e = Error::last_os_error();
        if e.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(e);
        }
        let mut item = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        let ms = wait.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        // SAFETY: one live pollfd.
        match unsafe { libc::poll(&mut item, 1, ms) } {
            0 => return Err(ErrorKind::TimedOut.into()),
            n if n < 0 => return Err(Error::last_os_error()),
            _ => {}
        }
        let mut err: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: SO_ERROR into a c_int of the length given.
        let got = unsafe {
            libc::getsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&raw mut err).cast(),
                &mut len,
            )
        };
        if got != 0 {
            return Err(Error::last_os_error());
        }
        if err != 0 {
            return Err(Error::from_raw_os_error(err));
        }
    }
    let stream = std::os::unix::net::UnixStream::from(fd);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

/// `hello` with its connect attempt given: `attempt(socket, wait)` makes one connect, waiting at most `wait`. A
/// would-block is tried again, briefly apart, until the deadline.
#[cfg(unix)]
fn hello_with(
    socket: &std::path::Path,
    timeout: std::time::Duration,
    attempt: &mut dyn FnMut(
        &std::path::Path,
        std::time::Duration,
    ) -> std::io::Result<std::os::unix::net::UnixStream>,
) -> Option<String> {
    use std::io::Write;
    let deadline = std::time::Instant::now() + timeout;
    let left = || {
        deadline
            .checked_duration_since(std::time::Instant::now())
            .filter(|d| !d.is_zero())
    };
    let mut stream = loop {
        match attempt(socket, left()?) {
            Ok(stream) => break stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(left()?.min(std::time::Duration::from_millis(20)));
            }
            Err(_) => return None,
        }
    };
    // No time left gives up: `set_write_timeout(None)` would turn the timeout off, not end it.
    stream.set_write_timeout(Some(left()?)).ok()?;
    stream
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\",\"params\":{}}\n")
        .ok()?;
    // One reply line, read against the same deadline by the raw client's bounded reader (a poll, so a core that
    // answered and closed at once is still read).
    let line = crate::goals::rpc::read_line(&mut stream, &mut Vec::new(), deadline).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&line).ok()?;
    // The response to this request: JSON-RPC 2.0, id 1, a result and no error (a reply with both, or with
    // neither, is no hello).
    if v["jsonrpc"] != "2.0"
        || v["id"] != 1
        || v.get("error").is_some()
        || v.get("result").is_none()
    {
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

    // The idle time before a nudge is 5 minutes unless MUX_AGENTS_GOAL_IDLE_MS sets it; a value that is not a positive
    // number of milliseconds keeps the default.
    #[test]
    fn the_idle_time_is_five_minutes_unless_set() {
        use crate::ctx::Env;
        assert_eq!(idle_ms(&Env::default()), 5 * 60 * 1000);
        assert_eq!(idle_ms(&Env::from_pairs([(IDLE_VAR, "2000")])), 2000);
        for bad in ["", "0", "-5", "5m", "1e3"] {
            assert_eq!(
                idle_ms(&Env::from_pairs([(IDLE_VAR, bad)])),
                300_000,
                "{bad:?}"
            );
        }
    }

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
        // Removed when the test ends, a failed assert's included.
        let tmp = crate::testing::TempDir::new();
        let dir = tmp.path().to_path_buf();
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
    }

    // A reply that is not the response to this hello (another id, not JSON-RPC 2.0) is no hello; a stalled endpoint
    // is given up at the deadline, however it trickles.
    #[cfg(unix)]
    #[test]
    fn hello_takes_only_its_own_reply_within_its_deadline() {
        use std::io::Write;
        // Removed when the test ends, a failed assert's included.
        let tmp = crate::testing::TempDir::new();
        let dir = tmp.path().to_path_buf();
        for reply in [
            &b"{\"id\":7,\"jsonrpc\":\"2.0\",\"result\":{\"core\":{\"id\":\"core-a\"}}}\n"[..],
            b"{\"id\":1,\"result\":{\"core\":{\"id\":\"core-a\"}}}\n",
            // An error beside a result is an error reply, never a hello; so is a reply with neither.
            b"{\"id\":1,\"jsonrpc\":\"2.0\",\"error\":{\"code\":-32601,\"message\":\"x\"},\"result\":{\"core\":{\"id\":\"core-a\"}}}\n",
            b"{\"id\":1,\"jsonrpc\":\"2.0\",\"error\":null,\"result\":{\"core\":{\"id\":\"core-a\"}}}\n",
            b"{\"id\":1,\"jsonrpc\":\"2.0\"}\n",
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
    }

    // A core whose accept queue is full and which never accepts: the connect itself is bounded by the deadline. A
    // listener with a backlog of 0 is filled by connects that are never accepted; then hello gives up at its deadline.
    // (Linux blocks a connect to a full queue; macOS refuses it at once. Either way hello answers None in time.)
    #[cfg(unix)]
    #[test]
    fn hello_gives_up_on_a_full_accept_queue_at_its_deadline() {
        use std::os::fd::AsRawFd;
        // Removed when the test ends, a failed assert's included.
        let tmp = crate::testing::TempDir::new();
        let dir = tmp.path().to_path_buf();
        let sock = dir.join("full.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        // SAFETY: a live listening socket; listen may be called again to change its backlog.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        // Fill the queue with connects that are never accepted, until one is refused or would block.
        let mut queued = Vec::new();
        while queued.len() < 512 {
            match connect_within(&sock, std::time::Duration::from_millis(50)) {
                Ok(stream) => queued.push(stream),
                Err(_) => break,
            }
        }
        assert!(!queued.is_empty(), "no connect was queued");
        let (tx, rx) = std::sync::mpsc::channel();
        let at = sock.clone();
        let started = std::time::Instant::now();
        // On a thread, so a hello that blocks past its deadline fails this test instead of hanging it.
        std::thread::spawn(move || {
            let _ = tx.send(hello(&at, std::time::Duration::from_secs(1)));
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(got, Ok(None), "hello did not answer within 5 s");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(1800),
            "{:?}",
            started.elapsed()
        );
        drop(queued);
        drop(listener);
    }

    // A connect that finishes only as the deadline passes: no time is left to write in, so hello gives up and writes
    // nothing (a write timeout of None would turn the timeout off and block on a stalled core).
    #[cfg(unix)]
    #[test]
    fn hello_connected_after_its_deadline_writes_nothing() {
        use std::io::Read;
        let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        // The read below is bounded (set while both ends are open: macOS refuses it once the peer has closed).
        theirs
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let mut ours = Some(ours);
        let got = hello_with(
            std::path::Path::new("unused.sock"),
            std::time::Duration::from_millis(20),
            &mut |_, _| {
                std::thread::sleep(std::time::Duration::from_millis(60));
                Ok(ours.take().unwrap())
            },
        );
        assert_eq!(got, None);
        // Our end is closed whether or not the connect ran (a test descheduled past the deadline never makes it).
        drop(ours);
        let mut written = Vec::new();
        theirs.read_to_end(&mut written).unwrap();
        assert!(
            written.is_empty(),
            "hello wrote after its deadline: {:?}",
            String::from_utf8_lossy(&written)
        );
    }

    // A connect that would block (a full accept queue, as Linux answers a non-blocking connect) is tried again until
    // the deadline: a queue that drains in time still gets its hello; one that never does is given up at the deadline.
    #[cfg(unix)]
    #[test]
    fn hello_retries_a_connect_that_would_block_until_its_deadline() {
        use std::io::Write;
        let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        theirs
            .write_all(
                b"{\"id\":1,\"jsonrpc\":\"2.0\",\"result\":{\"core\":{\"id\":\"core-a\"}}}\n",
            )
            .unwrap();
        let mut ours = Some(ours);
        let mut tries = 0;
        let got = hello_with(
            std::path::Path::new("unused.sock"),
            std::time::Duration::from_secs(2),
            &mut |_, _| {
                tries += 1;
                if tries < 3 {
                    Err(std::io::ErrorKind::WouldBlock.into())
                } else {
                    Ok(ours.take().unwrap())
                }
            },
        );
        assert_eq!((got.as_deref(), tries), (Some("core-a"), 3));
        let started = std::time::Instant::now();
        let mut tries = 0;
        let got = hello_with(
            std::path::Path::new("unused.sock"),
            std::time::Duration::from_secs(1),
            &mut |_, _| {
                tries += 1;
                Err(std::io::ErrorKind::WouldBlock.into())
            },
        );
        let took = started.elapsed();
        assert_eq!(got, None);
        assert!(tries > 1, "never tried again");
        assert!(
            took >= std::time::Duration::from_millis(900)
                && took < std::time::Duration::from_millis(1800),
            "{took:?}"
        );
    }
}
