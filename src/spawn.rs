//! The only place a child process starts (spec D3): the multiplexer, captured, and the client, attached.

use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
#[cfg(windows)]
use std::sync::mpsc::{self, RecvTimeoutError};
#[cfg(windows)]
use std::thread;
use std::time::{Duration, Instant};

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
    audit(path)?;
    let mut command = Command::new(path);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(home) = std::env::home_dir() {
        command.current_dir(home);
    }
    own_group(&mut command);
    let mut child = command.spawn()?;
    let tree = Tree::new(&mut child)?;
    let deadline = Instant::now() + timeout;
    let [stdout, stderr] = collect(&mut child, &tree, deadline)?;
    let code = exit_code(child.wait()?);
    tree.release()?;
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
    let mut child = attached_command(path, args, remove, set).spawn()?;
    // The unreaped child holds its pid, so the start read from it names this client.
    started(child.id());
    Ok(exit_code(child.wait()?))
}

/// What a timeout kills: on Unix the child's own process group, which needs nothing held.
#[cfg(unix)]
struct Tree;

#[cfg(unix)]
impl Tree {
    fn new(_: &mut Child) -> io::Result<Tree> {
        Ok(Tree)
    }

    // What the child left running (its own group) outlives a call that ended in time.
    fn release(self) -> io::Result<()> {
        Ok(())
    }
}

/// On Windows a job object holding the child. The child starts suspended (`own_group`) and is assigned before its one
/// thread runs, so nothing it starts escapes the job. While the call runs the job is kill-on-close, so a timeout, an
/// error or a mux-agent that dies mid-call ends the whole tree; a call that ends in time clears that limit
/// (`release`), so what the child left running outlives the call, as its own process group does on Unix: a core an hc
/// call starts on a socket that has none must keep running. A child that cannot be put in a job (none could be made,
/// or the job it already sits in refuses nesting) still runs, as before jobs held these calls: refusing it would stop
/// every hc call where that happens. Which it is is settled before the child runs any code, never by a race; with no
/// job, a timeout kills only the child.
#[cfg(windows)]
struct Tree(Option<std::os::windows::io::OwnedHandle>);

#[cfg(windows)]
impl Tree {
    fn new(child: &mut Child) -> io::Result<Tree> {
        // shortcut: the child is created suspended and assigned right after, not created in the job (std's
        // PROC_THREAD_ATTRIBUTE_JOB_LIST support is unstable): should this process die between the two, the child is
        // left suspended outside any job. Upgrade to the attribute once it is stable.
        let tree = Tree(Self::assigned(child));
        if let Err(error) = resume(child.id()) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(tree)
    }

    fn assigned(child: &mut Child) -> Option<std::os::windows::io::OwnedHandle> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        // SAFETY: an anonymous job with default security; null on failure.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return None;
        }
        // SAFETY: a fresh job handle nothing else owns.
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        // SAFETY: a live job and the child's live process handle.
        let assigned = limit(&job, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)
            && unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } != 0;
        assigned.then_some(job)
    }

    // The call ended in time: the job no longer kills on close, so closing it here leaves its processes running.
    // Should clearing the limit fail, the call fails rather than report success: the handle is kept open (closing it
    // would end what the call left running at once), but what it started still ends with this process, so the caller
    // learns the call did not leave it running.
    fn release(self) -> io::Result<()> {
        let Some(job) = self.0 else {
            return Ok(());
        };
        if limit(&job, 0) {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        // Kept open: closing it now would end what the call left running, a started core among them.
        std::mem::forget(job);
        Err(io::Error::other(format!(
            "mux-agent: the call's job still kills on close, so what it started ends with this process: {error}"
        )))
    }
}

/// Sets the job's basic limit flags; whether it took.
#[cfg(windows)]
fn limit(job: &std::os::windows::io::OwnedHandle, flags: u32) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = flags;
    // SAFETY: one JOBOBJECT_EXTENDED_LIMIT_INFORMATION of the size passed, on a live job handle.
    unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) != 0
    }
}

/// Resumes the one thread of the suspended child `pid`, found in a thread snapshot (std keeps the child's thread
/// handle to itself on stable Rust). A child made with CREATE_SUSPENDED has exactly that one thread until it runs.
#[cfg(windows)]
fn resume(pid: u32) -> io::Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};
    // SAFETY: a snapshot of every thread; INVALID_HANDLE_VALUE on failure.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh snapshot handle nothing else owns.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    // SAFETY: a live snapshot and an entry whose dwSize is set.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: plain open by thread id; null on failure.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a fresh thread handle nothing else owns.
            let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
            // SAFETY: a live thread handle with THREAD_SUSPEND_RESUME.
            return match unsafe { ResumeThread(thread.as_raw_handle()) } {
                u32::MAX => Err(io::Error::last_os_error()),
                _ => Ok(()),
            };
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } != 0;
    }
    Err(io::Error::other("the suspended child has no thread"))
}

