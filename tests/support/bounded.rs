//! outcome-2 call 14 (build checklist 4, o2 call 23): every child a live harness or the fake client starts finishes
//! within a bound or is killed. `output` bounds one call (refused `TimedOut`, naming the command); `spawn` bounds a
//! child a test keeps (a watchdog kills it at its bound). Included by the live harnesses and, through `#[path]`, the
//! fake client.
#![allow(dead_code)] // each crate that includes it uses part of it
use std::fs::File;
use std::io::{self, Read};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

#[path = "spawned.rs"]
pub mod spawned;
pub use spawned::{Spawned, Waited};

/// The bound of one multiplexer, core or client call (the harness's own reply wait).
pub const LIMIT: Duration = Duration::from_secs(60);
/// The bound of a child a test keeps for its whole run, or of a release build.
pub const HELD: Duration = Duration::from_secs(30 * 60);
const TICK: Duration = Duration::from_millis(20);
/// How long a pipe a grandchild still holds is read after the child's exit.
const GRACE: Duration = Duration::from_secs(5);

/// How long a stopped reader has to drop its pipe (o2 call 29).
const RELEASE: Duration = Duration::from_secs(1);

/// Held across every start a harness makes. macOS has no atomic `pipe2(O_CLOEXEC)`: std makes a pipe, then marks it
/// close-on-exec, and a child another thread starts between the two keeps the pipe's write end. When that child lives
/// on (a multiplexer server, a core), the pipe stays open after its own child exits and `output` refuses it. With
/// every start under this lock, no harness child starts inside another harness call's pipe window.
static SPAWNING: Mutex<()> = Mutex::new(());

/// `command.spawn()` under `SPAWNING`, so no start lands inside another's pipe window. The lock is held for the start
/// itself, never while the child runs.
pub fn start(command: &mut Command) -> io::Result<Spawned> {
    let _alone = spawning();
    Spawned::start(command)
}

/// Waits for `child` up to `limit`: its exit, or `TimedOut` once it has been killed and reaped (it was still unreaped,
/// so its pid was still its own).
pub fn finish(mut child: Spawned, limit: Duration) -> io::Result<ExitStatus> {
    let end = Instant::now() + limit;
    loop {
        child = match child.try_wait() {
            Ok(Waited::Exited(status)) => return Ok(status),
            Ok(Waited::Running(c)) if Instant::now() < end => c,
            Ok(Waited::Running(c)) => {
                let _ = c.end();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("ran past {limit:?}"),
                ));
            }
            Err((c, e)) => {
                let _ = c.end();
                return Err(e);
            }
        };
        std::thread::sleep(TICK);
    }
}

/// The lock `start` holds. A start that does not go through `start` holds it itself: `PrivateCore::installed` holds it
/// across its library `hc --version` probe, its two tries included. A test holds it to prove a start waits for it.
pub fn spawning() -> MutexGuard<'static, ()> {
    SPAWNING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `command.output()`, bounded: stdin null (as `output()`), both pipes drained on threads (a full pipe never stalls
/// the child), the child killed and reaped at `limit` and refused `TimedOut`. o2 call 29: never success with output it
/// did not finish reading: a pipe a descendant still holds open `GRACE` after the child's exit is refused `TimedOut`
/// naming that pipe, and its reader is stopped and drops its read handle.
pub fn output(command: &mut Command, limit: Duration) -> io::Result<Output> {
    let what = format!("{command:?}");
    let mut child = start(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?;
    let mut out = Drain::start(child.stdout().map(file_of));
    let mut err = Drain::start(child.stderr().map(file_of));
    let end = Instant::now() + limit;
    let status = loop {
        child = match child.try_wait() {
            Ok(Waited::Exited(status)) => break status,
            Ok(Waited::Running(c)) if Instant::now() < end => {
                std::thread::sleep(TICK);
                c
            }
            Ok(Waited::Running(c)) => {
                let _ = c.end();
                out.release();
                err.release();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{what} ran past {limit:?}"),
                ));
            }
            Err((c, e)) => {
                let _ = c.end();
                out.release();
                err.release();
                return Err(e);
            }
        };
    };
    let grace = Instant::now() + GRACE;
    let stdout = out.finish(grace);
    let stderr = err.finish(grace);
    match (stdout, stderr) {
        (Ok(stdout), Ok(stderr)) => Ok(Output {
            status,
            stdout,
            stderr,
        }),
        (Err(released), _) => Err(held(&what, "stdout", released)),
        (_, Err(released)) => Err(held(&what, "stderr", released)),
    }
}

