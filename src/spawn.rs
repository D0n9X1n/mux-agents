//! The only place a child process starts (spec D3): the multiplexer, captured, and the client, attached.

use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
#[cfg(windows)]
use std::sync::mpsc::{self, RecvTimeoutError};
#[cfg(windows)]
use std::thread;
use std::time::{Duration, Instant};

/// Held while a process is created: pipes made for one child, and the moment it starts, are never also those of a
/// child another thread is starting. Unix pipes get close-on-exec only just after they are made, and a Windows child
/// inherits every inheritable handle when its creator asks for inheritance (std does): without this, the board's
/// feed pipes could stay open in a takeover started at the same time.
static CREATING: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn alone() -> std::sync::MutexGuard<'static, ()> {
    CREATING.lock().unwrap_or_else(|p| p.into_inner())
}

/// One finished captured call; output is UTF-8, invalid bytes replaced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Out {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

// Short first waits keep a fast call fast; the cap bounds the polling cost of a slow one.
const FIRST_STEP: Duration = Duration::from_millis(1);
const MAX_STEP: Duration = Duration::from_millis(50);

/// One bounded call (MuxAgents.ps1:262-288): stdin closed, output read to the end, working directory home. The
/// call is done once the process exited and both pipes closed; past `timeout` its tree is killed, as the reference's
/// Kill($true) did (its process group on Unix, its job object on Windows), and the call fails with `TimedOut`.
pub fn captured(path: &Path, args: &[&str], timeout: Duration) -> io::Result<Out> {
    captured_with(path, args, timeout, None)
}

/// The folder a child starts in: the home its exact environment `env` names (HOME; USERPROFILE on Windows), else, for
/// a child that inherits this process's environment (`None`), this process's home. A child given a private HOME never
/// starts in the caller's.
fn child_home(env: Option<&[(std::ffi::OsString, std::ffi::OsString)]>) -> Option<PathBuf> {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    match env {
        Some(env) => env
            .iter()
            .rev()
            .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case(name))
            .map(|(_, v)| PathBuf::from(v))
            .filter(|p| p.is_absolute()),
        None => std::env::home_dir(),
    }
}

/// `captured` with exactly the environment `env`: nothing inherited.
pub fn captured_env(
    path: &Path,
    args: &[&str],
    timeout: Duration,
    env: &[(std::ffi::OsString, std::ffi::OsString)],
) -> io::Result<Out> {
    captured_with(path, args, timeout, Some(env))
}

/// `captured_env` for a call that may start an hc core (`server start`): the core it starts must outlive the call,
/// so no kill-on-close job holds it (spec A decision 2, the Windows gate). A timeout kills only this client, while it
/// is unreaped so its pid names no one else; whatever it started is left running.
pub fn captured_start(
    path: &Path,
    args: &[&str],
    timeout: Duration,
    env: &[(std::ffi::OsString, std::ffi::OsString)],
) -> io::Result<Out> {
    captured_kill(path, args, timeout, Some(env), Reach::Client)
}

/// What a timeout of a captured call kills.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// Its tree: the process group on Unix, the kill-on-close job on Windows.
    Tree,
    /// The client process alone; no job is made.
    Client,
}

fn captured_with(
    path: &Path,
    args: &[&str],
    timeout: Duration,
    env: Option<&[(std::ffi::OsString, std::ffi::OsString)]>,
) -> io::Result<Out> {
    captured_kill(path, args, timeout, env, Reach::Tree)
}

fn captured_kill(
    path: &Path,
    args: &[&str],
    timeout: Duration,
    env: Option<&[(std::ffi::OsString, std::ffi::OsString)]>,
    reach: Reach,
) -> io::Result<Out> {
    audit(path)?;
    let mut command = Command::new(path);
    if let Some(env) = env {
        command.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
    }
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(home) = child_home(env) {
        command.current_dir(home);
    }
    own_group(&mut command);
    let mut child = {
        let _alone = alone();
        command.spawn()?
    };
    let tree = match reach {
        Reach::Tree => Tree::new(&mut child),
        Reach::Client => Tree::client(),
    };
    let deadline = Instant::now() + timeout;
    let [stdout, stderr] = collect(&mut child, &tree, deadline)?;
    let code = exit_code(child.wait()?);
    Ok(Out {
        code,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "mux-agent: native call timed out")
}

/// Both pipes to their end and the exit seen (not reaped), or the group killed and an error. One thread polls
/// both pipes, so a full stderr never stalls a child still writing stdout, and nothing outlives the call: on a
/// timeout the pipes close here even when a process outside the group still holds their other ends.
#[cfg(unix)]
fn collect(child: &mut Child, tree: &Tree, deadline: Instant) -> io::Result<[Vec<u8>; 2]> {
    use std::os::fd::{AsRawFd, OwnedFd};
    let pipes = [
        child.stdout.take().map(OwnedFd::from),
        child.stderr.take().map(OwnedFd::from),
    ];
    let mut pipes = pipes.map(|p| Some(std::fs::File::from(p.expect("both pipes were requested"))));
    let mut outputs = [Vec::new(), Vec::new()];
    let mut buf = vec![0u8; 64 * 1024];
    let mut step = FIRST_STEP;
    let mut done = false;
    loop {
        if !done {
            done = match exited(child) {
                Ok(done) => done,
                Err(error) => {
                    kill_tree(child, tree);
                    return Err(error);
                }
            };
        }
        if done && pipes.iter().all(Option::is_none) {
            return Ok(outputs);
        }
        let now = Instant::now();
        if now >= deadline {
            kill_tree(child, tree);
            return Err(timed_out());
        }
        // The exit cannot be polled, so the wait is short and grows; output wakes it at once.
        let wait = step.min(deadline - now).max(Duration::from_millis(1));
        // The open pipes' indices, and a pollfd for each in the same order.
        let open: Vec<usize> = (0..2).filter(|&i| pipes[i].is_some()).collect();
        let mut fds: Vec<libc::pollfd> = open
            .iter()
            .filter_map(|&i| pipes[i].as_ref())
            .map(|pipe| libc::pollfd {
                fd: pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        // SAFETY: `fds` holds `fds.len()` live pollfds; with none, poll only sleeps.
        let ready = unsafe {
            libc::poll(
                fds.as_mut_ptr(),
                fds.len() as libc::nfds_t,
                wait.as_millis() as libc::c_int,
            )
        };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            kill_tree(child, tree);
            return Err(error);
        }
        if ready == 0 {
            step = (step * 2).min(MAX_STEP);
            continue;
        }
        for (&index, item) in open.iter().zip(&fds) {
            if item.revents == 0 {
                continue;
            }
            let Some(pipe) = pipes[index].as_mut() else {
                continue;
            };
            // Ready, so one read does not block: data, or 0 at the end once every writer closed.
            match pipe.read(&mut buf) {
                Ok(0) => pipes[index] = None,
                Ok(n) => outputs[index].extend_from_slice(&buf[..n]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    kill_tree(child, tree);
                    return Err(error);
                }
            }
        }
    }
}

/// Windows pipes cannot be polled, so a thread reads each. Each thread sends its pipe back with its bytes, so the
/// handle stays open while it may still be cancelled; on a timeout CancelIoEx aborts the pending read (std reads
/// child pipes with ReadFileEx and an alertable wait). A timed-out call returns within about a second of the kill,
/// whatever its readers do; see the cleanup below.
#[cfg(windows)]
fn collect(child: &mut Child, tree: &Tree, deadline: Instant) -> io::Result<[Vec<u8>; 2]> {
    use std::os::windows::io::AsRawHandle;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    type Pipe = Box<dyn Read + Send>;
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<(usize, Vec<u8>, Pipe)>();
    let out = child.stdout.take().expect("both pipes were requested");
    let err = child.stderr.take().expect("both pipes were requested");
    let handles = [out.as_raw_handle() as isize, err.as_raw_handle() as isize];
    let pipes: [Pipe; 2] = [Box::new(out), Box::new(err)];
    let readers: Vec<thread::JoinHandle<()>> = pipes
        .into_iter()
        .enumerate()
        .map(|(index, mut pipe)| {
            let (tx, stop) = (tx.clone(), stop.clone());
            thread::spawn(move || {
                let mut bytes = Vec::new();
                let mut buf = vec![0u8; 64 * 1024];
                // Any error ends the read, so a cancelled one cannot be retried forever.
                while !stop.load(Ordering::SeqCst) {
                    match pipe.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => bytes.extend_from_slice(&buf[..n]),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                let _ = tx.send((index, bytes, pipe));
            })
        })
        .collect();
    drop(tx);

    let mut outputs: [Option<Vec<u8>>; 2] = [None, None];
    // Held until the readers are joined, so their handles are never closed under a cancel.
    let mut returned: Vec<Pipe> = Vec::new();
    let mut done = false;
    let mut step = FIRST_STEP;
    let result = loop {
        if !done {
            done = match exited(child) {
                Ok(done) => done,
                Err(error) => {
                    kill_tree(child, tree);
                    break Err(error);
                }
            };
        }
        if done && outputs.iter().all(Option::is_some) {
            break Ok(outputs.clone().map(Option::unwrap_or_default));
        }
        let now = Instant::now();
        if now >= deadline {
            kill_tree(child, tree);
            break Err(timed_out());
        }
        let wait = step.min(deadline - now);
        match rx.recv_timeout(wait) {
            Ok((index, bytes, pipe)) => {
                outputs[index] = Some(bytes);
                returned.push(pipe);
            }
            Err(RecvTimeoutError::Timeout) => step = (step * 2).min(MAX_STEP),
            Err(RecvTimeoutError::Disconnected) => {
                thread::sleep(wait);
                step = (step * 2).min(MAX_STEP);
            }
        }
    };
    // After an error the job is already terminated, so every writer in the tree is closed and each pending read ends
    // with a broken pipe; the cancels end a read whose writer is still open elsewhere. A reader may pass its flag
    // check and only then submit a read, after the last cancel; if a writer outside the job (one that escaped it, or
    // a child the job could not take) keeps that pipe open, the read waits on it. So the readers are joined only once
    // finished and any other is detached: it owns its pipe and shares nothing but `stop` and a sender, whose send
    // fails once `rx` is dropped, so it closes its pipe and ends when that writer goes, and the call never waits on
    // it. Every CancelIoEx comes before `rx` is dropped, while each pipe is held by its running reader or by `rx` or
    // `returned`, so no cancel can reach a closed or reused handle.
    if result.is_err() {
        stop.store(true, Ordering::SeqCst);
        // Repeated, since a read may start between the flag and a cancel; bounded, so a read that starts after the
        // last one costs only its detached reader.
        for _ in 0..CANCEL_ROUNDS {
            if readers.iter().all(thread::JoinHandle::is_finished) {
                break;
            }
            for (index, reader) in readers.iter().enumerate() {
                if !reader.is_finished() {
                    // SAFETY: the pipe is alive (owned by the reader or in `rx`/`returned` until the join below);
                    // a null OVERLAPPED cancels every read on it.
                    unsafe { CancelIoEx(handles[index] as _, std::ptr::null()) };
                }
            }
            thread::sleep(MAX_STEP / 10);
        }
    }
    for reader in readers {
        if reader.is_finished() {
            let _ = reader.join();
        }
    }
    drop(returned);
    drop(rx);
    result
}

#[cfg(windows)]
const CANCEL_ROUNDS: u32 = 200;

// kernel32; windows-sys has it only under Win32_System_IO, which nothing else here needs.
#[cfg(windows)]
unsafe extern "system" {
    fn CancelIoEx(file: *mut core::ffi::c_void, overlapped: *const core::ffi::c_void) -> i32;
}

/// The client on the caller's own console (MuxAgents.ps1:1650-1659): stdio inherited, `remove` taken out of its
/// environment; its exit code.
pub fn attached(path: &Path, args: &[String], remove: &[&str]) -> io::Result<i32> {
    attached_env(path, args, remove, &[], &mut |_| {})
}

fn attached_command(
    path: &Path,
    args: &[String],
    remove: &[&str],
    set: &[(&str, &str)],
) -> Command {
    let mut command = Command::new(path);
    command.args(args).envs(set.iter().copied());
    for name in remove {
        command.env_remove(name);
    }
    command
}

/// Like `attached`, with per-child overrides that never change the process environment.
/// Removals apply after the overrides, so a name in both is absent from the child.
pub fn attached_env(
    path: &Path,
    args: &[String],
    remove: &[&str],
    set: &[(&str, &str)],
    started: &mut dyn FnMut(u32),
) -> io::Result<i32> {
    audit(path)?;
    let mut command = attached_command(path, args, remove, set);
    let mut child = {
        let _alone = alone();
        command.spawn()?
    };
    // The unreaped child holds its pid, so the start read from it names this client.
    started(child.id());
    Ok(exit_code(child.wait()?))
}

/// The client on the caller's own console, as `attached`, with exactly the environment `env` (nothing inherited); its
/// exit code. OS strings, so a name that is not UTF-8 is matched and dropped as the OS has it.
pub fn attached_exact(
    path: &Path,
    args: &[String],
    env: &[(std::ffi::OsString, std::ffi::OsString)],
) -> io::Result<i32> {
    audit(path)?;
    let mut command = Command::new(path);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)));
    let mut child = {
        let _alone = alone();
        command.spawn()?
    };
    Ok(exit_code(child.wait()?))
}