#[cfg(unix)]
fn own_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // Its own group, so a timeout reaches what it started (the reference killed the tree).
    command.process_group(0);
}

// Suspended, so the job takes the child before any of its code runs (`Tree::new` resumes it).
#[cfg(windows)]
fn own_group(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_SUSPENDED);
}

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
fn kill_tree(child: &mut Child, _: &Tree) {
    // SAFETY: the group is the unreaped child's own, so its id cannot name anyone else's group yet.
    unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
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

    #[test]
    #[ignore = "a probe the spawn tests start"]
    fn probe_detach() {
        if !probing() {
            return;
        }
        // A descendant with stdio of its own, left running when this probe exits: the core an hc call starts on a
        // socket that has none. Its pid goes to the given folder.
        let dir = probe_arg();
        // Windows children inherit every inheritable handle, the call's pipes among them, whatever their own stdio:
        // this probe's stdio is made non-inheritable first, as a core's start would leave no pipe of the call open.
        #[cfg(windows)]
        unsafe_no_inherit_stdio();
        // Never waited on: it must outlive this probe, which exits at once. It carries the test's folder in its argv,
        // so the test proves it is this run's sleeper, never another's that took the pid.
        #[allow(clippy::zombie_processes)]
        let child = Std::new(me())
            .args(probe_args("probe_sleep", &[dir.to_str().unwrap()]))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let temp = dir.join("pid.tmp");
        std::fs::write(&temp, child.id().to_string()).unwrap();
        std::fs::rename(&temp, dir.join("pid")).unwrap();
    }

    // The probe's own stdio handles, made non-inheritable.
    #[cfg(windows)]
    fn unsafe_no_inherit_stdio() {
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
        use windows_sys::Win32::System::Console::{
            GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: the process's own standard handles; clearing the inherit flag changes nothing else.
            unsafe { SetHandleInformation(GetStdHandle(which), HANDLE_FLAG_INHERIT, 0) };
        }
    }

    // A call that ends in time leaves what its child started running, on every OS: an hc call that finds no core starts
    // one, and that core must outlive the call. Only a timeout kills the tree (below).
    #[test]
    fn captured_leaves_a_detached_descendant_running() {
        let dir = TempDir::new();
        let out = probe(
            "probe_detach",
            &[dir.path().to_str().unwrap()],
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(out.code, 0, "{out:?}");
        let pid: u32 = std::fs::read_to_string(dir.path().join("pid"))
            .expect("the probe started its descendant")
            .trim()
            .parse()
            .unwrap();
        // Ended by the call's job, it would be gone within moments.
        std::thread::sleep(Duration::from_millis(500));
        // The sleeper is known by its identity, never by the pid alone: a pid it left could name another process.
        let survived = sleeper(pid, dir.path());
        let ended = survived.is_some();
        if let Some(opened) = survived {
            end(opened, dir.path());
        }
        assert!(ended, "descendant {pid} ended with the call");
    }

    // The probe's sleeper at `pid`, proven by its identity: open, with the start its row lists, running this binary's
    // `probe_sleep` probe with this test's own folder `dir` as its argument (no other run's sleeper has it). None when
    // the pid names nothing, or another process.
    fn sleeper(pid: u32, dir: &Path) -> Option<crate::proc::Opened> {
        let host = crate::proc::host();
        let opened = host.open(pid)?;
        let row = host.row(pid)?;
        let argv = row.argv?;
        let ours = host.same_start(opened.start, row.start?)
            && argv.iter().any(|a| a == "spawn::tests::probe_sleep")
            && argv.iter().any(|a| Path::new(a) == dir);
        ours.then_some(opened)
    }

    // Ends the sleeper this test proved (`sleeper`): through its handle where the OS gives one; macOS gives none, and
    // there the signal goes by pid right after the identity is proven again.
    fn end(opened: crate::proc::Opened, dir: &Path) {
        let host = crate::proc::host();
        if opened.handle().is_some() {
            host.kill(opened);
        } else {
            let pid = opened.pid;
            drop(opened);
            #[cfg(unix)]
            if sleeper(pid, dir).is_some() {
                // SAFETY: a plain signal to the sleeper just proven to be this test's.
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            }
            #[cfg(windows)]
            let _ = (pid, dir);
        }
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
