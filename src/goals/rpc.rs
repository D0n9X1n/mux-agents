//! The keeper's raw hc client (R11 keeper): newline JSON-RPC 2.0 on the core's own endpoint, never the hc CLI (every
//! hc verb may start a core; measured). A stopped core refuses the connect and nothing starts. Every call has one
//! deadline that bounds the connect, the write and the read; a reply line is bounded in size.

use std::io::Read;
use std::time::{Duration, Instant};

use serde_json::Value;

/// The longest reply line read.
pub const LINE_MAX: usize = 1024 * 1024;

/// Why a call has no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failed {
    /// Nothing listens there (no socket, a refused connect): the core is down.
    Down,
    /// The deadline passed.
    TimedOut,
    /// The endpoint answered something that is not this request's response.
    Bad(&'static str),
}

/// The response to request `id` in `line`: its `result`, or `Bad` for anything else (another id, no version, an
/// error, both a result and an error, or neither).
pub fn response(line: &[u8], id: u64) -> Result<Value, Failed> {
    let v: Value = serde_json::from_slice(line).map_err(|_| Failed::Bad("not JSON"))?;
    if v["jsonrpc"] != "2.0" || v["id"] != id {
        return Err(Failed::Bad("not this request's response"));
    }
    match (v.get("result"), v.get("error")) {
        (Some(r), None) => Ok(r.clone()),
        (_, Some(_)) => Err(Failed::Bad("an error")),
        (None, None) => Err(Failed::Bad("no result")),
    }
}

/// A notification line from a subscription: `event` (with its params) or `heartbeat`; None for anything else.
#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    Event(Value),
    Heartbeat(u64),
    /// The subscriber fell behind: a fresh snapshot follows.
    Missed,
}

pub fn note(line: &[u8]) -> Option<Note> {
    let v: Value = serde_json::from_slice(line).ok()?;
    if v["jsonrpc"] != "2.0" || v.get("id").is_some() {
        return None;
    }
    match v["method"].as_str()? {
        "event" => Some(Note::Event(v["params"].clone())),
        "heartbeat" => v["params"]["seq"].as_u64().map(Note::Heartbeat),
        "missed" => Some(Note::Missed),
        _ => None,
    }
}

/// Reads one line from `stream` before `deadline`, at most `LINE_MAX` bytes. `pending` keeps bytes read past the
/// line for the next call.
pub fn read_line<S: Read + Timed>(
    stream: &mut S,
    pending: &mut Vec<u8>,
    deadline: Instant,
) -> Result<Vec<u8>, Failed> {
    let mut buf = [0u8; 8192];
    loop {
        if let Some(end) = pending.iter().position(|&b| b == b'\n') {
            let line = pending[..end].to_vec();
            pending.drain(..=end);
            return Ok(line);
        }
        if pending.len() > LINE_MAX {
            return Err(Failed::Bad("a reply line too long"));
        }
        let left = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(Failed::TimedOut)?;
        stream.read_within(left).map_err(|_| Failed::TimedOut)?;
        match stream.read(&mut buf) {
            Ok(0) => return Err(Failed::Down),
            Ok(n) => pending.extend_from_slice(&buf[..n]),
            Err(e) if is_timeout(&e) => return Err(Failed::TimedOut),
            Err(_) => return Err(Failed::Down),
        }
    }
}