/// Unix: becomes `path args` (exec), keeping this process's environment and terminal; returns only on failure.
#[cfg(unix)]
pub fn replace(path: &Path, args: &[String]) -> io::Error {
    use std::os::unix::process::CommandExt;
    if let Err(error) = audit(path) {
        return error;
    }
    let mut command = Command::new(path);
    command.args(args);
    let _alone = alone();
    command.exec()
}

/// Unix: becomes `path args` (exec) with exactly the environment `env`, keeping this process's terminal; returns
/// only on failure.
#[cfg(unix)]
pub fn replace_env(
    path: &Path,
    args: &[String],
    env: &[(std::ffi::OsString, std::ffi::OsString)],
) -> io::Error {
    use std::os::unix::process::CommandExt;
    if let Err(error) = audit(path) {
        return error;
    }
    let mut command = Command::new(path);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)));
    let _alone = alone();
    command.exec()
}

/// What a timeout kills: on Unix the child's own process group (true), which needs nothing held, or the child alone.
#[cfg(unix)]
struct Tree(bool);

#[cfg(unix)]
impl Tree {
    fn new(_: &mut Child) -> Tree {
        Tree(true)
    }

    fn client() -> Tree {
        Tree(false)
    }
}

/// On Windows a job object holding the child, assigned right after the spawn; what the child starts joins it. A
/// child that exits or already sits in a job that refuses nesting before the assignment leaves none, and a timeout
/// then kills only the child. Kill-on-close, so nothing in the job outlives the call's handle to it.
#[cfg(windows)]
struct Tree(Option<std::os::windows::io::OwnedHandle>);

#[cfg(windows)]
impl Tree {
    /// No job: a timeout kills only the child, and what it started is never in a job of ours.
    fn client() -> Tree {
        Tree(None)
    }

    fn new(child: &mut Child) -> Tree {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        // SAFETY: an anonymous job with default security; null on failure.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Tree(None);
        }
        // SAFETY: a fresh job handle nothing else owns.
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: one JOBOBJECT_EXTENDED_LIMIT_INFORMATION of the size passed.
        let limited = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } != 0;
        // SAFETY: a live job and the child's live process handle.
        let assigned = limited
            && unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } != 0;
        Tree(assigned.then_some(job))
    }
}

#[cfg(unix)]
fn own_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // Its own group, so a timeout reaches what it started (the reference killed the tree).
    command.process_group(0);
}

/// Its own process group: a Ctrl-C at the console is the person's key for what they are attached to, never the end
/// of a call made for them (a new group starts with Ctrl-C ignored). The timeout ends it, by its job.
#[cfg(windows)]
fn own_group(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(OWN_GROUP);
}

/// The creation flag `own_group` sets on Windows.
#[cfg(windows)]
const OWN_GROUP: u32 = windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;

