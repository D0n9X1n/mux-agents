#![allow(dead_code)]
use serde_json::Value;
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};
pub struct PrivateCore {
    bin: PathBuf,
    dir: PathBuf,
    pub env: Vec<(&'static str, OsString)>,
    owned: bool,
    started: bool,
    // `finish` ran (its answer in `clean`): the drop does not tear down again.
    finished: bool,
    clean: bool,
}
impl PrivateCore {
    pub fn installed() -> PathBuf {
        let c = mux_agent::ctx::Ctx {
            env: mux_agent::ctx::Env::from_os(std::env::vars_os()),
            pid: std::process::id(),
            cwd: std::env::current_dir().unwrap(),
            home: std::env::temp_dir(),
            state_root: std::env::temp_dir(),
            exe: std::env::current_exe().unwrap(),
            os: mux_agent::proc::host(),
            mux: std::cell::RefCell::new(None),
            member_mux: std::cell::RefCell::new(mux_agent::mux::MemberMux::Caller),
            hc: Box::new(mux_agent::hc::NativeHc),
            clock: Box::new(mux_agent::ctx::SystemClock),
            admitted: false,
            tty: false,
        };
        // `connect` starts `hc --version` through the library, past bounded's `start`: it runs under the same lock, so
        // the probe's pipe is never inside a window where a harness child that lives on starts.
        let connected = {
            let _alone = super::bounded::spawning();
            mux_agent::hc::connect(&c)
        };
        connected
            .expect("live tests require hc >=0.1.21")
            .binary()
            .to_path_buf()
    }
    pub fn new(bin: PathBuf, dir: &Path, path: &OsStr) -> Self {
        let session = format!(
            "mux-test-{}-{}",
            std::process::id(),
            mux_agent::util::hex_id().unwrap()
        );
        let mut env: Vec<_> = [
            "USER",
            "USERNAME",
            "LOGNAME",
            "LANG",
            "SystemRoot",
            "ComSpec",
            "SystemDrive",
            "windir",
            "ProgramData",
            "ALLUSERSPROFILE",
            "PUBLIC",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "CommonProgramFiles",
            "PATHEXT",
            "OS",
            "PROCESSOR_ARCHITECTURE",
            "NUMBER_OF_PROCESSORS",
            "COMPUTERNAME",
            "USERDOMAIN",
            "RMUX_ALLOW_INTERNAL_DAEMON_IN_CALLER_JOB",
        ]
        .into_iter()
        .filter_map(|k| std::env::var_os(k).map(|v| (k, v)))
        .collect();
        for (k, sub) in [
            ("HOME", "home"),
            ("USERPROFILE", "home"),
            ("APPDATA", "home/AppData/Roaming"),
            ("LOCALAPPDATA", "home/AppData/Local"),
            ("XDG_STATE_HOME", "core-state"),
            ("XDG_CONFIG_HOME", "core-config"),
            ("XDG_RUNTIME_DIR", "run"),
            ("TMPDIR", "tmp"),
            ("TEMP", "tmp"),
            ("TMP", "tmp"),
        ] {
            fs::create_dir_all(dir.join(sub)).unwrap();
            env.push((k, dir.join(sub).into_os_string()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.join("run"), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let socket = if cfg!(windows) {
            OsString::from(format!(r"\\.\pipe\{session}"))
        } else {
            dir.join("h.sock").into_os_string()
        };
        env.extend([
            ("PATH", path.to_owned()),
            ("HC_SESSION", session.into()),
            ("HC_SOCKET", socket),
            ("MUX_IT_DIR", dir.as_os_str().to_owned()),
            ("MUX_IT_ENTRY", env!("CARGO_BIN_EXE_mux-agent").into()),
        ]);
        Self {
            bin,
            dir: dir.into(),
            env,
            owned: false,
            started: false,
            finished: false,
            clean: false,
        }
    }
    pub fn apply(&self, c: &mut Command) {
        c.env_clear().envs(self.env.iter().cloned());
    }
    pub fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(&self.bin);
        self.apply(&mut c);
        c.args(args).current_dir(&self.dir);
        c
    }
    /// 6b ambiguity 14: the core killed outright (SIGKILL; Windows `taskkill /F`, never `/T`), then started again. The
    /// pid comes from `server status --json` (r6b call 2). The terminals it ran survive (hc's `hold`) and the restarted
    /// core adopts them as live: a core kill alone loses no member (r6b-calls "how a live test produces a Lost member").
    pub fn kill_hard(&mut self) {
        self.kill_hard_with(&[]);
    }

    /// The processes of the member terminal running client `client`, read before a kill: the client and its nearest
    /// ancestor running this core's binary (its `hold`), each with its start, so a reused pid is never signalled.
    pub fn terminal_of(&self, client: u32) -> Vec<(u32, Option<i64>)> {
        let table = mux_agent::proc::host().table().expect("process table");
        let name = |r: &mux_agent::proc::Row| {
            let p = r
                .path
                .clone()
                .or_else(|| r.argv.as_ref().and_then(|a| a.first().cloned()))?;
            Some(p.rsplit(['/', '\\']).next()?.to_ascii_lowercase())
        };
        // The core runs as the file the install's links resolve to: `hc` is often a link to `herdr-core`.
        let real = std::fs::canonicalize(&self.bin).unwrap_or_else(|_| self.bin.clone());
        let core = real
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_ascii_lowercase();
        let row = |pid: u32| table.iter().find(|r| r.pid == pid);
        let me = row(client).unwrap_or_else(|| panic!("client {client} is not running"));
        let mut found = vec![(me.pid, me.start)];
        let mut at = me.ppid;
        for _ in 0..8 {
            let Some(r) = row(at) else { break };
            if name(r).as_deref() == Some(core.as_str()) {
                found.push((r.pid, r.start));
                return found;
            }
            at = r.ppid;
        }
        panic!("client {client} has no {core} ancestor (its hold)");
    }

    /// `kill_hard`, killing each of `terminals` (from `terminal_of`) while the core is down, so the restarted core finds
    /// those members' terminals gone: a Lost member (r6b-calls). Only a pid whose start is unchanged is signalled; one
    /// that is gone by the time the signal lands (its holder ended it) is already what the kill wanted. Each client is
    /// gone from the process table before the core starts again: a killed client still listed, its argv naming its
    /// conversation, is what `up` would name as that conversation's holder.
    pub fn kill_hard_with(&mut self, terminals: &[(u32, Option<i64>)]) {
        self.kill_core();
        // Each opened with its recorded start, and ended through its handle where the OS gives one: never a reused pid,
        // nor one whose start cannot be read. macOS has none: its signal goes by pid right after the start check.
        let host = mux_agent::proc::host();
        for (pid, start) in kill_order(terminals) {
            let Some(opened) = start.and(host.open(pid)).filter(|o| Some(o.start) == start) else {
                continue;
            };
            let killed = if opened.handle().is_some() {
                host.kill(opened)
            } else {
                drop(opened);
                host.open(pid).map(|o| o.start) == start && kill_pid(pid)
            };
            if !killed {
                // A failed kill is waited out on the process table, not on whether the pid opens: a held handle keeps a
                // process that already exited openable.
                let end = Instant::now() + Duration::from_secs(5);
                while listed(pid, start) && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(50));
                }
                assert!(
                    !listed(pid, start),
                    "kill of {pid} failed and it still runs"
                );
            }
        }
        let clients: Vec<(u32, Option<i64>)> = terminals
            .chunks(2)
            .map(|pair| pair[0])
            .filter(|(_, start)| start.is_some())
            .collect();
        wait_gone(&clients, Duration::from_secs(30));
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            match run(self.command(&["server", "start", "--json"]), &self.dir) {
                Ok(_) => break,
                Err(e) if Instant::now() < end => {
                    eprintln!("core restart: {e}");
                    std::thread::sleep(Duration::from_millis(250));
                }
                Err(e) => panic!("the private core did not start again: {e}"),
            }
        }
        self.owned = true;
        self.started = true;
    }
    /// This fixture's running core: the pid `server status` names, opened with its start, proven to be the process
    /// holding this fixture's socket (Unix) — not merely a process with that number. None when it is not proven.
    pub fn running_core(&self) -> Option<mux_agent::proc::Opened> {
        let status = run(self.command(&["server", "status", "--json"]), &self.dir).ok()?;
        let pid = u32::try_from(status["pid"].as_u64()?).ok()?;
        let opened = mux_agent::proc::host().open(pid)?;
        #[cfg(unix)]
        {
            let socket = PathBuf::from(&self.env.iter().find(|(k, _)| *k == "HC_SOCKET")?.1);
            // Under the path as given and its real path (macOS `/tmp` is a link): lsof names the bound one.
            let real = fs::canonicalize(&socket).unwrap_or_else(|_| socket.clone());
            let mut holders = socket_holders(&socket)?;
            if real != socket {
                holders.extend(socket_holders(&real)?);
            }
            holders.sort_unstable();
            holders.dedup();
            if holders != [pid] {
                return None;
            }
        }
        Some(opened)
    }

