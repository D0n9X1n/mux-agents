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
    // The core `running_core` last proved serving this fixture's socket since the last start (pid and start). A stop
    // that finds no core counts only once this process has left the process table: one that closed its socket may
    // still run. A start whose core was never seen (one that has not bound yet) proves nothing.
    identified: std::cell::Cell<Option<(u32, i64)>>,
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
            identified: std::cell::Cell::new(None),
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
    /// ancestor running this core's binary (its `hold`), each with its start, so a reused pid is never signalled. The
    /// hold must be one of this fixture's (`holders`): a client whose ancestor is another core's hold is another core's
    /// terminal, and panics.
    pub fn terminal_of(&self, client: u32) -> Vec<(u32, Option<i64>)> {
        let table = mux_agent::proc::host().table().expect("process table");
        let ours = self.holders().expect("this fixture's holders");
        let ours =
            |r: &mux_agent::proc::Row| ours.iter().any(|h| (h.pid, h.start) == (r.pid, r.start));
        let core = self.core_name();
        let row = |pid: u32| table.iter().find(|r| r.pid == pid);
        let me = row(client).unwrap_or_else(|| panic!("client {client} is not running"));
        let mut found = vec![(me.pid, me.start)];
        let mut at = me.ppid;
        for _ in 0..8 {
            let Some(r) = row(at) else { break };
            if row_name(r).as_deref() == Some(core.as_str()) {
                assert!(
                    ours(r),
                    "client {client}'s {core} ancestor {} is not this fixture's hold",
                    r.pid
                );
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
        // Each opened with its recorded start and ended through that same identity (`end`): never a reused pid, nor
        // one whose start cannot be read.
        let host = mux_agent::proc::host();
        for (pid, start) in kill_order(terminals) {
            let Some(opened) = start.and(host.open(pid)).filter(|o| Some(o.start) == start) else {
                continue;
            };
            if !end(opened) {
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
        self.own();
        self.identified.set(None);
        let _ = self.running_core();
    }
    /// This fixture's running core: the pid `server status` names, opened with its start, proven to serve this
    /// fixture's socket — not merely a process with that number. On Unix it is the one process holding the socket open;
    /// on Windows the pipe's own server (`pipe_server`). None when it is not proven.
    pub fn running_core(&self) -> Option<mux_agent::proc::Opened> {
        let status = run(self.command(&["server", "status", "--json"]), &self.dir).ok()?;
        let pid = u32::try_from(status["pid"].as_u64()?).ok()?;
        let opened = mux_agent::proc::host().open(pid)?;
        let socket = PathBuf::from(&self.env.iter().find(|(k, _)| *k == "HC_SOCKET")?.1);
        #[cfg(unix)]
        {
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
        #[cfg(windows)]
        if pipe_server(&socket).ok()? != Some(pid) {
            return None;
        }
        // The identity read after the proof is the one opened before it: the pid was not reused in between.
        let proven = mux_agent::proc::host().open(pid).map(|o| o.start) == Some(opened.start);
        if proven {
            self.identified.set(Some((pid, opened.start)));
        }
        proven.then_some(opened)
    }

    /// Ends this fixture's core, proven by `running_core`, through that opened identity (`end`), then waits until the
    /// process table no longer lists it. A core that cannot be proven or does not end panics.
    pub fn kill_core(&self) {
        let opened = self
            .running_core()
            .expect("the core is running and holds this fixture's socket");
        let (pid, start) = (opened.pid, Some(opened.start));
        assert!(end(opened), "kill of the core {pid} failed");
        wait_gone(&[(pid, start)], Duration::from_secs(10));
    }

    pub fn start(&mut self) {
        self.own();
        self.identified.set(None);
        run(self.command(&["server", "start", "--json"]), &self.dir).expect("private core start");
        // The core a start made serves the socket once the start returns (hc binds before it answers); seen here, a
        // later stop that finds none may count (`identified`).
        let _ = self.running_core();
    }

    /// The core on this fixture's socket is this fixture's to stop and sweep: a test that started it some other way
    /// (an hc call that starts a core on a socket that has none) says so before it drops.
    pub fn own(&mut self) {
        self.owned = true;
        self.started = true;
    }
    /// The pid `server status` names, proven or not.
    fn status_pid(&self) -> Option<u32> {
        let status = run(self.command(&["server", "status", "--json"]), &self.dir).ok()?;
        u32::try_from(status["pid"].as_u64()?).ok()
    }

    /// Stops this fixture's core. A stop that exits 0 proves nothing by itself. The core is identified first (its
    /// pid and start, serving the socket: `running_core`; a status naming a pid that does not serve it yet is asked
    /// again for a moment, as a core may bind late). The stop then counts only once that process is gone from a process
    /// table that could be read. A core started on the socket after that (a pane's hc call) is another core, the
    /// sweep's (`sweep`). When no core is identified now, only a stop that answers it stopped nothing (`"stopped":
    /// false`) while nothing serves the socket counts, and only once the core this fixture started was identified
    /// (`identified`) and has left the process table: a start whose core was never seen may have left one that binds
    /// later, and one that closed its socket may still run. A stop that does not count keeps the folder.
    pub fn stop(&mut self) -> bool {
        if !self.owned {
            return true;
        }
        let mut running = self.running_core();
        if running.is_none() && self.status_pid().is_some() {
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(200));
                running = self.running_core();
                if running.is_some() {
                    break;
                }
            }
        }
        let running = running.map(|o| (o.pid, Some(o.start)));
        let stopped = run(self.command(&["server", "stop", "--json"]), &self.dir)
            .and_then(|v| self.proven_stopped(running, &v));
        match stopped {
            Ok(()) => {
                self.owned = false;
                true
            }
            Err(e) => {
                keep(&self.dir, &e.to_string());
                note(&format!("private core retained: {e}"));
                false
            }
        }
    }

    /// Whether a stop that exited 0 with `reply` ended `running` (the core identified before it), or, with none
    /// identified, stopped nothing and nothing serves this fixture's socket; each waited for up to 10 s.
    fn proven_stopped(&self, running: Option<(u32, Option<i64>)>, reply: &Value) -> io::Result<()> {
        let host = mux_agent::proc::host();
        let end = Instant::now() + Duration::from_secs(10);
        match running {
            Some(core) => loop {
                match host.table() {
                    Ok(table) if still_listed(&table, &[core]).is_empty() => return Ok(()),
                    _ if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
                    Ok(_) => {
                        return Err(io::Error::other(format!(
                            "the stop exited 0, but the core {core:?} still runs"
                        )));
                    }
                    Err(e) => {
                        return Err(io::Error::other(format!(
                            "the core {core:?} cannot be shown gone: {e}"
                        )));
                    }
                }
            },
            None if reply["stopped"] == false && self.identified.get().is_some() => {
                let (pid, start) = self.identified.get().expect("checked above");
                // The core this fixture saw must have left the table, not only its socket.
                loop {
                    match host.table() {
                        Ok(table) if still_listed(&table, &[(pid, Some(start))]).is_empty() => {
                            break;
                        }
                        _ if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
                        _ => {
                            return Err(io::Error::other(format!(
                                "the stop answered {reply}, but the core {pid} this fixture started may still run"
                            )));
                        }
                    }
                }
            }
            None => {
                return Err(io::Error::other(format!(
                    "the stop answered {reply}, but the core this fixture started was never identified"
                )));
            }
        }
        loop {
            match self.socket_servers() {
                Some(serving) if serving.is_empty() => return Ok(()),
                _ if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
                Some(serving) => {
                    return Err(io::Error::other(format!(
                        "the stop exited 0, but {serving:?} still serve this fixture's socket"
                    )));
                }
                None => {
                    return Err(io::Error::other(
                        "who serves this fixture's socket cannot be read",
                    ));
                }
            }
        }
    }
}
impl PrivateCore {
    /// The file name this core runs as, lower case: the file the install's links resolve to (`hc` is often a link to
    /// `herdr-core`).
    fn core_name(&self) -> String {
        let real = std::fs::canonicalize(&self.bin).unwrap_or_else(|_| self.bin.clone());
        real.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase()
    }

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

    /// The holders of this fixture's core, from one process table, each with its start: on Unix the processes holding
    /// one of its holder sockets open (`held_by`); on Windows this core's `hold` processes on its holder pipes. None
    /// when the table or the sockets' holders cannot be read.
    fn holders(&self) -> Option<Vec<mux_agent::proc::Row>> {
        // The sockets are asked first and the table read after: a holder found is in that table unless it exited
        // since, so none that starts between the two reads is missed.
        #[cfg(unix)]
        let holds = {
            let pids = held_by(&self.dir, &self.holder_marks())?;
            move |r: &mux_agent::proc::Row| pids.contains(&r.pid)
        };
        let table = mux_agent::proc::host().table().ok()?;
        // Windows lists no pipe's holders. A holder there is this core's own binary whose first argument is `hold`
        // and whose `--socket` operand is one of this fixture's holder pipes (whose names carry its unique session),
        // as the core starts it: `herdr-core hold --socket <pipe>`. A process that only names the pipe elsewhere in its
        // arguments (an hc call running a program that mentions it, any other program) is none. The pipe itself is
        // never opened here, so no holder sees a connection it did not expect.
        #[cfg(windows)]
        let holds = {
            let (marks, core) = (self.holder_marks(), self.core_name());
            move |r: &mux_agent::proc::Row| {
                let Some(argv) = &r.argv else { return false };
                row_name(r).as_deref() == Some(core.as_str())
                    && argv.len() == 4
                    && argv[1] == "hold"
                    && argv[2] == "--socket"
                    && marks.iter().any(|m| argv[3].starts_with(m.as_str()))
            }
        };
        Some(table.into_iter().filter(|r| holds(r)).collect())
    }

    /// The processes that serve this fixture's socket or hold one of its holder sockets now, each with the start read
    /// from the same process table as the holders (so a pid reused after this read is never taken for one of them):
    /// none once its core and every holder are gone. None when that cannot be read.
    fn serving(&self) -> Option<Vec<(u32, Option<i64>)>> {
        // Each candidate is opened (its identity held where the OS gives a handle) and only then is ownership asked
        // again: a pid the sockets named that exited and was reused before the open names the new process, which the
        // second ask does not name. Read the other way, a reused pid would carry the stranger's start. A second ask
        // that names a process the first did not (one started in between) asks again; one that never settles is
        // unknown.
        let host = mux_agent::proc::host();
        let ask = || -> Option<Vec<u32>> {
            let mut pids = self.socket_servers()?;
            pids.extend(self.holders()?.iter().map(|r| r.pid));
            pids.sort_unstable();
            pids.dedup();
            Some(pids)
        };
        let mut pids = ask()?;
        for _ in 0..3 {
            let opened: Vec<_> = pids.iter().filter_map(|&pid| host.open(pid)).collect();
            let again = ask()?;
            if again.iter().all(|p| pids.contains(p)) {
                // Named both times but not opened: a server this process may not open (another user's, or one that
                // refuses the access asked for) still serves the sockets: unknown, not absent.
                if again
                    .iter()
                    .any(|p| !opened.iter().any(|o| o.pid == *p) && host.row(*p).is_some())
                {
                    return None;
                }
                return Some(
                    opened
                        .iter()
                        .filter(|o| again.contains(&o.pid))
                        .filter(|o| host.open(o.pid).map(|n| n.start) == Some(o.start))
                        .map(|o| (o.pid, Some(o.start)))
                        .collect(),
                );
            }
            pids = again;
        }
        None
    }

    /// The pids serving this fixture's own socket now (on Unix, holding it open under the path as given or its real
    /// path; on Windows the pipe's server), read from the OS, never by an hc call. None when that cannot be read.
    pub fn socket_servers(&self) -> Option<Vec<u32>> {
        let mut pids = Vec::new();
        let socket = PathBuf::from(&self.env.iter().find(|(k, _)| *k == "HC_SOCKET")?.1);
        #[cfg(unix)]
        {
            pids.extend(socket_holders(&socket)?);
            if let Ok(real) = fs::canonicalize(&socket)
                && real != socket
            {
                pids.extend(socket_holders(&real)?);
            }
        }
        #[cfg(windows)]
        pids.extend(pipe_server(&socket).ok()?);
        pids.sort_unstable();
        pids.dedup();
        Some(pids)
    }

    /// Ends what this fixture's core left running. `server stop` reaches only a core that answers: a holder whose
    /// core was killed keeps its kept shells, and any hc call after the stop (a member's launcher, a client still
    /// reporting) starts a new core on this socket. Each round stops such a core again, then ends every process serving
    /// this fixture's socket or holder sockets (`serving`, read from the OS: never by an hc call, which could start a
    /// core) and each of its descendants, through the identity it was opened with (`end`), and waits for them to leave
    /// the table. Nothing else is ever ended: a process is this fixture's only by the sockets it serves. The sweep is
    /// done only once nothing serves the sockets in two reads 500 ms apart, so a core an hc call started again in
    /// between is swept too. What still runs after the rounds is returned, so a failed kill is reported rather than
    /// leaked; an inventory that cannot be read, or something still serving the sockets, fails the sweep (`Err`):
    /// nothing then shows the folder is free.
    fn sweep(&mut self) -> Result<Vec<(u32, Option<i64>)>, String> {
        let host = mux_agent::proc::host();
        let mut left: Vec<(u32, Option<i64>)> = Vec::new();
        for _ in 0..5 {
            // Who serves the sockets is read before the stop: a core that closes its socket on the stop but lingers
            // is then still known, and must leave the table like any other.
            let before = self
                .serving()
                .ok_or("who serves this fixture's sockets cannot be read")?;
            for p in before {
                if !left.contains(&p) {
                    left.push(p);
                }
            }
            if self.started {
                let _ = run(self.command(&["server", "stop", "--json"]), &self.dir);
            }
            let serving = self
                .serving()
                .ok_or("who serves this fixture's sockets cannot be read")?;
            left = wait_gone_known(&left, Duration::from_secs(5));
            if serving.is_empty() && left.is_empty() {
                std::thread::sleep(Duration::from_millis(500));
                let again = self
                    .serving()
                    .ok_or("who serves this fixture's sockets cannot be read")?;
                if again.is_empty() {
                    return Ok(left);
                }
                continue;
            }
            let table = host.table().map_err(|e| format!("process table: {e}"))?;
            // By identity: a row of a serving pid under another start is another process that took the pid.
            for p in leftovers(&table, |r| serving.contains(&(r.pid, r.start))) {
                if !left.contains(&p) {
                    left.push(p);
                }
            }
            for &(pid, start) in &left {
                if let Some(opened) = start.and(host.open(pid)).filter(|o| Some(o.start) == start) {
                    end(opened);
                }
            }
            left = wait_gone_known(&left, Duration::from_secs(10));
            if !left.is_empty() {
                return Ok(left);
            }
        }
        match self.serving() {
            Some(serving) if serving.is_empty() => Ok(left),
            Some(serving) => Err(format!("{serving:?} still serve this fixture's sockets")),
            None => Err("who serves this fixture's sockets cannot be read".into()),
        }
    }

    /// The processes, other than this one, whose working folder is this fixture's folder or inside it (as given or
    /// its real path), read from the OS: what may still use the folder, a core not yet serving its socket among them.
    /// None when the table cannot be read. Windows does not read another process's folder here: none there, where a
    /// core that has not created its pipe yet is not seen.
    fn occupants(&self) -> Option<Vec<(u32, Option<i64>)>> {
        #[cfg(unix)]
        {
            let host = mux_agent::proc::host();
            let table = host.table().ok()?;
            let mut roots = vec![self.dir.clone()];
            if let Ok(real) = fs::canonicalize(&self.dir)
                && real != self.dir
            {
                roots.push(real);
            }
            Some(
                table
                    .iter()
                    .filter(|r| r.pid != std::process::id())
                    .filter(|r| {
                        host.cwd(r.pid)
                            .is_some_and(|c| roots.iter().any(|d| Path::new(&c).starts_with(d)))
                    })
                    .map(|r| (r.pid, r.start))
                    .collect(),
            )
        }
        #[cfg(windows)]
        Some(Vec::new())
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
        let mut swept = self.sweep();
        // A process still working in the folder may be a core that serves nothing yet: it is never ended for that (it
        // is not proven this fixture's), but the folder is kept while it runs. One that ends within the wait (a pane's
        // call outliving its multiplexer) frees it. One that binds this fixture's socket during the wait (a core a
        // pane's hc call started while the teardown ran) is then proven the fixture's: the sweep runs again and ends
        // it. A sweep starts only before the wait's end; one started just before it may run past it, by its own bounds.
        let occupied = match swept {
            Ok(ref left) if left.is_empty() => {
                let end = Instant::now() + Duration::from_secs(10);
                // The wait's start, marked in the folder for a test that must act inside it.
                let _ = fs::write(self.dir.join(OCCUPANT_WAIT), "");
                loop {
                    if Instant::now() < end && self.serving().is_none_or(|s| !s.is_empty()) {
                        swept = self.sweep();
                        if !swept.as_ref().is_ok_and(Vec::is_empty) {
                            break None;
                        }
                    }
                    match self.occupants() {
                        Some(o) if o.is_empty() => break None,
                        o if Instant::now() >= end => {
                            break Some(
                                o.map_or("who uses the folder cannot be read".into(), |o| {
                                    format!("processes still work in the fixture folder: {o:?}")
                                }),
                            );
                        }
                        _ => std::thread::sleep(Duration::from_millis(100)),
                    }
                }
            }
            _ => None,
        };
        self.clean = stopped && swept.as_ref().is_ok_and(Vec::is_empty) && occupied.is_none();
        let failure = match swept {
            Ok(left) if left.is_empty() => occupied,
            Ok(left) => Some(format!("private core processes still running: {left:?}")),
            Err(e) => Some(format!("private core sweep failed: {e}")),
        };
        if let Some(message) = failure {
            keep(&self.dir, &message);
            if std::thread::panicking() {
                note(&message);
            } else {
                panic!("{message}");
            }
        }
        self.clean
    }
}
/// The file `finish` writes in the fixture's folder when it starts waiting for the folder's occupants.
pub const OCCUPANT_WAIT: &str = "occupant-wait";

impl Drop for PrivateCore {
    fn drop(&mut self) {
        self.finish();
    }
}
/// The file name `r` runs, lower case: its path, else its first argument.
fn row_name(r: &mux_agent::proc::Row) -> Option<String> {
    let p = r
        .path
        .clone()
        .or_else(|| r.argv.as_ref().and_then(|a| a.first().cloned()))?;
    Some(p.rsplit(['/', '\\']).next()?.to_ascii_lowercase())
}

/// A line on stderr from a fixture's teardown, which may run while a test unwinds: a write that fails (stderr closed or
/// a broken pipe) is ignored, since `eprintln!` would panic, and a panic while unwinding aborts the whole test binary.
/// Marks `dir` kept: a core of this fixture may still run there. The marker file (`core-stop-failed`) is written for
/// a person to find, and the folder is also recorded in this process (`kept`), so a marker that cannot be written
/// never lets the folder be removed.
pub fn keep(dir: &Path, why: &str) {
    let _ = fs::write(dir.join("core-stop-failed"), why);
    KEPT.lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(dir.to_path_buf());
}

/// Whether `dir` is, or is inside, a folder this process marked kept (`keep`), or holds the marker file.
pub fn kept(dir: &Path) -> bool {
    dir.join("core-stop-failed").exists()
        || KEPT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|k| k.starts_with(dir) || dir.starts_with(k))
}

static KEPT: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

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

/// Whether `pid` with `start` is in the process table now (true when the table cannot be read). Not whether the pid
/// opens: on Windows a process that
/// exited still opens, with its start, while any handle to it is held (a test holds one so its pid is not reused).
pub fn listed(pid: u32, start: Option<i64>) -> bool {
    // A table that cannot be read shows nothing gone.
    let Ok(table) = mux_agent::proc::host().table() else {
        return true;
    };
    !still_listed(&table, &[(pid, start)]).is_empty()
}

/// `wait_gone_in` on this host's table, where a read that fails shows nothing gone: every process is still listed
/// until a table that could be read no longer lists it.
pub fn wait_gone_known(
    processes: &[(u32, Option<i64>)],
    limit: Duration,
) -> Vec<(u32, Option<i64>)> {
    let host = mux_agent::proc::host();
    wait_gone_known_in(|| host.table(), processes, limit)
}

/// `wait_gone_known` on the tables `table` reads.
pub fn wait_gone_known_in(
    mut table: impl FnMut() -> io::Result<Vec<mux_agent::proc::Row>>,
    processes: &[(u32, Option<i64>)],
    limit: Duration,
) -> Vec<(u32, Option<i64>)> {
    let all: Vec<mux_agent::proc::Row> = processes
        .iter()
        .map(|&(pid, start)| mux_agent::proc::Row {
            pid,
            ppid: 0,
            start,
            path: None,
            argv: None,
            image: None,
        })
        .collect();
    wait_gone_in(|| table().unwrap_or_else(|_| all.clone()), processes, limit)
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
            note(&format!("kill -9 {pid}: {}", io::Error::last_os_error()));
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
            note(&format!("taskkill /F /PID {pid}: {done:?}"));
        }
        done.success()
    }
}