/// Whether the child exited, without reaping it: until `wait`, its pid and group id cannot be reused, so a kill
/// after an exit still reaches only what it started.
#[cfg(unix)]
fn exited(child: &mut Child) -> io::Result<bool> {
    loop {
        // SAFETY: an all-zero siginfo_t is valid; waitid only writes into it.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: the pid is our unreaped child and `info` is a live siginfo_t.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            // WNOHANG with nothing to report leaves the zeroed info as it was.
            return Ok(info.si_signo != 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

// The open process handle keeps the pid from reuse until the child is dropped.
#[cfg(windows)]
fn exited(child: &mut Child) -> io::Result<bool> {
    Ok(child.try_wait()?.is_some())
}

#[cfg(unix)]
fn kill_tree(child: &mut Child, tree: &Tree) {
    // SAFETY: the child is unreaped, so its pid and group id cannot name anyone else's yet.
    unsafe {
        if tree.0 {
            libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
        } else {
            libc::kill(child.id() as libc::pid_t, libc::SIGKILL);
        }
    }
    let _ = child.wait();
}

// The job and all it holds; the child also directly, in case it never joined the job.
#[cfg(windows)]
fn kill_tree(child: &mut Child, tree: &Tree) {
    use std::os::windows::io::AsRawHandle;
    if let Some(job) = &tree.0 {
        // SAFETY: a live job handle; 1 is the exit code its processes leave with.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(job.as_raw_handle(), 1)
        };
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    // A signal leaves as 128 + signal, as .NET's Process.ExitCode reported it.
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

#[cfg(windows)]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

// The live tests count every process mux-agent starts.
fn audit(path: &Path) -> io::Result<()> {
    if cfg!(feature = "live")
        && let Some(dir) = std::env::var_os("MUX_IT_DIR")
    {
        audit_to(Path::new(&dir), path)?;
    }
    Ok(())
}

fn audit_to(dir: &Path, path: &Path) -> io::Result<()> {
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("spawned.log"))?;
    // One write, so concurrent callers' lines do not interleave.
    log.write_all(format!("{}\n", path.display()).as_bytes())
}

/// The board's feed (spec A decision 3): what one wait on a `streamed` child gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Got {
    /// One line of stdout, without its line ending.
    Line(String),
    /// Nothing within the wait.
    Quiet,
    /// The feed is over; the caller cancels it.
    End(End),
}

/// Why a `streamed` feed ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// Stdout closed.
    Eof,
    /// The child exited (a grandchild may still hold stdout).
    Exited,
    /// More than `STREAM_LINES` lines waited, or one line passed `LINE_MAX`: lines were lost.
    Full,
}

/// Lines a `streamed` feed holds before it counts as `Full`.
pub const STREAM_LINES: usize = 10_000;
/// The longest line a `streamed` feed reads (a snapshot of many terminals is one line).
pub const LINE_MAX: usize = 64 << 20;
// How long the reader waits before it looks at its stop flag again; bounds a cancel's join.
const READ_POLL: Duration = Duration::from_millis(500);
const ENDED_EOF: u8 = 1;
const ENDED_FULL: u8 = 2;

/// A child started for its stdout lines, read by one thread that never waits for EOF. Its stdin is a pipe held here:
/// a guard child (`guarded`) ends its own child when this handle goes, however this process ends. Every process it
/// starts sits in its process group (Unix) or kill-on-close job, joined at creation (Windows), so `cancel` ends them
/// all. Dropping it cancels it.
pub struct Streamed {
    child: StreamChild,
    lines: std::sync::mpsc::Receiver<String>,
    ended: std::sync::Arc<std::sync::atomic::AtomicU8>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    reader: Option<std::thread::JoinHandle<()>>,
    done: bool,
    code: Option<i32>,
}

impl Streamed {
    pub fn pid(&self) -> u32 {
        self.child.pid()
    }

    /// The next line, or `Quiet` after `wait`, or why the feed ended. Lines already read come before an end, except
    /// `Full`, which comes at once: what follows it is not the feed any more.
    pub fn next(&mut self, wait: Duration) -> Got {
        use std::sync::atomic::Ordering;
        use std::sync::mpsc::RecvTimeoutError;
        if self.ended.load(Ordering::SeqCst) == ENDED_FULL {
            return Got::End(End::Full);
        }
        match self.lines.recv_timeout(wait) {
            Ok(line) => Got::Line(line),
            Err(RecvTimeoutError::Disconnected) => match self.ended.load(Ordering::SeqCst) {
                ENDED_FULL => Got::End(End::Full),
                ENDED_EOF => Got::End(End::Eof),
                // The reader stopped without a reason: only a cancel stops it.
                _ => Got::End(End::Eof),
            },
            Err(RecvTimeoutError::Timeout) => {
                if self.ended.load(Ordering::SeqCst) == ENDED_FULL {
                    Got::End(End::Full)
                } else if self.child.exited() {
                    // Lines it wrote before it exited are still read first.
                    match self.lines.recv_timeout(Duration::from_millis(50)) {
                        Ok(line) => Got::Line(line),
                        Err(_) => Got::End(End::Exited),
                    }
                } else {
                    Got::Quiet
                }
            }
        }
    }

    /// Whether every process this feed started is still inside its job (Windows), checked before each cancel; always
    /// true on Unix, where the process group needs no check.
    pub fn contained(&self) -> bool {
        self.child.contained()
    }

    /// Windows: the pids in this feed's job (the guard, `hc events`, and what they started); Unix: none.
    pub fn job_pids(&self) -> Vec<u32> {
        self.child.job_pids()
    }

    /// Ends the feed: the stop flag, then the whole group or job (never anything outside it), the child reaped, the
    /// reader joined. Returns within about `READ_POLL` plus the kill, even when a process outside the group holds
    /// stdout open.
    pub fn cancel(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        self.code = self.child.kill();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

impl Streamed {
    /// The child's exit code, once `cancel` reaped it: its own code when it had exited, else that of the kill.
    pub fn exit_code(&self) -> Option<i32> {
        self.code
    }
}

impl Drop for Streamed {
    fn drop(&mut self) {
        self.cancel();
    }
}

// What the reader does with one chunk of stdout: whole lines to the channel; false once the feed is lost.
fn take_lines(
    pending: &mut Vec<u8>,
    chunk: &[u8],
    tx: &std::sync::mpsc::SyncSender<String>,
) -> bool {
    pending.extend_from_slice(chunk);
    while let Some(at) = pending.iter().position(|b| *b == b'\n') {
        let mut line: Vec<u8> = pending.drain(..=at).collect();
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if tx
            .try_send(String::from_utf8_lossy(&line).into_owned())
            .is_err()
        {
            return false;
        }
    }
    pending.len() <= LINE_MAX
}

/// Starts `path args` with exactly the environment `env` (nothing inherited), stdin a pipe this handle holds, stdout
/// read line by line, stderr drained and dropped.
pub fn streamed(
    path: &Path,
    args: &[&str],
    env: &[(std::ffi::OsString, std::ffi::OsString)],
) -> io::Result<Streamed> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU8};
    audit(path)?;
    let (tx, lines) = std::sync::mpsc::sync_channel(STREAM_LINES);
    let ended = Arc::new(AtomicU8::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (mut child, pipes) = StreamChild::start(path, args, env)?;
    let (e, s) = (ended.clone(), stop.clone());
    // A reader that cannot start leaves nothing running: the child is ended and reaped, and the call fails.
    let reader = match std::thread::Builder::new().spawn(move || read_feed(pipes, tx, e, s)) {
        Ok(reader) => reader,
        Err(error) => {
            child.kill();
            return Err(error);
        }
    };
    Ok(Streamed {
        child,
        lines,
        ended,
        stop,
        reader: Some(reader),
        done: false,
        code: None,
    })
}

#[cfg(unix)]
struct StreamChild(Child);

#[cfg(unix)]
type FeedPipes = (std::process::ChildStdout, std::process::ChildStderr);

#[cfg(unix)]
impl StreamChild {
    fn start(
        path: &Path,
        args: &[&str],
        env: &[(std::ffi::OsString, std::ffi::OsString)],
    ) -> io::Result<(Self, FeedPipes)> {
        let mut command = Command::new(path);
        command
            .args(args)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(home) = child_home(Some(env)) {
            command.current_dir(home);
        }
        own_group(&mut command);
        let mut child = {
            let _alone = alone();
            command.spawn()?
        };
        let out = child.stdout.take().expect("stdout was requested");
        let err = child.stderr.take().expect("stderr was requested");
        Ok((StreamChild(child), (out, err)))
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn exited(&mut self) -> bool {
        exited(&mut self.0).unwrap_or(true)
    }

    fn contained(&self) -> bool {
        true
    }

    fn job_pids(&self) -> Vec<u32> {
        Vec::new()
    }

    // The group while the child is unreaped, so its id names no one else's; then reaped, its code kept. Stdin
    // closes with it.
    fn kill(&mut self) -> Option<i32> {
        // SAFETY: the group is the unreaped child's own, so its id cannot name anyone else's group yet.
        unsafe { libc::killpg(self.0.id() as libc::pid_t, libc::SIGKILL) };
        let code = self.0.wait().ok().map(exit_code);
        drop(self.0.stdin.take());
        code
    }
}

#[cfg(unix)]
fn read_feed(
    (out, err): FeedPipes,
    tx: std::sync::mpsc::SyncSender<String>,
    ended: std::sync::Arc<std::sync::atomic::AtomicU8>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::os::fd::AsRawFd;
    use std::sync::atomic::Ordering;
    let (mut out, mut err) = (out, err);
    let mut fds = [
        libc::pollfd {
            fd: out.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: err.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut pending = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    while !stop.load(Ordering::SeqCst) {
        // SAFETY: two live pollfds; a negative fd is skipped by poll.
        let ready =
            unsafe { libc::poll(fds.as_mut_ptr(), 2, READ_POLL.as_millis() as libc::c_int) };
        if ready < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            ended.store(ENDED_EOF, Ordering::SeqCst);
            return;
        }
        if fds[1].fd >= 0 && fds[1].revents != 0 {
            // Stderr is drained so the child never blocks on it; what it says is dropped.
            match err.read(&mut buf) {
                Ok(0) | Err(_) => fds[1].fd = -1,
                Ok(_) => {}
            }
        }
        if fds[0].revents != 0 {
            match out.read(&mut buf) {
                Ok(0) => {
                    ended.store(ENDED_EOF, Ordering::SeqCst);
                    return;
                }
                Ok(n) => {
                    if !take_lines(&mut pending, &buf[..n], &tx) {
                        ended.store(ENDED_FULL, Ordering::SeqCst);
                        return;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    ended.store(ENDED_EOF, Ordering::SeqCst);
                    return;
                }
            }
        }
    }
}

#[cfg(windows)]
mod win_stream {
    //! `streamed` on Windows: CreateProcessW with the child already in a kill-on-close job
    //! (PROC_THREAD_ATTRIBUTE_JOB_LIST) and only its three standard handles inherited (HANDLE_LIST); stdout and
    //! stderr are overlapped pipes, so the reader waits on them and a stop event together and never on a blocked read.
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    use windows_sys::Win32::Foundation::{
        ERROR_IO_PENDING, GENERIC_WRITE, GetLastError, HANDLE, HANDLE_FLAG_INHERIT,
        INVALID_HANDLE_VALUE, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
        PIPE_ACCESS_INBOUND, ReadFile,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Pipes::{
        CreateNamedPipeW, CreatePipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateEventW, CreateProcessW,
        DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE,
        InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
        STARTF_USESTDHANDLES, STARTUPINFOEXW, SetEvent, TerminateProcess, WaitForMultipleObjects,
        WaitForSingleObject,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn check(ok: i32) -> io::Result<()> {
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh handle nothing else owns.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    /// One argument quoted as CommandLineToArgvW and the CRT read it back.
    pub(crate) fn quote(arg: &str, out: &mut String) {
        if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
            out.push_str(arg);
            return;
        }
        out.push('"');
        let mut slashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => slashes += 1,
                '"' => {
                    out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                    out.push('"');
                    slashes = 0;
                }
                _ => {
                    out.extend(std::iter::repeat_n('\\', slashes));
                    out.push(c);
                    slashes = 0;
                }
            }
        }
        out.extend(std::iter::repeat_n('\\', slashes * 2));
        out.push('"');
    }

    pub(crate) fn command_line(path: &Path, args: &[&str]) -> String {
        let mut line = String::new();
        quote(&path.to_string_lossy(), &mut line);
        for arg in args {
            line.push(' ');
            quote(arg, &mut line);
        }
        line
    }

    /// A Unicode environment block, sorted by name without case as Windows expects, doubly terminated.
    pub(crate) fn env_block(env: &[(std::ffi::OsString, std::ffi::OsString)]) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        let mut pairs: Vec<&(std::ffi::OsString, std::ffi::OsString)> = env.iter().collect();
        pairs.sort_by_key(|(k, _)| k.to_string_lossy().to_uppercase());
        let mut block: Vec<u16> = Vec::new();
        for (k, v) in pairs {
            // As the OS has them: wide strings, never through UTF-8.
            block.extend(k.encode_wide());
            block.push(u16::from(b'='));
            block.extend(v.encode_wide());
            block.push(0);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        block
    }

    // A pipe whose read end is overlapped and ours alone, and whose write end the child inherits.
    fn out_pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = wide(&format!(
            r"\\.\pipe\mux-agent-feed-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            crate::util::hex_id().unwrap_or_default()
        ));
        // SAFETY: a valid name; default security; the handle is checked.
        let read = owned(unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 * 1024,
                64 * 1024,
                0,
                std::ptr::null(),
            )
        })?;
        let inherit = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        // SAFETY: the pipe just created; the attributes live for the call.
        let write = owned(unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_WRITE,
                0,
                &inherit,
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        })?;
        Ok((read, write))
    }

    // The child's stdin: its read end inherited, the write end ours (never inheritable, so only we hold it open).
    fn in_pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
        let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: out-pointers for two handles; no inheritance yet.
        check(unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) })?;
        let (read, write) = (owned(read)?, owned(write)?);
        // SAFETY: a live handle of ours.
        check(unsafe {
            SetHandleInformation(
                read.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        })?;
        Ok((read, write))
    }

    fn kill_on_close_job() -> io::Result<OwnedHandle> {
        // SAFETY: an anonymous job with default security.
        let job = owned(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) })?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: one JOBOBJECT_EXTENDED_LIMIT_INFORMATION of the size passed.
        check(unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        })?;
        Ok(job)
    }

    pub struct Child {
        process: OwnedHandle,
        job: OwnedHandle,
        stdin: Option<OwnedHandle>,
        pid: u32,
        reaped: bool,
    }

    pub struct Pipes {
        out: OwnedHandle,
        err: OwnedHandle,
        stop: OwnedHandle,
    }

    // SAFETY: plain kernel handles, used from one thread at a time.
    unsafe impl Send for Pipes {}

    impl Child {
        pub fn start(
            path: &Path,
            args: &[&str],
            env: &[(std::ffi::OsString, std::ffi::OsString)],
        ) -> io::Result<(Child, Pipes)> {
            let job = kill_on_close_job()?;
            // From the first inheritable handle to the last one closed: no other child starts in between.
            let alone = super::alone();
            let (stdin_read, stdin_write) = in_pipe()?;
            let (out_read, out_write) = out_pipe()?;
            let (err_read, err_write) = out_pipe()?;
            // SAFETY: a manual-reset event, initially clear.
            let stop = owned(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) })?;

            let handles: [HANDLE; 3] = [
                stdin_read.as_raw_handle(),
                out_write.as_raw_handle(),
                err_write.as_raw_handle(),
            ];
            let jobs: [HANDLE; 1] = [job.as_raw_handle()];
            let mut size = 0usize;
            // SAFETY: the documented size query; it fails with the size set.
            unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 2, 0, &mut size) };
            let mut storage = vec![0u8; size];
            let list: LPPROC_THREAD_ATTRIBUTE_LIST = storage.as_mut_ptr().cast();
            // SAFETY: a buffer of the size asked for.
            check(unsafe { InitializeProcThreadAttributeList(list, 2, 0, &mut size) })?;
            struct List(LPPROC_THREAD_ATTRIBUTE_LIST);
            impl Drop for List {
                fn drop(&mut self) {
                    // SAFETY: initialised above, deleted once.
                    unsafe { DeleteProcThreadAttributeList(self.0) };
                }
            }
            let list = List(list);
            // SAFETY: `handles` and `jobs` outlive CreateProcessW below.
            check(unsafe {
                UpdateProcThreadAttribute(
                    list.0,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    handles.as_ptr().cast(),
                    size_of_val(&handles),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            })?;
            // SAFETY: as above.
            check(unsafe {
                UpdateProcThreadAttribute(
                    list.0,
                    0,
                    PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                    jobs.as_ptr().cast(),
                    size_of_val(&jobs),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            })?;
            let mut info = STARTUPINFOEXW::default();
            info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            info.StartupInfo.hStdInput = handles[0];
            info.StartupInfo.hStdOutput = handles[1];
            info.StartupInfo.hStdError = handles[2];
            info.lpAttributeList = list.0;
            let application = wide(&path.to_string_lossy());
            let mut line = wide(&command_line(path, args));
            let mut block = env_block(env);
            let cwd = super::child_home(Some(env)).map(|h| wide(&h.to_string_lossy()));
            let mut process = PROCESS_INFORMATION::default();
            // SAFETY: every pointer is live for the call; the command line buffer is writable as required.
            check(unsafe {
                CreateProcessW(
                    application.as_ptr(),
                    line.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
                    block.as_mut_ptr().cast(),
                    cwd.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
                    &info.StartupInfo,
                    &mut process,
                )
            })?;
            drop(list);
            // SAFETY: CreateProcessW's handles are ours to own.
            let process_handle = unsafe { OwnedHandle::from_raw_handle(process.hProcess) };
            drop(unsafe { OwnedHandle::from_raw_handle(process.hThread) });
            // The child's ends are closed here, so only the child (and what it starts) holds them.
            drop((stdin_read, out_write, err_write));
            drop(alone);
            Ok((
                Child {
                    process: process_handle,
                    job,
                    stdin: Some(stdin_write),
                    pid: process.dwProcessId,
                    reaped: false,
                },
                Pipes {
                    out: out_read,
                    err: err_read,
                    stop,
                },
            ))
        }

        pub fn pid(&self) -> u32 {
            self.pid
        }

        pub fn exited(&mut self) -> bool {
            // SAFETY: a live process handle.
            let state = unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) };
            state != WAIT_TIMEOUT
        }

        pub fn contained(&self) -> bool {
            let mut inside = 0;
            // SAFETY: live process and job handles.
            let ok = unsafe {
                IsProcessInJob(
                    self.process.as_raw_handle(),
                    self.job.as_raw_handle(),
                    &mut inside,
                )
            };
            ok != 0 && inside != 0
        }

        pub fn job_pids(&self) -> Vec<u32> {
            use windows_sys::Win32::System::JobObjects::{
                JOBOBJECT_BASIC_PROCESS_ID_LIST, JobObjectBasicProcessIdList,
                QueryInformationJobObject,
            };
            // Room for 64 pids after the two counts.
            #[repr(C)]
            struct List {
                head: JOBOBJECT_BASIC_PROCESS_ID_LIST,
                more: [usize; 63],
            }
            let mut list = List {
                head: Default::default(),
                more: [0; 63],
            };
            // SAFETY: a live job handle and a buffer of the size passed.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.job.as_raw_handle(),
                    JobObjectBasicProcessIdList,
                    (&raw mut list).cast(),
                    size_of::<List>() as u32,
                    std::ptr::null_mut(),
                )
            } != 0;
            if !ok {
                return Vec::new();
            }
            let n = (list.head.NumberOfProcessIdsInList as usize).min(64);
            let first = list.head.ProcessIdList[0];
            std::iter::once(first)
                .chain(list.more.iter().copied())
                .take(n)
                .map(|p| p as u32)
                .collect()
        }

        pub fn kill(&mut self, stop: &super::StopSignal) -> Option<i32> {
            stop.set();
            if !self.reaped {
                // SAFETY: live job and process handles; 1 is the exit code.
                unsafe {
                    TerminateJobObject(self.job.as_raw_handle(), 1);
                    TerminateProcess(self.process.as_raw_handle(), 1);
                    WaitForSingleObject(self.process.as_raw_handle(), INFINITE);
                }
                self.reaped = true;
            }
            drop(self.stdin.take());
            let mut code = 0u32;
            // SAFETY: a live process handle, its process ended.
            (unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) } != 0)
                .then_some(code as i32)
        }

        pub fn stop_signal(pipes: &Pipes) -> super::StopSignal {
            // SAFETY: duplicating our own event handle for the canceller.
            super::StopSignal(pipes.stop.try_clone().ok())
        }
    }

    // A read of up to 64 KiB, posted or done.
    struct Pending {
        overlapped: Box<OVERLAPPED>,
        buf: Vec<u8>,
        posted: bool,
        open: bool,
    }

    impl Pending {
        fn new() -> io::Result<Pending> {
            // SAFETY: a manual-reset event, initially clear.
            let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if event.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut overlapped: Box<OVERLAPPED> = Box::default();
            overlapped.hEvent = event;
            Ok(Pending {
                overlapped,
                buf: vec![0; 64 * 1024],
                posted: false,
                open: true,
            })
        }

        // Posts a read; a read that finished at once still completes through the event.
        fn post(&mut self, pipe: HANDLE) {
            // SAFETY: the buffer and OVERLAPPED stay in place (boxed, owned here) until the read completes or is
            // cancelled and collected in `finish`.
            let ok = unsafe {
                ReadFile(
                    pipe,
                    self.buf.as_mut_ptr(),
                    self.buf.len() as u32,
                    std::ptr::null_mut(),
                    &mut *self.overlapped,
                )
            };
            if ok != 0 {
                // Done at once: its event need not be set by the system, so it is set here and the wait sees it.
                self.posted = true;
                // SAFETY: the event created in `new`.
                unsafe { SetEvent(self.overlapped.hEvent) };
            // SAFETY: plain call.
            } else if unsafe { GetLastError() } == ERROR_IO_PENDING {
                self.posted = true;
            } else {
                self.open = false;
            }
        }

        // The bytes a completed read gave; None when the pipe is over.
        fn collect(&mut self, pipe: HANDLE) -> Option<usize> {
            self.posted = false;
            let mut n = 0;
            // SAFETY: the OVERLAPPED of the completed read.
            let ok = unsafe { GetOverlappedResult(pipe, &*self.overlapped, &mut n, 0) };
            if ok == 0 {
                self.open = false;
                return None;
            }
            Some(n as usize)
        }

        // A posted read cancelled and waited for, so its buffer is never written after it is freed.
        fn finish(&mut self, pipe: HANDLE) {
            if self.posted {
                let mut n = 0;
                // SAFETY: the read posted on `pipe` with this OVERLAPPED; waiting collects its end.
                unsafe {
                    CancelIoEx(pipe, &*self.overlapped);
                    GetOverlappedResult(pipe, &*self.overlapped, &mut n, 1);
                }
                self.posted = false;
            }
        }
    }

    impl Drop for Pending {
        fn drop(&mut self) {
            // `finish` ran for every posted read before a Pending goes (the read loop collects both), so the event
            // is unused here. SAFETY: the event created in `new`, closed once.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.overlapped.hEvent) };
        }
    }

    pub fn read(
        pipes: Pipes,
        tx: std::sync::mpsc::SyncSender<String>,
        ended: std::sync::Arc<std::sync::atomic::AtomicU8>,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        let handles = [pipes.out.as_raw_handle(), pipes.err.as_raw_handle()];
        let (Ok(out), Ok(err)) = (Pending::new(), Pending::new()) else {
            ended.store(super::ENDED_EOF, Ordering::SeqCst);
            return;
        };
        let mut reads = [out, err];
        let mut pending = Vec::new();
        let outcome = 'feed: loop {
            for (i, r) in reads.iter_mut().enumerate() {
                if r.open && !r.posted {
                    r.post(handles[i]);
                }
            }
            if !reads[0].open {
                break 'feed super::ENDED_EOF;
            }
            if stop.load(Ordering::SeqCst) {
                break 'feed 0;
            }
            let mut wait: Vec<HANDLE> =
                vec![pipes.stop.as_raw_handle(), reads[0].overlapped.hEvent];
            if reads[1].posted {
                wait.push(reads[1].overlapped.hEvent);
            }
            // SAFETY: live event handles.
            let got = unsafe {
                WaitForMultipleObjects(
                    wait.len() as u32,
                    wait.as_ptr(),
                    0,
                    super::READ_POLL.as_millis() as u32,
                )
            };
            if got == WAIT_TIMEOUT || got == WAIT_OBJECT_0 {
                continue;
            }
            let index = (got - WAIT_OBJECT_0) as usize - 1;
            if index > 1 {
                break 'feed super::ENDED_EOF;
            }
            match reads[index].collect(handles[index]) {
                None if index == 0 => break 'feed super::ENDED_EOF,
                None => {}
                Some(n)
                    if index == 0 && !super::take_lines(&mut pending, &reads[0].buf[..n], &tx) =>
                {
                    break 'feed super::ENDED_FULL;
                }
                Some(_) => {}
            }
        };
        for (i, r) in reads.iter_mut().enumerate() {
            r.finish(handles[i]);
        }
        if outcome != 0 {
            ended.store(outcome, Ordering::SeqCst);
        }
    }

    /// Test only: the reader's pipes with their write ends kept by the caller.
    #[cfg(test)]
    pub fn test_pipes() -> io::Result<(Pipes, (OwnedHandle, OwnedHandle))> {
        let (out_read, out_write) = out_pipe()?;
        let (err_read, err_write) = out_pipe()?;
        // SAFETY: a manual-reset event, initially clear.
        let stop = owned(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) })?;
        Ok((
            Pipes {
                out: out_read,
                err: err_read,
                stop,
            },
            (out_write, err_write),
        ))
    }

    pub fn signal(event: &OwnedHandle) {
        // SAFETY: a live event handle.
        unsafe { SetEvent(event.as_raw_handle()) };
    }

    use windows_sys::Win32::System::Threading::UpdateProcThreadAttribute;
}