    /// Ends this fixture's core, proven by `running_core`: through its process handle where the OS gives one (Linux
    /// pidfd, Windows), else (macOS) by its pid right after the proof, re-checking that its start is unchanged. Then
    /// waits until the process table no longer lists it. A core that cannot be proven or does not end panics.
    pub fn kill_core(&self) {
        let opened = self
            .running_core()
            .expect("the core is running and holds this fixture's socket");
        let (pid, start) = (opened.pid, Some(opened.start));
        let host = mux_agent::proc::host();
        if opened.handle().is_some() {
            assert!(host.kill(opened), "kill of the core {pid} failed");
        } else {
            // shortcut: macOS has no process handle, so the signal goes by pid; the window is the instant between
            // the start re-check and the signal, after the socket proof above.
            drop(opened);
            assert!(
                host.open(pid).map(|o| o.start) == start && kill_pid(pid),
                "kill of the core {pid} failed"
            );
        }
        wait_gone(&[(pid, start)], Duration::from_secs(10));
    }

    pub fn start(&mut self) {
        self.owned = true;
        self.started = true;
        run(self.command(&["server", "start", "--json"]), &self.dir).expect("private core start");
    }
    /// Stops this fixture's core. A stop that exits 0 proves nothing by itself: the core is identified first (its
    /// pid and start, holding the socket: `running_core`), and the stop counts only once that process is gone. A core
    /// that answers no status is not running.
    pub fn stop(&mut self) -> bool {
        if !self.owned {
            return true;
        }
        let running = self.running_core().map(|o| (o.pid, Some(o.start)));
        let stopped = run(self.command(&["server", "stop", "--json"]), &self.dir).and_then(|v| {
            let Some(core) = running else {
                return Ok(v);
            };
            let host = mux_agent::proc::host();
            let left = wait_gone_in(
                || host.table().unwrap_or_default(),
                &[core],
                Duration::from_secs(10),
            );
            if left.is_empty() {
                Ok(v)
            } else {
                Err(io::Error::other(format!(
                    "the stop exited 0, but the core {core:?} still runs"
                )))
            }
        });
        match stopped {
            Ok(_) => {
                self.owned = false;
                true
            }
            Err(e) => {
                let _ = fs::write(self.dir.join("core-stop-failed"), e.to_string());
                note(&format!("private core retained: {e}"));
                false
            }
        }
    }
}
impl PrivateCore {
    /// The holder-socket prefixes of this fixture's core: its socket as given and, on Unix, under the dir's real path
    /// (macOS `/tmp` is `/private/tmp`).
    fn holder_marks(&self) -> Vec<String> {
        let socket = self.env.iter().find(|(k, _)| *k == "HC_SOCKET");
        let socket = socket.map(|(_, v)| PathBuf::from(v)).unwrap_or_default();
        let mut marks = vec![holder_mark(&socket.to_string_lossy())];
        if let (Ok(real), Some(name)) = (fs::canonicalize(&self.dir), socket.file_name()) {
            let real = holder_mark(&real.join(name).to_string_lossy());
            if !marks.contains(&real) {
                marks.push(real);
            }
        }
        marks
    }

