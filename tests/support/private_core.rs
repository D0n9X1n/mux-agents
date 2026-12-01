//! A private hc core per fixture, inside a teardown root (`super::teardown`): a private HOME, XDG folders and TMPDIR,
//! a random `HC_SESSION` (`mt-<hex>`) and no `HC_SOCKET`, so hc finds the core by the private XDG_RUNTIME_DIR alone
//! (`<dir>/run/herdr-core/<session>.sock`; on Windows the session's pipe). Its start counts only with an uptime under
//! 10 s; then the core is registered on its root, whose release stops it through the one proof. Its hard kill is the
//! root's `crash`.
#![allow(dead_code)]
use super::teardown;
#[path = "private_env.rs"]
pub mod private_env;
use serde_json::Value;
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};
pub struct PrivateCore {
    bin: PathBuf,
    dir: PathBuf,
    pub env: Vec<(&'static str, OsString)>,
    root: teardown::Handle,
    // The core's link, once a start proved it this fixture's own: registered on the root.
    link: Option<std::sync::Arc<teardown::HcCore>>,
}
/// hc as the library runs it, but every call with exactly the private env of a fixture folder: the probe's
/// `hc --version` never inherits this process's HC_*, HOME or XDG_RUNTIME_DIR.
struct PrivateHc(Vec<(OsString, OsString)>);

impl mux_agent::hc::Hc for PrivateHc {
    fn find(&self, name: &str, path: &str) -> Option<PathBuf> {
        let image = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        mux_agent::mux::find_on_path(&image, path)
    }

    fn captured(
        &self,
        path: &Path,
        args: &[&str],
        timeout: Duration,
    ) -> mux_agent::error::Res<mux_agent::spawn::Out> {
        mux_agent::spawn::captured_env(path, args, timeout, &self.0)
            .map_err(|_| mux_agent::error::Refusal::internal("hc call failed"))
    }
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
            hc: Box::new(PrivateHc(private_env::private_vars(
                &private_env::fixture_dir("mxit-"),
            ))),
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
    /// A core in `dir`, which must be inside a live teardown root (a panic otherwise).
    pub fn new(bin: PathBuf, dir: &Path, path: &OsStr) -> Self {
        let root = teardown::Handle::of(dir).unwrap_or_else(|| {
            panic!(
                "a private core runs only inside a teardown root: {}",
                dir.display()
            )
        });
        // Short: a holder's socket, `<dir>/run/herdr-core/<session>.holder.<id>.sock`, must fit a Unix socket path.
        let session = format!("mt-{}", mux_agent::util::hex_id().unwrap());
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
        env.extend([
            ("PATH", path.to_owned()),
            ("HC_SESSION", session.into()),
            ("MUX_IT_DIR", dir.as_os_str().to_owned()),
            ("MUX_IT_ENTRY", env!("CARGO_BIN_EXE_mux-agent").into()),
            (
                mux_agent::state::lock::TEST_LOCKS,
                private_env::test_locks(dir).into_os_string(),
            ),
        ]);
        Self {
            bin,
            dir: dir.into(),
            env,
            root,
            link: None,
        }
    }
    fn os_env(&self) -> Vec<(OsString, OsString)> {
        self.env
            .iter()
            .map(|(k, v)| (OsString::from(k), v.clone()))
            .collect()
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
    /// 6b ambiguity 14: the core killed outright (the root's `crash`), then started again. The terminals it ran survive
    /// (hc's `hold`) and the restarted core adopts them as live: a core kill alone loses no member.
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

    /// `kill_hard`, killing each of `terminals` (from `terminal_of`) with the core, in one `crash`: every pid is one the
    /// core's own checked status or terminal list names, opened by handle before any signal. The restarted core finds
    /// those members' terminals gone: a Lost member. Each client is gone from the process table before the core starts
    /// again: a killed client still listed, its argv naming its conversation, is what `up` would name as its holder.
    pub fn kill_hard_with(&mut self, terminals: &[(u32, Option<i64>)]) {
        // The link this fixture registered at its first start; a core never started has no status, and panics below.
        let link = self.register();
        let core = teardown::CoreLink::status(link.as_ref())
            .expect("core status")
            .expect("a running core")
            .pid;
        let pids: Vec<u32> = std::iter::once(core)
            .chain(kill_order(terminals).into_iter().map(|(pid, _)| pid))
            .collect();
        self.root
            .crash(&pids)
            .unwrap_or_else(|e| panic!("crash of {pids:?}: {e}"));
        let clients: Vec<(u32, Option<i64>)> = terminals
            .chunks(2)
            .map(|pair| pair[0])
            .filter(|(_, start)| start.is_some())
            .collect();
        wait_gone(&clients, Duration::from_secs(30));
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            match teardown::CoreLink::start(link.as_ref()) {
                Ok(()) => break,
                Err(e) if Instant::now() < end => {
                    let _ = writeln!(io::stderr(), "core restart: {e}");
                    std::thread::sleep(Duration::from_millis(250));
                }
                Err(e) => panic!("the private core did not start again: {e}"),
            }
        }
    }
    /// Starts the core: proven this fixture's own (an uptime under 10 s, its endpoint inside the root) before it is
    /// registered on the root; a panic otherwise, and nothing is stopped.
    pub fn start(&mut self) {
        let link = self.register();
        teardown::CoreLink::start(link.as_ref()).expect("private core start");
    }
    /// Registers this fixture's core endpoint on the root before anything starts a core there, so whatever core runs
    /// on it when the root is released is stopped through the one proof. Once only.
    pub fn register(&mut self) -> std::sync::Arc<teardown::HcCore> {
        if let Some(link) = &self.link {
            return link.clone();
        }
        let link = std::sync::Arc::new(teardown::HcCore::new(
            self.bin.clone(),
            &self.os_env(),
            &self.root.path(),
        ));
        self.root.core(link.clone());
        self.link = Some(link.clone());
        link
    }
    /// The core's link once started: what its root stops it through.
    pub fn link(&self) -> Option<std::sync::Arc<teardown::HcCore>> {
        self.link.clone()
    }
    /// Stops the core through the one proof; the folder stays for the root's release. False, with a note, when the
    /// proof failed: the core is kept running and the root keeps its folder.
    pub fn stop(&mut self) -> bool {
        let Some(link) = &self.link else {
            return true;
        };
        match self.root.stop_core(link.as_ref()) {
            Ok(()) => true,
            Err(e) => {
                let _ = writeln!(io::stderr(), "private core retained: {e}");
                false
            }
        }
    }
}
impl Drop for PrivateCore {
    fn drop(&mut self) {
        // The root's release proves the stop again and decides the folder; a failure here is its to report.
        let _ = self.stop();
    }
}
pub fn run(mut c: Command, dir: &Path) -> io::Result<Value> {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let out = dir.join(format!("core-{n}.out"));
    let err = dir.join(format!("core-{n}.err"));
    // Under the harness's start lock: the core's supervisor lives on, so it must not start inside a pipe window.
    let child = super::bounded::start(
        c.stdin(Stdio::null())
            .stdout(fs::File::create(&out)?)
            .stderr(fs::File::create(&err)?),
    )?;
    let status = super::bounded::finish(child, Duration::from_secs(30))?;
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