/// The reader's stop event on Windows (nothing on Unix): set by `cancel` so a waiting reader wakes at once.
#[cfg(windows)]
pub struct StopSignal(Option<std::os::windows::io::OwnedHandle>);

#[cfg(windows)]
impl StopSignal {
    pub(crate) fn set(&self) {
        if let Some(event) = &self.0 {
            win_stream::signal(event);
        }
    }
}

#[cfg(windows)]
struct StreamChild(win_stream::Child, StopSignal);

#[cfg(windows)]
type FeedPipes = win_stream::Pipes;

#[cfg(windows)]
impl StreamChild {
    fn start(
        path: &Path,
        args: &[&str],
        env: &[(std::ffi::OsString, std::ffi::OsString)],
    ) -> io::Result<(Self, FeedPipes)> {
        let (child, pipes) = win_stream::Child::start(path, args, env)?;
        let stop = win_stream::Child::stop_signal(&pipes);
        Ok((StreamChild(child, stop), pipes))
    }

    fn pid(&self) -> u32 {
        self.0.pid()
    }

    fn exited(&mut self) -> bool {
        self.0.exited()
    }

    fn job_pids(&self) -> Vec<u32> {
        self.0.job_pids()
    }

    fn contained(&self) -> bool {
        self.0.contained()
    }