/// o2 call 29: the refusal for a pipe still open `GRACE` after the child exited.
fn held(what: &str, pipe: &str, released: bool) -> io::Error {
    let stuck = if released {
        ""
    } else {
        " (its reader could not be stopped)"
    };
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!(
            "{what}: {pipe} still held open {GRACE:?} after the child exited; its output was not all read{stuck}"
        ),
    )
}

/// One pipe read to its end on a thread, which can be stopped so it drops its read handle.
struct Drain {
    bytes: mpsc::Receiver<Vec<u8>>,
    stop: Arc<AtomicBool>,
    reader: Option<std::thread::JoinHandle<()>>,
    /// Windows: the pipe, so a blocked read on it can be cancelled.
    #[cfg(windows)]
    pipe: Option<Arc<File>>,
}

impl Drain {
    fn start(pipe: Option<File>) -> Drain {
        let (tx, bytes) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let pipe = pipe.map(Arc::new);
        #[cfg(windows)]
        let (read, kept) = (pipe.clone(), pipe);
        #[cfg(unix)]
        let read = pipe;
        let halt = stop.clone();
        let reader = std::thread::spawn(move || {
            let mut out = Vec::new();
            if let Some(p) = read {
                read_until_stopped(&p, &halt, &mut out);
            }
            let _ = tx.send(out);
        });
        Drain {
            bytes,
            stop,
            reader: Some(reader),
            #[cfg(windows)]
            pipe: kept,
        }
    }

    /// The whole output, or, when the pipe is still open at `deadline`, `Err(released)`: the reader is stopped and
    /// `released` says whether it dropped its read handle within `RELEASE`.
    fn finish(mut self, deadline: Instant) -> Result<Vec<u8>, bool> {
        let left = deadline.saturating_duration_since(Instant::now());
        match self.bytes.recv_timeout(left) {
            Ok(bytes) => Ok(bytes),
            Err(_) => Err(self.release()),
        }
    }

    /// Stops the reader and waits `RELEASE` for it to end (dropping its read handle); true when it did.
    fn release(&mut self) -> bool {
        self.stop.store(true, Ordering::SeqCst);
        let Some(reader) = self.reader.take() else {
            return true;
        };
        let end = Instant::now() + RELEASE;
        while !reader.is_finished() {
            if Instant::now() >= end {
                return false;
            }
            #[cfg(windows)]
            cancel(self.pipe.as_deref(), &reader);
            std::thread::sleep(TICK);
        }
        let _ = reader.join();
        true
    }
}

#[cfg(unix)]
fn file_of(pipe: impl Into<std::os::fd::OwnedFd>) -> File {
    File::from(pipe.into())
}

#[cfg(windows)]
fn file_of(pipe: impl Into<std::os::windows::io::OwnedHandle>) -> File {
    File::from(pipe.into())
}