fn is_timeout(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

/// A stream whose next read waits at most a given time.
pub trait Timed {
    fn read_within(&mut self, d: Duration) -> std::io::Result<()>;
}

#[cfg(unix)]
impl Timed for std::os::unix::net::UnixStream {
    fn read_within(&mut self, d: Duration) -> std::io::Result<()> {
        self.set_read_timeout(Some(d))
    }
}

/// A connected endpoint.
#[cfg(unix)]
pub struct Conn {
    stream: std::os::unix::net::UnixStream,
    pending: Vec<u8>,
}

/// Connects to the Unix socket `path` before `deadline`: non-blocking, then a bounded wait for the connect itself, so
/// a full accept queue never holds it past the deadline.
#[cfg(unix)]
pub fn connect(path: &std::path::Path, deadline: Instant) -> Result<Conn, Failed> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: a plain sockaddr_un, zeroed then filled within its bounds; the fd is owned by the stream at once.
    unsafe {
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        if bytes.len() >= addr.sun_path.len() {
            return Err(Failed::Down);
        }
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (d, s) in addr.sun_path.iter_mut().zip(bytes) {
            *d = *s as libc::c_char;
        }
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
        if fd < 0 {
            return Err(Failed::Down);
        }
        let stream = std::os::unix::net::UnixStream::from_raw_fd(fd);
        let flags = libc::fcntl(fd, libc::F_GETFD);
        libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        stream.set_nonblocking(true).map_err(|_| Failed::Down)?;
        let len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
        let r = libc::connect(fd, &addr as *const _ as *const libc::sockaddr, len);
        if r != 0 {
            let err = std::io::Error::last_os_error().raw_os_error();
            if err != Some(libc::EINPROGRESS) && err != Some(libc::EAGAIN) {
                return Err(Failed::Down);
            }
            // Wait for the connect to finish, at most until the deadline.
            let left = deadline
                .checked_duration_since(Instant::now())
                .ok_or(Failed::TimedOut)?;
            let mut pfd = libc::pollfd {
                fd: stream.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            let ms = left.as_millis().min(i32::MAX as u128) as i32;
            if libc::poll(&mut pfd, 1, ms) <= 0 {
                return Err(Failed::TimedOut);
            }
            let mut so: libc::c_int = 0;
            let mut so_len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                &mut so as *mut _ as *mut libc::c_void,
                &mut so_len,
            );
            if so != 0 {
                return Err(Failed::Down);
            }
        }
        stream.set_nonblocking(false).map_err(|_| Failed::Down)?;
        Ok(Conn {
            stream,
            pending: Vec::new(),
        })
    }
}

#[cfg(unix)]
use std::io::Write;