    fn kill(&mut self) -> Option<i32> {
        self.0.kill(&self.1)
    }
}

#[cfg(windows)]
fn read_feed(
    pipes: FeedPipes,
    tx: std::sync::mpsc::SyncSender<String>,
    ended: std::sync::Arc<std::sync::atomic::AtomicU8>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    win_stream::read(pipes, tx, ended, stop)
}

/// The guard `streamed` starts (`mux-agent feed-guard -- <program> <args>`): runs the program with stdin closed and
/// this process's stdout and stderr, in this process's group (Unix) or job (Windows, which every child joins at
/// creation), and waits on both its stdin and the program. Stdin at its end (the board is gone, however it ended):
/// the program is killed and reaped, then 0. The program exited: its code, at once, so the board sees it at once.
pub fn guarded(path: &Path, args: &[String], clock: &dyn crate::ctx::Clock) -> io::Result<i32> {
    audit(path)?;
    let mut command = Command::new(path);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    // The guard has no console (CREATE_NO_WINDOW): without the same flag, its console child would get a window.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    // The watch on stdin first: a thread that cannot start leaves nothing started, never a feed with no guard.
    let (tx, gone) = std::sync::mpsc::channel::<()>();
    std::thread::Builder::new().spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = [0u8; 4096];
        // Any byte is ignored; the end of the pipe, or an error reading it, is the board gone.
        while matches!(stdin.read(&mut buf), Ok(n) if n > 0) {}
        let _ = tx.send(());
    })?;
    let mut child = {
        let _alone = alone();
        command.spawn()?
    };
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(exit_code(status));
        }
        if gone.try_recv().is_ok() {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(0);
        }
        clock.sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;
    use std::path::PathBuf;
    use std::process::Command as Std;

    // Every probe runs the test binary on one ignored test of its own, which acts only when it finds this marker
    // among its arguments, so a bare `--ignored` run passes over them.
    const PROBE: &str = "mux-spawn-probe";

    fn probing() -> bool {
        std::env::args().any(|a| a == PROBE)
    }

    // The argument after the marker, when the caller passed one.
    fn probe_arg() -> PathBuf {
        let args: Vec<String> = std::env::args().collect();
        let at = args.iter().position(|a| a == PROBE).unwrap();
        PathBuf::from(&args[at + 1])
    }

    fn me() -> PathBuf {
        std::env::current_exe().unwrap()
    }

    fn probe_args(test: &str, extra: &[&str]) -> Vec<String> {
        let mut args: Vec<String> = [
            &format!("spawn::tests::{test}"),
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
            PROBE,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        args.extend(extra.iter().map(|s| s.to_string()));
        args
    }

    // `captured` on one probe of this binary.
    fn probe(test: &str, extra: &[&str], timeout: Duration) -> io::Result<Out> {
        let args = probe_args(test, extra);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        captured(&me(), &args, timeout)
    }

    #[test]
    #[ignore = "a probe the spawn tests start"]
    fn probe_report() {
        if !probing() {
            return;
        }
        let mut input = Vec::new();
        let read = io::stdin().read_to_end(&mut input);
        let cwd = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        // From a fresh line: libtest's "test ... " prefix precedes it.
        let report = format!(
            "\nSTDIN {:?} {:?}\nGONE {:?}\nKEPT {:?}\nCWD {:?}\nTEXT h\u{e9}llo \u{4e2d}\n",
            read.is_ok(),
            String::from_utf8_lossy(&input),
            std::env::var_os("MUX_SPAWN_GONE"),
            std::env::var_os("MUX_SPAWN_KEPT"),
            cwd,
        );
        io::stdout().write_all(report.as_bytes()).unwrap();
        io::stdout().flush().unwrap();
        io::stderr().write_all(b"ERR\xff\n").unwrap();
        io::stderr().flush().unwrap();
        std::process::exit(7);
    }

    #[test]
    #[ignore = "a probe the spawn tests start"]
    fn probe_drain() {
        if !probing() {
            return;
        }
        // 1 MiB to each stream, stderr first: far past a pipe's buffer.
        io::stderr().write_all(&[b'E'; 1 << 20]).unwrap();
        io::stdout().write_all(&[b'O'; 1 << 20]).unwrap();
        io::stdout().flush().unwrap();
    }

    #[test]
    #[ignore = "a probe the spawn tests start"]
    fn probe_tree() {
        if !probing() {
            return;
        }
        // A descendant, so only a tree kill reaches it; its pid goes to the given folder. With "inherit" it holds
        // this probe's stdout and stderr, the call's pipes, else stdio of its own.
        let dir = probe_arg();
        let inherit = std::env::args().any(|a| a == "inherit");
        let stdio = || {
            if inherit {
                Stdio::inherit()
            } else {
                Stdio::null()
            }
        };
        let mut child = Std::new(me())
            .args(probe_args("probe_sleep", &[]))
            .stdin(Stdio::null())
            .stdout(stdio())
            .stderr(stdio())
            .spawn()
            .unwrap();
        let temp = dir.join("pid.tmp");
        std::fs::write(&temp, child.id().to_string()).unwrap();
        std::fs::rename(&temp, dir.join("pid")).unwrap();
        // Its 30 s sleep holds this probe too, until the tree is killed.
        child.wait().unwrap();
    }

    #[test]
    #[ignore = "a probe the spawn tests start"]
    fn probe_sleep() {
        if probing() {
            std::thread::sleep(Duration::from_secs(30));
        }
    }

    #[cfg(unix)]
    fn alive(pid: u32) -> bool {
        // SAFETY: kill with signal 0 only probes the pid.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    #[cfg(windows)]
    fn alive(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
        };
        // SAFETY: plain open; null when the process is gone.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return false;
        }
        // SAFETY: a live handle, closed once below.
        let running = unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT;
        // SAFETY: the handle opened above.
        unsafe { CloseHandle(handle) };
        running
    }

    #[test]
    fn hc_session_unchanged() {
        for session in [None, Some(""), Some("private 1a")] {
            let mut cmd = Std::new(me());
            cmd.args([
                "spawn::tests::hc_session_parent",
                "--exact",
                "--ignored",
                "--nocapture",
            ]);
            if let Some(s) = session {
                cmd.env("HC_SESSION", s);
            } else {
                cmd.env_remove("HC_SESSION");
            }
            let out = cmd.output().unwrap();
            assert!(out.status.success());
            assert!(
                String::from_utf8_lossy(&out.stdout).contains(&format!("HC_SESSION={session:?}")),
                "capture lost HC_SESSION"
            );
        }
    }

    #[test]
    #[ignore = "a child of hc_session_unchanged"]
    fn hc_session_parent() {
        let args = probe_args("hc_session_probe", &[]);
        let argv: Vec<_> = args.iter().map(String::as_str).collect();
        let out =
            crate::hc::Hc::captured(&crate::hc::NativeHc, &me(), &argv, Duration::from_secs(5))
                .unwrap();
        assert_eq!(out.code, 0);
        print!("{}", out.stdout);
    }

    #[test]
    #[ignore = "a probe the spawn tests start"]
    fn hc_session_probe() {
        if probing() {
            println!("HC_SESSION={:?}", std::env::var_os("HC_SESSION"));
        }
    }

    #[test]
    fn captured_reports_utf8_code_cwd_and_closed_stdin() {
        let out = probe("probe_report", &[], Duration::from_secs(10)).unwrap();
        assert_eq!(out.code, 7, "{out:?}");
        assert!(out.stdout.contains("STDIN true \"\"\n"), "{}", out.stdout);
        assert!(out.stdout.contains("TEXT héllo 中\n"), "{}", out.stdout);
        // Invalid bytes are replaced.
        assert!(out.stderr.contains("ERR\u{fffd}\n"), "{}", out.stderr);
        let home = std::fs::canonicalize(std::env::home_dir().unwrap()).unwrap();
        assert!(
            out.stdout.contains(&format!("CWD {home:?}\n")),
            "{}",
            out.stdout
        );
    }

    // Windows: a Ctrl-C at the console (sent to every process on it) does not end a captured call; it is the attach's
    // key or nobody's. `take`'s checks (`server status`, `hc get`) run while the person may press it. The driver runs
    // on a console of its own (CREATE_NEW_CONSOLE), so the Ctrl-C it sends reaches nothing outside it.
    #[cfg(windows)]
    #[test]
    fn a_console_ctrl_c_does_not_end_a_captured_call() {
        use std::os::windows::process::CommandExt;
        let out = Std::new(me())
            .args(probe_args("probe_ctrl_c_driver", &[]))
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NEW_CONSOLE)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("\nSENT true\n"),
            "the Ctrl-C was not sent:\n{text}"
        );
        assert!(
            text.contains("\nCALL 0\n"),
            "the captured call was ended:\n{text}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // On its own console: swallows Ctrl-C with its own handler, as `take` does (a handler is not inherited, so its
    // children would get the default action and end), starts a captured call, waits until the child is up, sends a
    // Ctrl-C to the whole console, and reports whether it was sent and the call's exit code. Without the child's own
    // process group the call ends with STATUS_CONTROL_C_EXIT.
    #[cfg(windows)]
    #[test]
    #[ignore = "a probe the spawn tests start"]
    fn probe_ctrl_c_driver() {
        use windows_sys::Win32::System::Console::{
            CTRL_C_EVENT, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler,
        };
        // Counts the Ctrl-C events this driver saw (and swallows them).
        static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        unsafe extern "system" fn swallow(_: u32) -> windows_sys::core::BOOL {
            SEEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            1
        }
        if !probing() {
            return;
        }
        // A process can start with Ctrl-C ignored (a CI runner's child does): then no handler of its own runs, and
        // the event it sends never reaches it. Cleared first, then this driver's own handler.
        // SAFETY: the null handler with FALSE restores normal Ctrl-C handling; `swallow` is valid for the process's life.
        unsafe {
            SetConsoleCtrlHandler(None, 0);
            SetConsoleCtrlHandler(Some(swallow), 1);
        }
        let ready = std::env::temp_dir().join(crate::util::fixture_name("mxc-"));
        let ready_arg = ready.to_string_lossy().into_owned();
        let call = std::thread::spawn(move || {
            let args = probe_args("probe_hold", &[&ready_arg]);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            captured(&me(), &args, Duration::from_secs(20))
        });
        let until = Instant::now() + Duration::from_secs(15);
        while !ready.exists() {
            assert!(Instant::now() < until, "the child never came up");
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: group 0 is every process on this (the driver's own) console.
        let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0) } != 0;
        // The child is let go only once the event has reached this driver too: the console delivers one event to every
        // process attached to it, and a child that was going to end on it ends without waiting for its release. The
        // child is also given a margin to end in after the driver saw it.
        let until = Instant::now() + Duration::from_secs(10);
        while SEEN.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(
                Instant::now() < until,
                "the Ctrl-C never reached the driver"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(1000));
        let mut release = ready.clone().into_os_string();
        release.push(".release");
        std::fs::write(&release, b"").unwrap();
        let code = call.join().unwrap().map_or(-1, |o| o.code);
        let _ = std::fs::remove_file(&ready);
        let _ = std::fs::remove_file(&release);
        println!("\nSENT {sent}\nCALL {code}");
        std::process::exit(0);
    }

    #[test]
    #[ignore = "a probe the spawn tests start"]
    // Says it is up (the file named by its argument), then holds until released (`<file>.release`, or 30 s) and
    // exits 0: alive when the driver sends its Ctrl-C, whatever the scheduling.
    fn probe_hold() {
        if probing() {
            let up = probe_arg();
            std::fs::write(&up, b"up").unwrap();
            let mut release = up.into_os_string();
            release.push(".release");
            let end = Instant::now() + Duration::from_secs(30);
            while Instant::now() < end && !Path::new(&release).exists() {
                std::thread::sleep(Duration::from_millis(10));
            }
            std::process::exit(0);
        }
    }

    #[test]
    fn captured_env_passes_exactly_the_given_environment() {
        let mut env: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
            .filter(|(k, _)| k != "MUX_SPAWN_KEPT")
            .collect();
        env.push(("MUX_SPAWN_KEPT".into(), "given".into()));
        let args = probe_args("probe_report", &[]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = captured_env(&me(), &args, Duration::from_secs(10), &env).unwrap();
        assert!(
            out.stdout.contains("KEPT Some(\"given\")\n"),
            "{}",
            out.stdout
        );
        assert!(out.stdout.contains("GONE None\n"), "{}", out.stdout);
    }

    // A child given an exact environment starts in that environment's home, never this process's: a private HOME
    // (USERPROFILE on Windows) is its working folder too.
    #[test]
    fn captured_env_starts_the_child_in_its_own_home() {
        let tmp = TempDir::new();
        let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let mut env: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
            .filter(|(k, _)| !k.to_string_lossy().eq_ignore_ascii_case(home))
            .collect();
        env.push((home.into(), tmp.path().into()));
        let args = probe_args("probe_report", &[]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = captured_env(&me(), &args, Duration::from_secs(10), &env).unwrap();
        let want = std::fs::canonicalize(tmp.path()).unwrap();
        assert!(
            out.stdout.contains(&format!("CWD {want:?}\n")),
            "{}",
            out.stdout
        );
    }

    #[test]
    fn captured_drains_both_pipes_past_their_buffers() {
        let out = probe("probe_drain", &[], Duration::from_secs(10)).unwrap();
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout.matches('O').count(), 1 << 20);
        assert_eq!(out.stderr.matches('E').count(), 1 << 20);
    }

    #[test]
    fn captured_stdin_is_closed_even_when_ours_stays_open() {
        // In a process whose stdin is a pipe held open with data in it: a child that inherited it would read the
        // data and then wait for more, so the call would time out.
        let mut child = Std::new(me())
            .args([
                "spawn::tests::stdin_held_child",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"OPEN\n").unwrap();
        stdin.flush().unwrap();
        let mut stdout = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut stdout)
            .unwrap();
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        child.wait().unwrap();
        drop(stdin);
        assert!(
            stdout.contains("HELD STDIN true \"\""),
            "{stdout}\n{stderr}"
        );
    }

    #[test]
    #[ignore = "a child of captured_stdin_is_closed_even_when_ours_stays_open"]
    fn stdin_held_child() {
        match probe("probe_report", &[], Duration::from_secs(5)) {
            Ok(out) => {
                let line = out.stdout.lines().find(|l| l.starts_with("STDIN"));
                println!("HELD {}", line.unwrap_or("none"));
            }
            Err(error) => println!("HELD error {error}"),
        }
    }

    // The start path makes no job and kills only its client: a descendant (a core the start launched) outlives both
    // the call's end and its timeout.
    #[test]
    fn a_start_call_leaves_what_it_started_running() {
        let dir = TempDir::new();
        let args = probe_args("probe_tree", &[dir.path().to_str().unwrap()]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let env: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os().collect();
        let error = captured_start(&me(), &args, Duration::from_millis(1500), &env).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let pid: u32 = std::fs::read_to_string(dir.path().join("pid"))
            .expect("the probe started its descendant in time")
            .trim()
            .parse()
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let survived = alive(pid);
        // The descendant is the test's to end.
        #[cfg(unix)]
        // SAFETY: the sleeper this test's probe started.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
        #[cfg(windows)]
        {
            let _ = Std::new("taskkill")
                .args(["/F", "/PID", &pid.to_string()])
                .output();
        }
        assert!(survived, "a start call's timeout ended what it started");
    }

    #[test]
    fn captured_timeout_kills_the_tree_and_errs() {
        // The descendant proves the whole tree is killed (MuxAgents.ps1:283, Kill($true)), not just the child.
        timeout_kills_tree(false);
    }

    #[test]
    fn captured_timeout_returns_while_a_descendant_holds_the_pipes() {
        // The descendant holds the writers of both pipes: the call still ends within the timeout and a small bound.
        timeout_kills_tree(true);
    }

    fn timeout_kills_tree(inherit: bool) {
        let dir = TempDir::new();
        let mut extra = vec![dir.path().to_str().unwrap()];
        if inherit {
            extra.push("inherit");
        }
        let started = Instant::now();
        let error = probe("probe_tree", &extra, Duration::from_millis(1500)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        // 1.5 s, then at most about 1 s of cancels on Windows.
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        let pid: u32 = std::fs::read_to_string(dir.path().join("pid"))
            .expect("the probe started its descendant in time")
            .trim()
            .parse()
            .unwrap();
        let gone = (0..100).any(|_| {
            let alive = alive(pid);
            if alive {
                std::thread::sleep(Duration::from_millis(50));
            }
            !alive
        });
        assert!(gone, "descendant {pid} survived");
    }

    #[test]
    fn attached_env_does_not_change_process_environment() {
        for state in [None, Some("inherited-root")] {
            let mut command = Std::new(me());
            command.args(probe_args("attached_env_parent", &[]));
            if let Some(state) = state {
                command.env("MUX_AGENTS_STATE", state);
            } else {
                command.env_remove("MUX_AGENTS_STATE");
            }
            let out = command.output().unwrap();
            assert!(
                out.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
        }
    }

    #[test]
    #[ignore = "a child of attached_env_does_not_change_process_environment"]
    fn attached_env_parent() {
        if !probing() {
            return;
        }
        let before = std::env::var_os("MUX_AGENTS_STATE");
        let value = format!("leak-probe-{}", crate::util::hex_id().unwrap());
        let code = attached_env(
            &me(),
            &probe_args("probe_report", &[]),
            &[],
            &[("MUX_AGENTS_STATE", &value)],
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(code, 7);
        assert_eq!(std::env::var_os("MUX_AGENTS_STATE"), before);
    }

    #[test]
    fn attached_overlay_is_command_local() {
        let before = std::env::var_os("PATH");
        let c = attached_command(
            Path::new("client"),
            &["literal arg".into()],
            &["CLAUDECODE"],
            &[
                ("PATH", "new-path"),
                ("MUX_AGENTS_STATE", "new-root"),
                ("CLAUDECODE", "remove-me"),
            ],
        );
        let vars: std::collections::BTreeMap<_, _> = c
            .get_envs()
            .map(|(k, v)| (k.to_owned(), v.map(std::ffi::OsStr::to_owned)))
            .collect();
        assert_eq!(
            vars.get(std::ffi::OsStr::new("PATH")),
            Some(&Some("new-path".into()))
        );
        assert_eq!(
            vars.get(std::ffi::OsStr::new("MUX_AGENTS_STATE")),
            Some(&Some("new-root".into()))
        );
        assert_eq!(vars.get(std::ffi::OsStr::new("CLAUDECODE")), Some(&None));
        assert!(!vars.contains_key(std::ffi::OsStr::new("HC_SOCKET")));
        assert_eq!(std::env::var_os("PATH"), before);
    }

    #[test]
    fn attached_inherits_stdio_and_removes_env() {
        let mut child = Std::new(me())
            .args([
                "spawn::tests::attached_child",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("MUX_SPAWN_GONE", "x")
            .env("MUX_SPAWN_KEPT", "y")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Fed and closed, so a child that read the inherited stdin sees exactly this.
        child.stdin.take().unwrap().write_all(b"FED\n").unwrap();
        let out = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stdout.contains("STDIN true \"FED\\n\"\n"), "{stdout}");
        // Removed is absent, not empty.
        assert!(stdout.contains("GONE None\n"), "{stdout}");
        assert!(stdout.contains("KEPT Some(\"y\")\n"), "{stdout}");
        assert!(stderr.contains("ERR"), "{stderr}");
        assert!(stdout.contains("ATTACHED-CODE 7"), "{stdout}");
    }

    #[test]
    #[ignore = "a child of attached_inherits_stdio_and_removes_env"]
    fn attached_child() {
        let code = attached(&me(), &probe_args("probe_report", &[]), &["MUX_SPAWN_GONE"]).unwrap();
        println!("ATTACHED-CODE {code}");
    }

    #[test]
    fn attached_returns_exit_code_and_missing_program_errs() {
        let missing = std::env::temp_dir()
            .join("nonexistent-mux-agent-x")
            .join("x");
        assert!(attached(&missing, &[], &[]).is_err());
        assert!(captured(&missing, &[], Duration::from_secs(5)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn attached_signal_exit_is_128_plus_signal() {
        let run = |script: &str| attached(Path::new("/bin/sh"), &["-c".into(), script.into()], &[]);
        assert_eq!(run("exit 7").unwrap(), 7);
        // A signal leaves as 128 + signal, the code .NET's Process.ExitCode gave the reference.
        assert_eq!(run("kill -9 $$").unwrap(), 137);
    }

    #[cfg(unix)]
    fn open_fds() -> usize {
        // /dev/fd lists this process's descriptors on Linux and macOS; reading it opens one more, every time.
        std::fs::read_dir("/dev/fd").unwrap().count()
    }

    #[cfg(target_os = "macos")]
    fn threads() -> usize {
        let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::zeroed();
        let size = size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: the buffer is one proc_taskinfo of `size` bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        assert_eq!(got, size);
        // SAFETY: zeroed is valid and the call filled it.
        unsafe { info.assume_init() }.pti_threadnum as usize
    }

    #[cfg(target_os = "linux")]
    fn threads() -> usize {
        std::fs::read_dir("/proc/self/task").unwrap().count()
    }

    #[cfg(unix)]
    #[test]
    fn timeout_leaves_no_reader_or_descriptor_behind() {
        // In a process of its own, so other tests' threads and descriptors do not move the counts.
        let out = Std::new(me())
            .args([
                "spawn::tests::timeout_leak_child",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stdout.contains("NO-LEAK"), "{stdout}\n{stderr}");
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "a child of timeout_leaves_no_reader_or_descriptor_behind"]
    fn timeout_leak_child() {
        // `set -m` puts the sleeper in a group of its own, so the timeout's killpg misses it and it keeps both
        // pipes open for 30 s.
        let dir = TempDir::new();
        let pids = dir.path().join("pids");
        let script = format!("set -m; sleep 30 & echo $! >> '{}'; wait", pids.display());
        let baseline = (open_fds(), threads());
        let mut counts = Vec::new();
        for _ in 0..8 {
            let error = captured(
                Path::new("/bin/sh"),
                &["-c", &script],
                Duration::from_millis(200),
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            counts.push((open_fds(), threads()));
        }
        for pid in std::fs::read_to_string(&pids).unwrap().split_whitespace() {
            // SAFETY: SIGKILL to the sleepers this test started.
            unsafe { libc::kill(pid.parse().unwrap(), libc::SIGKILL) };
        }
        assert_eq!(counts, vec![baseline; 8]);
        println!("NO-LEAK");
    }

    // ---- streamed / guarded (spec A decision 3) ----

    fn all_env() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        std::env::vars_os().collect()
    }

    // The test binary as the guard over a probe feed in `mode`, with `extra` after it.
    fn feed(mode: &str, extra: &[&str]) -> Streamed {
        let mut inner = vec![mode];
        inner.extend_from_slice(extra);
        let args = probe_args("probe_guard", &inner);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        streamed(&me(), &args, &all_env()).unwrap()
    }

    // Lines until one starts with `prefix`, skipping libtest's own output.
    fn line_with(s: &mut Streamed, prefix: &str, within: Duration) -> String {
        let until = Instant::now() + within;
        while Instant::now() < until {
            if let Got::Line(l) = s.next(Duration::from_millis(100))
                && let Some(at) = l.find(prefix)
            {
                return l[at..].to_string();
            }
        }
        panic!("no {prefix} line within {within:?}");
    }

    fn pid_after(line: &str) -> u32 {
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    }

    fn gone_within(pid: u32, within: Duration) -> bool {
        let until = Instant::now() + within;
        loop {
            if !alive(pid) {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    #[ignore = "a probe the spawn tests start"]
    fn probe_guard() {
        if !probing() {
            return;
        }
        let args: Vec<String> = std::env::args().collect();
        let at = args.iter().position(|a| a == PROBE).unwrap();
        let inner = probe_args(
            "probe_events",
            &args[at + 1..]
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        );
        let code = guarded(&me(), &inner, &crate::ctx::SystemClock).unwrap();
        std::process::exit(code);
    }

    #[test]
    #[ignore = "a probe the spawn tests start"]
    fn probe_events() {
        if !probing() {
            return;
        }
        let mode = probe_arg();
        let mut out = io::stdout().lock();
        writeln!(out, "\nPID {}", std::process::id()).unwrap();
        out.flush().unwrap();
        match mode.to_str().unwrap() {
            "ordered" => {
                for i in 0..2000 {
                    writeln!(out, "LINE {i}").unwrap();
                }
                out.flush().unwrap();
                std::thread::sleep(Duration::from_secs(30));
            }
            "silent" => std::thread::sleep(Duration::from_secs(60)),
            "heartbeat-exit" => {
                writeln!(out, "HEARTBEAT").unwrap();
                out.flush().unwrap();
                std::process::exit(3);
            }
            "flood" => {
                // Far more lines than the feed holds, never read.
                for i in 0..(STREAM_LINES * 2) {
                    writeln!(out, "FLOOD {i}").unwrap();
                }
                out.flush().unwrap();
                std::thread::sleep(Duration::from_secs(30));
            }
            "grandchild" => {
                // A descendant outside the group (Unix: its own; Windows: the job keeps it) holding stdout and stderr, so no
                // hang-up wakes the reader: only its own timeout and stop flag can.
                // Unix: a plain `sleep`, which writes nothing, so no late output wakes the reader either.
                #[cfg(unix)]
                let mut command = {
                    let mut c = Std::new("/bin/sleep");
                    c.arg("60");
                    c
                };
                #[cfg(windows)]
                let mut command = {
                    let mut c = Std::new(me());
                    c.args(probe_args("probe_sleep", &[]));
                    c
                };
                command
                    .stdin(Stdio::null())
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit());
                #[cfg(unix)]
                {
                    use std::os::unix::process::CommandExt;
                    command.process_group(0);
                }
                // Never waited for: it outlives this probe on purpose, and the test ends it.
                #[allow(clippy::zombie_processes)]
                let child = command.spawn().unwrap();
                writeln!(out, "GRANDCHILD {}", child.id()).unwrap();
                out.flush().unwrap();
                std::thread::sleep(Duration::from_secs(60));
            }
            other => panic!("unknown mode {other}"),
        }
    }

    // A stand-in board: starts the feed, writes the guard's pid, then the feed's, to the folder, then waits.
    #[test]
    #[ignore = "a probe the spawn tests start"]
    fn probe_board() {
        if !probing() {
            return;
        }
        let dir = probe_arg();
        let mut s = feed("silent", &[]);
        let put = |name: &str, pid: u32| {
            std::fs::write(dir.join(format!("{name}.tmp")), pid.to_string()).unwrap();
            std::fs::rename(dir.join(format!("{name}.tmp")), dir.join(name)).unwrap();
        };
        put("guard", s.pid());
        let pid = pid_after(&line_with(&mut s, "PID ", Duration::from_secs(20)));
        put("events", pid);
        std::thread::sleep(Duration::from_secs(60));
    }

    #[test]
    fn streamed_gives_lines_in_order() {
        let mut s = feed("ordered", &[]);
        line_with(&mut s, "PID ", Duration::from_secs(20));
        for i in 0..2000 {
            assert_eq!(
                line_with(&mut s, "LINE ", Duration::from_secs(10)),
                format!("LINE {i}")
            );
        }
        assert!(s.contained());
        s.cancel();
    }

    #[test]
    fn streamed_cancel_returns_while_a_grandchild_holds_stdout() {
        let mut s = feed("grandchild", &[]);
        let grandchild = pid_after(&line_with(&mut s, "GRANDCHILD ", Duration::from_secs(20)));
        assert!(s.contained());
        let started = Instant::now();
        s.cancel();
        assert!(
            started.elapsed() <= Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        // Unix: the grandchild left the group and outlives the cancel; it is the test's to end.
        #[cfg(unix)]
        unsafe {
            libc::kill(grandchild as libc::pid_t, libc::SIGKILL);
        }
        #[cfg(windows)]
        assert!(
            gone_within(grandchild, Duration::from_secs(2)),
            "the job kept {grandchild}"
        );
    }

    #[test]
    fn streamed_cancel_ends_guard_and_feed_and_nothing_outside() {
        let mut outside = Std::new(me())
            .args(probe_args("probe_sleep", &[]))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut s = feed("silent", &[]);
        let guard = s.pid();
        let events = pid_after(&line_with(&mut s, "PID ", Duration::from_secs(20)));
        assert!(s.contained());
        let started = Instant::now();
        s.cancel();
        assert!(
            started.elapsed() <= Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(
            gone_within(guard, Duration::from_secs(2)),
            "guard {guard} survived"
        );
        assert!(
            gone_within(events, Duration::from_secs(2)),
            "feed {events} survived"
        );
        assert!(
            alive(outside.id()),
            "the cancel reached a process outside the group"
        );
        outside.kill().unwrap();
        outside.wait().unwrap();
    }

    #[test]
    fn the_guard_exits_at_once_when_its_feed_exits() {
        let mut s = feed("heartbeat-exit", &[]);
        line_with(&mut s, "HEARTBEAT", Duration::from_secs(20));
        let started = Instant::now();
        let end = loop {
            match s.next(Duration::from_millis(100)) {
                Got::End(end) => break end,
                _ if started.elapsed() > Duration::from_secs(5) => panic!("the feed never ended"),
                _ => {}
            }
        };
        assert!(matches!(end, End::Eof | End::Exited), "{end:?}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        s.cancel();
        // The guard left with its feed's own code, not one of its own or the kill's.
        assert_eq!(s.exit_code(), Some(3));
    }

    #[test]
    fn a_feed_past_its_bound_is_full() {
        let mut s = feed("flood", &[]);
        // Nothing read until the reader has had time to fill the channel.
        let until = Instant::now() + Duration::from_secs(30);
        std::thread::sleep(Duration::from_secs(1));
        let got = loop {
            match s.next(Duration::from_millis(1)) {
                Got::End(end) => break end,
                _ if Instant::now() > until => panic!("never full"),
                _ => std::thread::sleep(Duration::from_millis(1)),
            }
        };
        assert_eq!(got, End::Full);
        s.cancel();
    }

    #[test]
    fn take_lines_splits_strips_and_bounds() {
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        let mut pending = Vec::new();
        assert!(take_lines(&mut pending, b"a\r\nb", &tx));
        assert!(take_lines(&mut pending, b"c\n", &tx));
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["a", "bc"]);
        assert!(take_lines(&mut pending, b"1\n2\n", &tx));
        assert!(
            !take_lines(&mut pending, b"3\n", &tx),
            "a third line past a bound of two"
        );
        let mut big = Vec::new();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        assert!(
            !take_lines(&mut big, &vec![b'x'; LINE_MAX + 1], &tx),
            "an endless line"
        );
    }

    // The board killed outright (SIGKILL / TerminateProcess): its feed ends with it, and the core is not touched
    // (the feed never starts or signals one; the live test checks a frozen private core).
    #[test]
    fn a_killed_board_takes_its_guard_and_feed_along() {
        let dir = TempDir::new();
        let mut board = Std::new(me())
            .args(probe_args("probe_board", &[dir.path().to_str().unwrap()]))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let read = |name: &str| {
            let until = Instant::now() + Duration::from_secs(30);
            loop {
                if let Ok(text) = std::fs::read_to_string(dir.path().join(name)) {
                    return text.trim().parse::<u32>().unwrap();
                }
                assert!(Instant::now() < until, "no {name} pid");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let (guard, events) = (read("guard"), read("events"));
        board.kill().unwrap();
        board.wait().unwrap();
        assert!(
            gone_within(guard, Duration::from_secs(2)),
            "guard {guard} survived its board"
        );
        assert!(
            gone_within(events, Duration::from_secs(2)),
            "feed {events} survived its board"
        );
    }

    // Windows: a board killed right after it created the guard, before it read a line; the job ends the guard.
    #[cfg(windows)]
    #[test]
    fn a_board_killed_at_creation_leaves_no_guard() {
        let dir = TempDir::new();
        let mut board = Std::new(me())
            .args(probe_args("probe_board", &[dir.path().to_str().unwrap()]))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        let guard = loop {
            if let Ok(text) = std::fs::read_to_string(dir.path().join("guard")) {
                break text.trim().parse::<u32>().unwrap();
            }
            assert!(Instant::now() < until, "no guard pid");
            std::thread::sleep(Duration::from_millis(1));
        };
        board.kill().unwrap();
        board.wait().unwrap();
        assert!(
            gone_within(guard, Duration::from_secs(2)),
            "guard {guard} survived"
        );
    }

    // Windows: the feed process (here the probe standing in for `hc events`) is in the guard's job, not only the guard.
    #[cfg(windows)]
    #[test]
    fn the_feed_is_in_the_guards_job() {
        let mut s = feed("silent", &[]);
        let events = pid_after(&line_with(&mut s, "PID ", Duration::from_secs(20)));
        let members = s.job_pids();
        assert!(members.contains(&s.pid()), "the guard: {members:?}");
        assert!(members.contains(&events), "the feed {events}: {members:?}");
        s.cancel();
    }

    // Windows: the reader stops on its flag and event within 2 s while a writer outside any job of ours (this test)
    // still holds the pipe open.
    #[cfg(windows)]
    #[test]
    fn the_reader_stops_while_an_outside_writer_holds_the_pipe() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
        let (pipes, _writer) = win_stream::test_pipes().unwrap();
        let stop_event = win_stream::Child::stop_signal(&pipes);
        let (tx, _rx) = std::sync::mpsc::sync_channel(16);
        let (ended, stop) = (Arc::new(AtomicU8::new(0)), Arc::new(AtomicBool::new(false)));
        let flag = stop.clone();
        let reader = std::thread::spawn(move || win_stream::read(pipes, tx, ended, flag));
        std::thread::sleep(Duration::from_millis(300));
        let at = Instant::now();
        stop.store(true, Ordering::SeqCst);
        stop_event.set();
        while !reader.is_finished() {
            assert!(
                at.elapsed() < Duration::from_secs(2),
                "the reader waited on a pipe still open"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        reader.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_command_lines_and_environment_blocks() {
        let line = win_stream::command_line(
            Path::new(r"C:\a b\x.exe"),
            &["", "plain", "sp ace", r#"q"t"#, r"tr\"],
        );
        assert_eq!(line, r#""C:\a b\x.exe" "" plain "sp ace" "q\"t" tr\"#);
        assert_eq!(
            win_stream::command_line(Path::new("x"), &[r"a b\"]),
            r#"x "a b\\""#
        );
        let block = win_stream::env_block(&[("b".into(), "2".into()), ("A".into(), "1".into())]);
        assert_eq!(String::from_utf16(&block).unwrap(), "A=1\0b=2\0\0");
        assert_eq!(win_stream::env_block(&[]), [0, 0]);
    }

    #[cfg(feature = "live")]
    #[test]
    fn live_audit_appends_each_spawn() {
        // MUX_IT_DIR is set only in a child test process, never in this multithreaded one.
        let dir = TempDir::new();
        let out = Std::new(me())
            .args([
                "spawn::tests::live_audit_child",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("MUX_IT_DIR", dir.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("AUDITED"), "{stdout}");
        let log = std::fs::read_to_string(dir.path().join("spawned.log")).unwrap_or_default();
        let line = format!("{}\n", me().display());
        assert_eq!(log, line.repeat(2));
    }

    #[cfg(feature = "live")]
    #[test]
    #[ignore = "a child of live_audit_appends_each_spawn"]
    fn live_audit_child() {
        if std::env::var_os("MUX_IT_DIR").is_none() {
            return;
        }
        for _ in 0..2 {
            probe("probe_report", &[], Duration::from_secs(10)).unwrap();
        }
        println!("AUDITED");
    }
}