/// Unix: poll in 100 ms steps, so a stop is seen while a descendant holds the pipe open and silent.
#[cfg(unix)]
fn read_until_stopped(pipe: &File, stop: &AtomicBool, out: &mut Vec<u8>) {
    use std::os::fd::AsRawFd;
    let mut buf = [0u8; 8192];
    while !stop.load(Ordering::SeqCst) {
        let mut fd = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for the call.
        let ready = unsafe { libc::poll(&mut fd, 1, 100) };
        if ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return;
        }
        if ready <= 0 {
            continue;
        }
        match (&*pipe).read(&mut buf) {
            Ok(0) => return,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Windows: blocking reads; `cancel` ends a blocked one once the drain is stopped.
#[cfg(windows)]
fn read_until_stopped(pipe: &File, stop: &AtomicBool, out: &mut Vec<u8>) {
    let mut buf = [0u8; 8192];
    while !stop.load(Ordering::SeqCst) {
        match (&*pipe).read(&mut buf) {
            Ok(0) => return,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Windows: cancels the reader's blocked read on the pipe (overlapped or synchronous).
#[cfg(windows)]
fn cancel(pipe: Option<&File>, reader: &std::thread::JoinHandle<()>) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::{CancelIoEx, CancelSynchronousIo};
    // SAFETY: both handles are live: the pipe is held by `Drain`, the thread by its JoinHandle.
    unsafe {
        if let Some(p) = pipe {
            CancelIoEx(p.as_raw_handle(), std::ptr::null());
        }
        CancelSynchronousIo(reader.as_raw_handle());
    }
}

/// A child a test keeps, with a watchdog that kills and reaps it at its bound. Dropping it neither kills nor waits
/// (a detached child outlives its handle); the watchdog still bounds it while this process runs. Once reaped (by a
/// wait or by the watchdog) the child is gone from it, so nothing can be sent to its pid again.
pub struct Watched {
    child: Arc<Mutex<Slot>>,
    id: u32,
}

struct Slot {
    child: Option<Spawned>,
    status: Option<ExitStatus>,
    #[cfg(windows)]
    handle: std::os::windows::io::RawHandle,
}

// SAFETY (Windows): the raw handle is only read while the `Spawned` that owns it is alive in the slot or this test
// process still holds the `Watched`; it is a plain value otherwise.
#[cfg(windows)]
unsafe impl Send for Slot {}

/// `command.spawn()`, its stdio as the caller set it, with a watchdog that kills the child at `limit`.
pub fn spawn(command: &mut Command, limit: Duration) -> io::Result<Watched> {
    let child = start(command)?;
    let id = child.id();
    let slot = Slot {
        #[cfg(windows)]
        handle: child.handle(),
        child: Some(child),
        status: None,
    };
    let child = Arc::new(Mutex::new(slot));
    let dog = child.clone();
    let end = Instant::now() + limit;
    std::thread::spawn(move || {
        loop {
            {
                let mut slot = guard(&dog);
                match slot.poll() {
                    Ok(None) if Instant::now() < end => {}
                    Ok(None) => {
                        if let Some(c) = slot.child.take() {
                            slot.status = c.end().ok();
                        }
                        return;
                    }
                    _ => return,
                }
            }
            std::thread::sleep(TICK);
        }
    });
    Ok(Watched { child, id })
}

impl Slot {
    // The exit once reaped (kept, so a later look sees it again); None while the child runs.
    fn poll(&mut self) -> io::Result<Option<ExitStatus>> {
        let Some(child) = self.child.take() else {
            return self
                .status
                .ok_or_else(|| io::Error::other("the child was ended and its exit not read"))
                .map(Some);
        };
        match child.try_wait() {
            Ok(Waited::Exited(s)) => {
                self.status = Some(s);
                Ok(Some(s))
            }
            Ok(Waited::Running(c)) => {
                self.child = Some(c);
                Ok(None)
            }
            Err((c, e)) => {
                self.child = Some(c);
                Err(e)
            }
        }
    }
}

fn guard(child: &Mutex<Slot>) -> MutexGuard<'_, Slot> {
    child
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Watched {
    pub fn id(&self) -> u32 {
        self.id
    }
    /// o3 call 34 N4: the child's process handle, the lock released before it returns, so a diagnostic run on it
    /// never holds the watchdog off. Valid while this `Watched` lives and the child is not reaped.
    #[cfg(windows)]
    pub fn handle(&self) -> std::os::windows::io::RawHandle {
        guard(&self.child).handle
    }
    /// Kills the child while it is unreaped; a child already reaped is not signalled (its pid may be another's).
    pub fn kill_unreaped(&mut self) -> io::Result<()> {
        match guard(&self.child).child.as_mut() {
            Some(c) => c.kill_unreaped(),
            None => Ok(()),
        }
    }
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        guard(&self.child).poll()
    }
    /// Polls without holding the child, so the watchdog can still kill it: bounded by the watchdog.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            std::thread::sleep(TICK);
        }
    }
}