    /// Ends what this fixture's core left running. `server stop` reaches only a core that answers: a holder whose
    /// core was killed keeps its kept shells, and any hc call after the stop (a member's launcher, a client still
    /// reporting) starts a new core on this socket. Each round stops such a core again, then kills every holder of
    /// this fixture's socket and its descendants, checked by pid and start, and waits for them to go. A process
    /// still running after the rounds is returned, so a failed kill is reported rather than leaked.
    fn sweep(&mut self) -> Vec<(u32, Option<i64>)> {
        let host = mux_agent::proc::host();
        let marks = self.holder_marks();
        let mut left = Vec::new();
        for _ in 0..3 {
            if self.started {
                let _ = run(self.command(&["server", "stop", "--json"]), &self.dir);
            }
            let Ok(table) = host.table() else {
                return left;
            };
            #[cfg(unix)]
            let Some(holders) = held_by(&self.dir, &marks) else {
                return left;
            };
            #[cfg(unix)]
            let holds = |r: &mux_agent::proc::Row| holders.contains(&r.pid);
            #[cfg(windows)]
            let holds = |r: &mux_agent::proc::Row| {
                r.argv
                    .iter()
                    .flatten()
                    .any(|a| marks.iter().any(|m| a.starts_with(m.as_str())))
            };
            left = leftovers(&table, holds);
            if left.is_empty() {
                return left;
            }
            for &(pid, start) in &left {
                if let Some(opened) = host.open(pid).filter(|o| Some(o.start) == start) {
                    host.kill(opened);
                }
            }
            let gone =
                |&(pid, start): &(u32, Option<i64>)| host.open(pid).map(|o| o.start) != start;
            let end = Instant::now() + Duration::from_secs(10);
            while !left.iter().all(gone) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(50));
            }
            left.retain(|p| !gone(p));
        }
        left
    }
}
impl PrivateCore {
    /// The teardown, once: the stop, then the sweep of whatever the core left (`sweep`), so a fixture that holds this
    /// core can end it before removing its own folder. Whether nothing of the core is left: when something is, the
    /// folder is marked kept (`core-stop-failed`) and the remains are named. Later calls, and the drop, do nothing.
    pub fn finish(&mut self) -> bool {
        if self.finished {
            return self.clean;
        }
        self.finished = true;
        let stopped = self.stop();
        let left = self.sweep();
        self.clean = stopped && left.is_empty();
        if !left.is_empty() {
            let message = format!("private core processes still running: {left:?}");
            let _ = fs::write(self.dir.join("core-stop-failed"), &message);
            if std::thread::panicking() {
                note(&message);
            } else {
                panic!("{message}");
            }
        }
        self.clean
    }
}
impl Drop for PrivateCore {
    fn drop(&mut self) {
        self.finish();
    }
}
/// A line on stderr from a fixture's teardown, which may run while a test unwinds: a write that fails (stderr closed or
/// a broken pipe) is ignored, since `eprintln!` would panic, and a panic while unwinding aborts the whole test binary.
pub fn note(message: &str) {
    use std::io::Write;
    let _ = writeln!(io::stderr(), "{message}");
}