/// Ends `opened` through the identity it was opened with, never by a bare pid: through its handle where the OS gives
/// one (Linux pidfd, Windows). macOS gives none, and its kill by `Os::kill` sends nothing; there the signal goes by pid,
/// only while the pid still opens with the same start (`shortcut`: the window is the instant between that check and
/// the signal). On Linux or Windows an identity without a handle is not ended (false). Whether it ended.
pub fn end(opened: mux_agent::proc::Opened) -> bool {
    let host = mux_agent::proc::host();
    if opened.handle().is_some() {
        return host.kill(opened);
    }
    // Only macOS lacks a handle by design; elsewhere an identity without one (a pidfd that could not be opened) is
    // not ended by pid.
    if !cfg!(target_os = "macos") {
        return false;
    }
    let (pid, start) = (opened.pid, opened.start);
    drop(opened);
    if host.open(pid).map(|o| o.start) != Some(start) {
        return true;
    }
    // shortcut: macOS has no process handle (no pidfd); the signal goes by pid right after the start check above, the
    // narrowest window there is without one.
    kill_pid(pid) && wait_gone_known(&[(pid, Some(start))], Duration::from_secs(5)).is_empty()
}

/// The `socket:[<inode>]` links of the Unix sockets bound at exactly `want` in a `/proc/net/unix` table, read as bytes:
/// another socket's name need not be UTF-8, and may hold spaces. The path is the rest of the line after the seven
/// fixed fields, so a socket named `<want> backup` is not `want`.
pub fn socket_inodes(table: &[u8], want: &[u8]) -> Vec<String> {
    table
        .split(|&b| b == b'\n')
        .skip(1)
        .filter_map(|l| {
            let mut rest = l;
            let mut fields = Vec::new();
            for _ in 0..7 {
                let start = rest.iter().position(|b| !b.is_ascii_whitespace())?;
                rest = &rest[start..];
                let len = rest
                    .iter()
                    .position(u8::is_ascii_whitespace)
                    .unwrap_or(rest.len());
                fields.push(&rest[..len]);
                rest = &rest[len..];
            }
            // One separator, then the path to the end of the line.
            let path = rest.strip_prefix(b" ")?;
            (path == want).then(|| format!("socket:[{}]", String::from_utf8_lossy(fields[6])))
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
        // A path that is not there holds nothing. Otherwise lsof exits 1 with nothing on stderr when nothing has the
        // socket open; any other failure (a message on stderr, another exit) says nothing of who holds it.
        if fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            return Some(Vec::new());
        }
        let mut lsof = Command::new("/usr/sbin/lsof");
        lsof.args(["-t", "-U", "-a"]).arg(path);
        let out = super::bounded::output(&mut lsof, Duration::from_secs(30)).ok()?;
        let nothing =
            out.status.code() == Some(1) && out.stdout.is_empty() && out.stderr.is_empty();
        if !out.status.success() && !nothing {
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
        // Another user's processes (root's among them) have descriptors this user cannot read, and a socket in this
        // user's private folder is held by one of this user's own: those are what is read. With an inode bound there
        // and no readable holder, a process whose descriptors cannot be read may hold it: unknown, not none.
        let mut found = Vec::new();
        let mut unreadable = false;
        for e in fs::read_dir("/proc").ok()?.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            match fs::read_dir(format!("/proc/{pid}/fd")) {
                Ok(fds) => {
                    if fds.flatten().any(|fd| {
                        fs::read_link(fd.path())
                            .is_ok_and(|l| inodes.iter().any(|i| l.as_os_str() == i.as_str()))
                    }) {
                        found.push(pid);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => unreadable = true,
            }
        }
        if found.is_empty() && unreadable {
            return None;
        }
        found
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
    // A folder that is gone holds no socket; one that cannot be read says nothing of who holds them.
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(pids),
        Err(_) => return None,
    };
    for e in entries {
        let e = e.ok()?;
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

/// The pid of the process serving the named pipe `pipe`: `Ok(None)` when no such pipe exists, an error when that
/// cannot be read (every instance stays busy, or the OS does not say). A client end is opened and the OS asked for the
/// pipe's server: only the process that created the pipe is named, never one that merely names it.
#[cfg(windows)]
pub fn pipe_server(pipe: &Path) -> io::Result<Option<u32>> {
    use std::os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows_sys::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, GENERIC_READ, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Pipes::{GetNamedPipeServerProcessId, WaitNamedPipeW};
    let name: Vec<u16> = pipe.as_os_str().encode_wide().chain([0]).collect();
    for _ in 0..20 {
        // SAFETY: a NUL-terminated name; opens a client end of an existing pipe, or fails.
        let raw = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            let error = io::Error::last_os_error();
            match error.raw_os_error().map(|c| c as u32) {
                Some(ERROR_FILE_NOT_FOUND) => return Ok(None),
                // Every instance busy: wait a moment for one, then try again.
                Some(ERROR_PIPE_BUSY) => {
                    // SAFETY: a NUL-terminated name.
                    unsafe { WaitNamedPipeW(name.as_ptr(), 250) };
                    continue;
                }
                _ => return Err(error),
            }
        }
        // SAFETY: a fresh handle nothing else owns.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut pid = 0u32;
        // SAFETY: a live client handle of a named pipe and one u32 to write.
        return if unsafe { GetNamedPipeServerProcessId(handle.as_raw_handle(), &mut pid) } != 0 {
            Ok(Some(pid))
        } else {
            Err(io::Error::last_os_error())
        };
    }
    Err(io::Error::other(format!(
        "{}: every instance stayed busy",
        pipe.display()
    )))
}
