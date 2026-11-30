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
        match stream.read_within(left) {
            Ok(()) => {}
            Err(e) if is_timeout(&e) => return Err(Failed::TimedOut),
            Err(_) => return Err(Failed::Down),
        }
        match stream.read(&mut buf) {
            Ok(0) => return Err(Failed::Down),
            Ok(n) => pending.extend_from_slice(&buf[..n]),
            // A signal interrupted the read (a handler without SA_RESTART): read again, within the same deadline.
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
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

/// Waits by `poll` for the socket to be readable (bytes, or the peer's close), at most `d`: a timeout is `TimedOut`.
/// Not a read timeout (`SO_RCVTIMEO`): macOS refuses to set one once the peer has closed (EINVAL), though its reply
/// is still there to read, so a short call's answer would be lost.
#[cfg(unix)]
impl Timed for std::os::unix::net::UnixStream {
    fn read_within(&mut self, d: Duration) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        let end = Instant::now() + d;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let mut pfd = libc::pollfd {
                fd: self.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = left.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
            // SAFETY: one live pollfd for the call.
            match unsafe { libc::poll(&mut pfd, 1, ms) } {
                n if n > 0 => return Ok(()),
                0 => return Err(std::io::ErrorKind::TimedOut.into()),
                _ => {
                    let e = std::io::Error::last_os_error();
                    if e.kind() != std::io::ErrorKind::Interrupted {
                        return Err(e);
                    }
                }
            }
        }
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
            // Wait for the connect to finish, at most until the deadline; a poll a signal interrupted waits again.
            loop {
                let left = deadline
                    .checked_duration_since(Instant::now())
                    .ok_or(Failed::TimedOut)?;
                let mut pfd = libc::pollfd {
                    fd: stream.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                let ms = left.as_millis().min(i32::MAX as u128) as i32;
                match libc::poll(&mut pfd, 1, ms) {
                    n if n > 0 => break,
                    0 => return Err(Failed::TimedOut),
                    _ if std::io::Error::last_os_error().kind()
                        == std::io::ErrorKind::Interrupted => {}
                    _ => return Err(Failed::Down),
                }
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

/// A connected named pipe (Windows): overlapped, so every read and write waits at most until its deadline and a
/// timed-out operation is cancelled and collected before its buffer goes.
#[cfg(windows)]
pub struct Conn {
    pipe: std::os::windows::io::OwnedHandle,
    event: std::os::windows::io::OwnedHandle,
    pending: Vec<u8>,
}

/// The milliseconds left before `deadline`, at least 1 while any remain; None once it has passed.
#[cfg(windows)]
fn left_ms(deadline: Instant) -> Option<u32> {
    let left = deadline.checked_duration_since(Instant::now())?;
    if left.is_zero() {
        return None;
    }
    Some(left.as_millis().clamp(1, u32::MAX as u128 - 1) as u32)
}

/// Connects to the named pipe `name` (`\\.\pipe\<s>`) before `deadline`. A pipe that does not exist is `Down` at
/// once; a pipe whose instances are all busy is waited for, at most until the deadline.
#[cfg(windows)]
pub fn connect(name: &std::path::Path, deadline: Instant) -> Result<Conn, Failed> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, GetLastError,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, SECURITY_IDENTIFICATION,
        SECURITY_SQOS_PRESENT,
    };
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
    use windows_sys::Win32::System::Threading::CreateEventW;
    let wide: Vec<u16> = name.as_os_str().encode_wide().chain([0]).collect();
    loop {
        // SAFETY: a NUL-terminated name; no security attributes; no template.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            )
        };
        if h != INVALID_HANDLE_VALUE {
            // SAFETY: a handle CreateFileW just returned, owned once.
            let pipe = unsafe { OwnedHandle::from_raw_handle(h as _) };
            // SAFETY: a manual-reset event, unnamed.
            let e = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if e.is_null() {
                return Err(Failed::Down);
            }
            // SAFETY: the event just created, owned once.
            let event = unsafe { OwnedHandle::from_raw_handle(e as _) };
            return Ok(Conn {
                pipe,
                event,
                pending: Vec::new(),
            });
        }
        // SAFETY: reads the calling thread's last error.
        match unsafe { GetLastError() } {
            ERROR_PIPE_BUSY => {
                let ms = left_ms(deadline).ok_or(Failed::TimedOut)?;
                // SAFETY: a NUL-terminated name. A false return is a timeout or a pipe gone: the loop decides.
                unsafe { WaitNamedPipeW(wide.as_ptr(), ms) };
                if left_ms(deadline).is_none() {
                    return Err(Failed::TimedOut);
                }
            }
            ERROR_FILE_NOT_FOUND => return Err(Failed::Down),
            _ => return Err(Failed::Down),
        }
    }
}

#[cfg(windows)]
impl Conn {
    /// One overlapped read or write of `buf`, waited for at most until `deadline`; cancelled and collected on a
    /// timeout. The count of bytes moved; 0 on a read is the pipe's end.
    fn io(&mut self, buf: &mut [u8], write: bool, deadline: Instant) -> Result<usize, Failed> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, GetLastError, WAIT_OBJECT_0};
        use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
        use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
        use windows_sys::Win32::System::Threading::{ResetEvent, WaitForSingleObject};
        let pipe = self.pipe.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
        let event = self.event.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
        // SAFETY: zeroed OVERLAPPED with our event; it and `buf` outlive the operation (it is collected below on
        // every path before this returns).
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = event;
        unsafe { ResetEvent(event) };
        let len = buf.len().min(u32::MAX as usize) as u32;
        let ok = unsafe {
            if write {
                WriteFile(pipe, buf.as_ptr(), len, std::ptr::null_mut(), &mut ov)
            } else {
                ReadFile(pipe, buf.as_mut_ptr(), len, std::ptr::null_mut(), &mut ov)
            }
        };
        if ok == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
            return Err(Failed::Down);
        }
        let ms = left_ms(deadline).unwrap_or(0);
        // SAFETY: our event.
        let waited = unsafe { WaitForSingleObject(event, ms) };
        let mut n = 0u32;
        if waited != WAIT_OBJECT_0 {
            // SAFETY: cancel this operation, then wait for it to end, so `buf` is never written after we return.
            unsafe {
                CancelIoEx(pipe, &ov);
                GetOverlappedResult(pipe, &ov, &mut n, 1);
            }
            return Err(Failed::TimedOut);
        }
        // SAFETY: the completed operation's OVERLAPPED.
        if unsafe { GetOverlappedResult(pipe, &ov, &mut n, 0) } == 0 {
            return Err(Failed::Down);
        }
        Ok(n as usize)
    }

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
        let reply = self.next_line(deadline)?;
        response(&reply, id)
    }

    /// Writes one request line before `deadline`.
    pub fn send(&mut self, line: &Value, deadline: Instant) -> Result<(), Failed> {
        let mut bytes = serde_json::to_vec(line).map_err(|_| Failed::Bad("not JSON"))?;
        bytes.push(b'\n');
        let mut at = 0;
        while at < bytes.len() {
            let n = self.io(&mut bytes[at..], true, deadline)?;
            if n == 0 {
                return Err(Failed::Down);
            }
            at += n;
        }
        Ok(())
    }

    /// The next line before `deadline`, at most `LINE_MAX` bytes.
    pub fn next_line(&mut self, deadline: Instant) -> Result<Vec<u8>, Failed> {
        let mut buf = vec![0u8; 8192];
        loop {
            if let Some(end) = self.pending.iter().position(|&b| b == b'\n') {
                let line = self.pending[..end].to_vec();
                self.pending.drain(..=end);
                return Ok(line);
            }
            if self.pending.len() > LINE_MAX {
                return Err(Failed::Bad("a reply line too long"));
            }
            if left_ms(deadline).is_none() {
                return Err(Failed::TimedOut);
            }
            match self.io(&mut buf, false, deadline)? {
                0 => return Err(Failed::Down),
                n => self.pending.extend_from_slice(&buf[..n]),
            }
        }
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

    // A read interrupted by a signal (EINTR: a handler installed without SA_RESTART, in this process or a test beside
    // it) is read again, never taken as the core gone.
    #[test]
    fn an_interrupted_read_is_read_again() {
        struct Interrupted(Vec<std::io::Result<Vec<u8>>>);
        impl Read for Interrupted {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                match self.0.remove(0) {
                    Ok(bytes) => {
                        buf[..bytes.len()].copy_from_slice(&bytes);
                        Ok(bytes.len())
                    }
                    Err(e) => Err(e),
                }
            }
        }
        impl Timed for Interrupted {
            fn read_within(&mut self, _: Duration) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut s = Interrupted(vec![
            Err(std::io::ErrorKind::Interrupted.into()),
            Ok(b"{\"a\":1}\n".to_vec()),
        ]);
        let mut pending = Vec::new();
        let got = read_line(
            &mut s,
            &mut pending,
            Instant::now() + Duration::from_secs(5),
        );
        assert_eq!(got, Ok(b"{\"a\":1}".to_vec()));
    }

    // A core that answers and closes at once (a short call's connection): the reply is read even when the close
    // lands before the read starts. macOS refuses a read timeout on a socket whose peer has closed (EINVAL); that must
    // never read as no answer.
    #[cfg(unix)]
    #[test]
    fn a_reply_from_a_core_that_already_closed_is_read() {
        use std::io::Write;
        let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        theirs.write_all(b"{\"a\":1}\n").unwrap();
        drop(theirs);
        let mut c = Conn {
            stream: ours,
            pending: Vec::new(),
        };
        assert_eq!(
            c.next_line(Instant::now() + Duration::from_secs(5)),
            Ok(b"{\"a\":1}".to_vec())
        );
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
    // A listener in a folder removed when the test ends (the folder held by the caller), a failed assert's included.
    fn listener() -> (
        crate::testing::TempDir,
        std::path::PathBuf,
        std::os::unix::net::UnixListener,
    ) {
        let tmp = crate::testing::TempDir::new();
        let path = tmp.path().join("c.sock");
        let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
        (tmp, path, l)
    }

    #[cfg(unix)]
    #[test]
    fn a_call_gets_its_answer_and_keeps_what_follows() {
        use std::io::BufRead;
        let (_tmp, path, l) = listener();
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
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_socket_is_down_and_starts_nothing() {
        let tmp = crate::testing::TempDir::new();
        let dir = tmp.path().join("none");
        let path = dir.join("none.sock");
        let deadline = Instant::now() + Duration::from_secs(2);
        assert_eq!(connect(&path, deadline).err(), Some(Failed::Down));
        assert!(!dir.exists(), "nothing was made");
    }

    #[cfg(unix)]
    #[test]
    fn a_silent_core_times_out_by_the_deadline() {
        let (_tmp, path, l) = listener();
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
    }

    // A listener whose accept queue is full and that never accepts: the connect itself is bounded by the deadline.
    #[cfg(unix)]
    #[test]
    fn a_full_accept_queue_never_holds_the_connect_past_its_deadline() {
        let (_tmp, path, l) = listener();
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
    }

    #[cfg(unix)]
    #[test]
    fn a_reply_line_is_bounded() {
        let (_tmp, path, l) = listener();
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
    }

    #[cfg(windows)]
    #[test]
    fn a_missing_pipe_is_down_and_starts_nothing() {
        let name =
            std::path::PathBuf::from(format!(r"\\.\pipe\mxr-{}", crate::util::hex_id().unwrap()));
        let begun = Instant::now();
        assert_eq!(
            connect(&name, begun + Duration::from_secs(2)).err(),
            Some(Failed::Down)
        );
        assert!(begun.elapsed() < Duration::from_secs(1));
    }

    #[cfg(windows)]
    #[test]
    fn a_pipe_call_gets_its_answer_and_a_silent_one_times_out() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{PIPE_ACCESS_DUPLEX, ReadFile, WriteFile};
        use windows_sys::Win32::System::Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_TYPE_BYTE, PIPE_WAIT,
        };
        let name = format!(r"\\.\pipe\mxr-{}", crate::util::hex_id().unwrap());
        let wide: Vec<u16> = std::ffi::OsStr::new(&name)
            .encode_wide()
            .chain([0])
            .collect();
        // SAFETY: a NUL-terminated name; one instance, byte mode, local clients only.
        let server = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                65536,
                65536,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(server, INVALID_HANDLE_VALUE);
        let server = server as usize;
        let t = std::thread::spawn(move || {
            let h = server as windows_sys::Win32::Foundation::HANDLE;
            // SAFETY: the pipe created above, used only by this thread until it closes it.
            unsafe {
                ConnectNamedPipe(h, std::ptr::null_mut());
                let mut buf = [0u8; 4096];
                let mut n = 0u32;
                ReadFile(
                    h,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut n,
                    std::ptr::null_mut(),
                );
                let reply =
                    b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"core\":{\"id\":\"c1\"}}}\n";
                WriteFile(
                    h,
                    reply.as_ptr(),
                    reply.len() as u32,
                    &mut n,
                    std::ptr::null_mut(),
                );
                // Then silent: the next call times out.
                std::thread::sleep(Duration::from_millis(1500));
                CloseHandle(h);
            }
        });
        let path = std::path::PathBuf::from(&name);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut c = connect(&path, deadline).unwrap();
        let r = c.call(1, "hello", json!({}), deadline).unwrap();
        assert_eq!(r["core"]["id"], "c1");
        let begun = Instant::now();
        assert_eq!(
            c.call(2, "hello", json!({}), begun + Duration::from_millis(300))
                .err(),
            Some(Failed::TimedOut)
        );
        assert!(begun.elapsed() < Duration::from_millis(1200));
        drop(c);
        t.join().unwrap();
    }
}