pub fn run(mut c: Command, dir: &Path) -> io::Result<Value> {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let out = dir.join(format!("core-{n}.out"));
    let err = dir.join(format!("core-{n}.err"));
    // Under the harness's start lock: the core's supervisor lives on, so it must not start inside a pipe window.
    let mut child = super::bounded::start(
        c.stdin(Stdio::null())
            .stdout(fs::File::create(&out)?)
            .stderr(fs::File::create(&err)?),
    )?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "private core command",
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if !status.success() {
        return Err(io::Error::other(fs::read_to_string(err)?));
    }
    serde_json::from_slice(&fs::read(out)?).map_err(io::Error::other)
}

/// (CI 85d70b5): `terminals` as `terminal_of` gives them, (client, hold) per member, in kill order: every hold
/// once, then every client. One hc holder can carry every member's terminal; a client killed while its holder lives
/// is an exit the holder records (Ended), never Lost, and a shared holder listed twice is signalled twice.
pub fn kill_order(terminals: &[(u32, Option<i64>)]) -> Vec<(u32, Option<i64>)> {
    assert!(
        terminals.len().is_multiple_of(2),
        "(client, hold) pairs: {terminals:?}"
    );
    let mut order = Vec::new();
    let holds = terminals.chunks(2).map(|p| p[1]);
    let clients = terminals.chunks(2).map(|p| p[0]);
    for t in holds.chain(clients) {
        if !order.contains(&t) {
            order.push(t);
        }
    }
    order
}