#[cfg(unix)]
impl Conn {
    /// Sends request `id` and reads its response before `deadline`.
    pub fn call(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<Value, Failed> {
        let line =
            serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send(&line, deadline)?;
        let reply = read_line(&mut self.stream, &mut self.pending, deadline)?;
        response(&reply, id)
    }

    /// Writes one request line before `deadline`.
    pub fn send(&mut self, line: &Value, deadline: Instant) -> Result<(), Failed> {
        let left = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(Failed::TimedOut)?;
        self.stream
            .set_write_timeout(Some(left))
            .map_err(|_| Failed::Down)?;
        let mut bytes = serde_json::to_vec(line).map_err(|_| Failed::Bad("not JSON"))?;
        bytes.push(b'\n');
        self.stream.write_all(&bytes).map_err(|e| {
            if is_timeout(&e) {
                Failed::TimedOut
            } else {
                Failed::Down
            }
        })
    }

    /// The next notification line before `deadline`.
    pub fn next_line(&mut self, deadline: Instant) -> Result<Vec<u8>, Failed> {
        read_line(&mut self.stream, &mut self.pending, deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_this_requests_result_is_an_answer() {
        let ok = br#"{"jsonrpc":"2.0","id":3,"result":{"core":{"id":"c1"}}}"#;
        assert_eq!(response(ok, 3), Ok(json!({"core": {"id": "c1"}})));
        assert!(response(ok, 4).is_err(), "another id");
        assert!(
            response(br#"{"id":3,"result":{}}"#, 3).is_err(),
            "no version"
        );
        assert!(
            response(br#"{"jsonrpc":"2.0","id":3,"error":{"code":1}}"#, 3).is_err(),
            "an error"
        );
        assert!(
            response(
                br#"{"jsonrpc":"2.0","id":3,"result":{},"error":{"code":1}}"#,
                3
            )
            .is_err(),
            "both"
        );
        assert!(
            response(br#"{"jsonrpc":"2.0","id":3}"#, 3).is_err(),
            "neither"
        );
        assert!(response(b"nope", 3).is_err());
    }

    #[test]
    fn notifications_are_events_heartbeats_or_missed() {
        let ev = br#"{"jsonrpc":"2.0","method":"event","params":{"seq":2,"terminal":"t1","type":"status"}}"#;
        assert_eq!(
            note(ev),
            Some(Note::Event(
                json!({"seq": 2, "terminal": "t1", "type": "status"})
            ))
        );
        assert_eq!(
            note(br#"{"jsonrpc":"2.0","method":"heartbeat","params":{"seq":9}}"#),
            Some(Note::Heartbeat(9))
        );
        assert_eq!(
            note(br#"{"jsonrpc":"2.0","method":"missed","params":{}}"#),
            Some(Note::Missed)
        );
        assert_eq!(
            note(br#"{"jsonrpc":"2.0","id":1,"method":"event","params":{}}"#),
            None,
            "a request is not a notification"
        );
        assert_eq!(note(br#"{"jsonrpc":"2.0","method":"other"}"#), None);
    }

    #[cfg(unix)]
    fn listener() -> (std::path::PathBuf, std::os::unix::net::UnixListener) {
        let dir = std::env::temp_dir().join(format!("mxr-{}", crate::util::hex_id().unwrap()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("c.sock");
        let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
        (path, l)
    }

    #[cfg(unix)]
    fn cleanup(path: &std::path::Path) {
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_call_gets_its_answer_and_keeps_what_follows() {
        use std::io::BufRead;
        let (path, l) = listener();
        let server = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut r = std::io::BufReader::new(s.try_clone().unwrap());
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            let v: Value = serde_json::from_str(&line).unwrap();
            let mut s = s;
            // The answer and a notification in one write: the notification is kept for the next read.
            write!(
                s,
                "{}\n{}\n",
                json!({"jsonrpc":"2.0","id":v["id"],"result":{"seq":1,"terminals":[]}}),
                json!({"jsonrpc":"2.0","method":"heartbeat","params":{"seq":1}})
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(200));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut c = connect(&path, deadline).unwrap();
        let r = c.call(1, "events.subscribe", json!({}), deadline).unwrap();
        assert_eq!(r["seq"], 1);
        let next = c.next_line(deadline).unwrap();
        assert_eq!(note(&next), Some(Note::Heartbeat(1)));
        server.join().unwrap();
        cleanup(&path);
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_socket_is_down_and_starts_nothing() {
        let dir = std::env::temp_dir().join(format!("mxr-{}", crate::util::hex_id().unwrap()));
        let path = dir.join("none.sock");
        let deadline = Instant::now() + Duration::from_secs(2);
        assert_eq!(connect(&path, deadline).err(), Some(Failed::Down));
        assert!(!dir.exists(), "nothing was made");
    }

    #[cfg(unix)]
    #[test]
    fn a_silent_core_times_out_by_the_deadline() {
        let (path, l) = listener();
        let held = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            std::thread::sleep(Duration::from_millis(1500));
            drop(s);
        });
        let begun = Instant::now();
        let deadline = begun + Duration::from_millis(300);
        let mut c = connect(&path, deadline).unwrap();
        assert_eq!(
            c.call(1, "hello", json!({}), deadline).err(),
            Some(Failed::TimedOut)
        );
        assert!(
            begun.elapsed() < Duration::from_millis(1200),
            "{:?}",
            begun.elapsed()
        );
        held.join().unwrap();
        cleanup(&path);
    }

    // A listener whose accept queue is full and that never accepts: the connect itself is bounded by the deadline.
    #[cfg(unix)]
    #[test]
    fn a_full_accept_queue_never_holds_the_connect_past_its_deadline() {
        let (path, l) = listener();
        // Fill the backlog with connections nobody accepts.
        let mut fill = Vec::new();
        for _ in 0..512 {
            match connect(&path, Instant::now() + Duration::from_millis(50)) {
                Ok(c) => fill.push(c),
                Err(_) => break,
            }
        }
        let begun = Instant::now();
        let r = connect(&path, begun + Duration::from_millis(300));
        let took = begun.elapsed();
        // Either the queue took one more (some kernels allow it) or the connect gave up; never past the deadline.
        assert!(took < Duration::from_millis(1500), "{took:?}");
        if r.is_err() {
            assert!(matches!(r.err(), Some(Failed::TimedOut | Failed::Down)));
        }
        drop(fill);
        drop(l);
        cleanup(&path);
    }

    #[cfg(unix)]
    #[test]
    fn a_reply_line_is_bounded() {
        let (path, l) = listener();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let chunk = vec![b'x'; 64 * 1024];
            for _ in 0..(LINE_MAX / chunk.len() + 2) {
                if s.write_all(&chunk).is_err() {
                    break;
                }
            }
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut c = connect(&path, deadline).unwrap();
        assert_eq!(
            c.next_line(deadline).err(),
            Some(Failed::Bad("a reply line too long"))
        );
        drop(c);
        server.join().unwrap();
        cleanup(&path);
    }
}