/// Those of `processes` (pid and start, read from the table before a kill) that `table` still lists. A row of that pid
/// without a start is still that process (macOS lists a zombie not yet reaped without one); a row with another start
/// is another process that took the pid.
pub fn still_listed(
    table: &[mux_agent::proc::Row],
    processes: &[(u32, Option<i64>)],
) -> Vec<(u32, Option<i64>)> {
    processes
        .iter()
        .copied()
        .filter(|&(pid, start)| {
            table
                .iter()
                .any(|r| r.pid == pid && (r.start.is_none() || r.start == start))
        })
        .collect()
}

/// Whether `pid` with `start` is in the process table now. Not whether the pid opens: on Windows a process that
/// exited still opens, with its start, while any handle to it is held (a test holds one so its pid is not reused).
pub fn listed(pid: u32, start: Option<i64>) -> bool {
    let table = mux_agent::proc::host().table().unwrap_or_default();
    !still_listed(&table, &[(pid, start)]).is_empty()
}

/// Reads `table` every 50 ms until it lists none of `processes` (`still_listed`), for at most `limit`: those it still
/// lists then, none once all are gone.
pub fn wait_gone_in(
    mut table: impl FnMut() -> Vec<mux_agent::proc::Row>,
    processes: &[(u32, Option<i64>)],
    limit: Duration,
) -> Vec<(u32, Option<i64>)> {
    let end = Instant::now() + limit;
    loop {
        let left = still_listed(&table(), processes);
        if left.is_empty() || Instant::now() >= end {
            return left;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `wait_gone_in` on this host's process table; panics naming those still listed after `limit`.
pub fn wait_gone(processes: &[(u32, Option<i64>)], limit: Duration) {
    let host = mux_agent::proc::host();
    let left = wait_gone_in(|| host.table().expect("process table"), processes, limit);
    assert!(
        left.is_empty(),
        "killed processes still listed after {limit:?}: {left:?}"
    );
}

/// SIGKILL (Windows `taskkill /F /PID`, never `/T`) of one pid this test owns, bounded to 30 s; whether it succeeded.
pub fn kill_pid(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: a plain signal to a pid this test read from its own private core; no memory is shared.
        let r = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        if r != 0 {
            eprintln!("kill -9 {pid}: {}", io::Error::last_os_error());
        }
        r == 0
    }
    #[cfg(windows)]
    {
        let mut child = super::bounded::start(
            Command::new("taskkill")
                .args(["/F", "/PID", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )
        .expect("taskkill");
        let deadline = Instant::now() + Duration::from_secs(30);
        let done = loop {
            if let Some(s) = child.try_wait().expect("taskkill wait") {
                break s;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("taskkill /F /PID {pid} did not finish");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if !done.success() {
            eprintln!("taskkill /F /PID {pid}: {done:?}");
        }
        done.success()
    }
}

/// The `socket:[<inode>]` links of the Unix sockets bound at `want` in a `/proc/net/unix` table, read as bytes: another
/// socket's name need not be UTF-8.
pub fn socket_inodes(table: &[u8], want: &[u8]) -> Vec<String> {
    table
        .split(|&b| b == b'\n')
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&[u8]> = l
                .split(|b| b.is_ascii_whitespace())
                .filter(|f| !f.is_empty())
                .collect();
            (f.len() >= 8 && f[7] == want)
                .then(|| format!("socket:[{}]", String::from_utf8_lossy(f[6])))
        })
        .collect()
}

/// The processes that hold the Unix socket at `path` open (the process listening on it and any it handed it to): on
/// macOS by `lsof`, on Linux by the socket's inode in /proc/net/unix and the descriptors that link to it. None when
/// they cannot be read; an empty list when none holds it. This is ownership: a process that only names the path in
/// its arguments holds nothing.
#[cfg(unix)]
pub fn socket_holders(path: &Path) -> Option<Vec<u32>> {
    let mut holders: Vec<u32> = if cfg!(target_os = "macos") {
        let mut lsof = Command::new("/usr/sbin/lsof");
        lsof.args(["-t", "-U", "-a"]).arg(path);
        let out = super::bounded::output(&mut lsof, Duration::from_secs(30)).ok()?;
        // lsof exits 1 when nothing has the file open.
        if !out.status.success() && !out.stdout.is_empty() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    } else {
        use std::os::unix::ffi::OsStrExt;
        let table = fs::read("/proc/net/unix").ok()?;
        let inodes = socket_inodes(&table, path.as_os_str().as_bytes());
        if inodes.is_empty() {
            return Some(Vec::new());
        }
        fs::read_dir("/proc")
            .ok()?
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            .filter(|pid| {
                fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|fds| {
                    fds.flatten().any(|fd| {
                        fs::read_link(fd.path())
                            .is_ok_and(|l| inodes.iter().any(|i| l.as_os_str() == i.as_str()))
                    })
                })
            })
            .collect()
    };
    holders.sort_unstable();
    holders.dedup();
    Some(holders)
}

/// The prefix of every holder socket of the core at `socket`: the core names each holder's socket after its own,
/// `<socket stem>.holder.<id>.sock` (`<dir>/h.holder.<id>.sock` beside `<dir>/h.sock`; on Windows
/// `\\.\pipe\<session>.holder.<id>.sock`). The stem ends in this fixture's unique dir or session, so no other
/// fixture's holder, and no core of the developer's own session, carries it.
pub fn holder_mark(socket: &str) -> String {
    format!("{}.holder.", socket.strip_suffix(".sock").unwrap_or(socket))
}

/// The processes this fixture's core left running, from one process table: each holder (`holds`: a process that holds
/// one of this fixture's holder sockets open, `held_by`), and every descendant of one. Each comes with its start, so a
/// pid reused before the kill is never signalled. A row without a start is never chosen (it could not be checked
/// again before the signal), nor is a child that started before its parent: its parent link names an earlier process
/// that had the pid.
pub fn leftovers(
    table: &[mux_agent::proc::Row],
    holds: impl Fn(&mux_agent::proc::Row) -> bool,
) -> Vec<(u32, Option<i64>)> {
    let mut found: Vec<(u32, Option<i64>)> = table
        .iter()
        .filter(|r| r.start.is_some() && holds(r))
        .map(|r| (r.pid, r.start))
        .collect();
    let mut at = 0;
    while at < found.len() {
        let (parent, born) = found[at];
        for r in table.iter().filter(|r| r.ppid == parent) {
            let child = (r.pid, r.start);
            if r.start.is_some() && r.start >= born && !found.contains(&child) {
                found.push(child);
            }
        }
        at += 1;
    }
    found
}

/// The pids holding this fixture's holder sockets open, or None when that cannot be read. On Unix, each
/// `<stem>.holder.<id>.sock` beside the core's socket (under the dir as given and its real path) is asked for its
/// holders (`socket_holders`). Windows named pipes have no such query here: a holder there is a process whose argv names
/// one of `marks` (`holder_mark`); the pipe names carry this fixture's unique session, so no other fixture's or person's
/// holder carries them.
#[cfg(unix)]
pub fn held_by(dir: &Path, marks: &[String]) -> Option<Vec<u32>> {
    let _ = marks;
    // A socket is known by the path it was bound at: macOS's `/tmp` is a link to `/private/tmp`, and lsof names a
    // socket by the real path, so each holder socket is asked under the dir as given and under its real path.
    let mut pids = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    if let Ok(real) = fs::canonicalize(dir)
        && real != dir
    {
        dirs.push(real);
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return Some(pids);
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let text = name.to_string_lossy();
        if text.starts_with("h.holder.") && text.ends_with(".sock") {
            for d in &dirs {
                pids.extend(socket_holders(&d.join(&name))?);
            }
        }
    }
    pids.sort_unstable();
    pids.dedup();
    Some(pids)
}
