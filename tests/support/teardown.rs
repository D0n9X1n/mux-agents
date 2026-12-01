//! The teardown authority: the one maker of fixture folders, the one place that removes them, and the one fault
//! injection that signals a process this test did not spawn.
//!
//! - `Root::make` creates `<temp>/<prefix>g<MUX_AGENTS_GATE_ID>-<hex>` (or `<prefix><hex>` without a gate) with
//!   `create_dir`: an existing name is refused, never adopted, and nothing is removed first.
//! - A root is released on one proof only. For each hc core registered on it: a checked `server.status` names its pid
//!   and its holders; an exit handle opens on each of those pids; a second checked status names the same core pid;
//!   then `hc server stop --json` in the core's private environment; then every handle shows its exit. Then a fresh
//!   holder read (the process table and a connect to every endpoint) finds nothing naming the root, and every check a
//!   fixture registered passes. Anything else keeps the folder, and its `Drop` fails the test naming why.
//! - A core that will not stop is kept running and never signalled.
//! - A parent first releases every child root made in it, dropped or not, and is kept while any child is.
//! - `Handle::crash` is the one signal outside `Spawned::kill`: only pids the registered core's own checked replies
//!   name, each through a handle opened (and its start checked) before the signal.
#![allow(dead_code)]
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long a stopped core and its holders have to exit, and the holder read to come out clean. A bound on a failure
/// only: every wait ends as soon as its condition holds.
const GONE: Duration = Duration::from_secs(30);
/// The bound of one hc call or one raw request.
const CALL: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(100);
/// How long a gone core's holders get to leave by themselves before a core is started to adopt them.
const BRIEF: Duration = Duration::from_secs(2);

/// A fixture folder's name: `<prefix>g<gate>-<hex>` under a gate, else `<prefix><hex>`.
/// The one maker's name (`mux_agent::util::fixture_name_for`): tagged only by a gate id that is all digits.
pub fn root_name(prefix: &str, gate: Option<&str>, hex: &str) -> String {
    mux_agent::util::fixture_name_for(prefix, gate, hex)
}

/// Where fixture folders are made: `/tmp` on Unix (short, for socket paths), the temp folder on Windows.
pub fn temp_base() -> PathBuf {
    if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Gone,
    Kept(Vec<String>),
}

/// What a core's own checked `server.status` reply names: its pid and the pid of each holder it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub pid: u32,
    pub holders: Vec<u32>,
}

/// One registered hc core, reached only through its private environment and endpoint.
pub trait CoreLink: Send + Sync {
    /// Its checked status; None when nothing listens on its endpoint (no core runs there).
    fn status(&self) -> Result<Option<Status>, String>;
    /// The pids its checked `terminal.list` names (each terminal's and its foreground's).
    fn terminal_pids(&self) -> Result<Vec<u32>, String>;
    /// `hc server stop --json`, in the core's private environment.
    fn stop(&self) -> Result<(), String>;
    /// `hc server start --json`, in the core's private environment: Ok only for a core it started just now (an uptime
    /// under 10 s), never one that was there before.
    fn start(&self) -> Result<(), String> {
        Err("this core cannot be started again".into())
    }
    fn endpoint(&self) -> PathBuf;
}

/// An exit handle on one pid, opened while the pid was proven: a pidfd, a kqueue NOTE_EXIT, a SYNCHRONIZE handle.
pub trait Watch: Send {
    /// Whether the exit of the process it opened is seen within `within`.
    fn exited(&self, within: Duration) -> bool;
    /// SIGKILL (TerminateProcess) through the handle, only while no exit is seen; a handle opened without the right
    /// to signal refuses.
    fn signal(&self) -> Result<(), String>;
}

pub trait ProcOs: Send + Sync {
    fn watch(&self, pid: u32, kill: bool) -> Result<Box<dyn Watch>, String>;
    fn start(&self, pid: u32) -> Option<i64>;
}

/// What the holder read looks for: the root as given and as resolved, and every endpoint registered on it.
pub struct Spellings {
    pub roots: Vec<PathBuf>,
    pub endpoints: Vec<PathBuf>,
}

pub trait Holders: Send + Sync {
    /// Ok once nothing holds the root; else what holds it, or why that cannot be told.
    fn settle(&self, spellings: &Spellings) -> Result<(), String>;
    /// One read now, without waiting for the holders to go.
    fn now(&self, spellings: &Spellings) -> Result<(), String> {
        self.settle(spellings)
    }
}

/// The OS seams a root decides with: real ones (`Parts::host`), or fakes in the authority's own tests.
pub struct Parts {
    pub os: Arc<dyn ProcOs>,
    pub holders: Arc<dyn Holders>,
}

impl Parts {
    pub fn host() -> Parts {
        Parts {
            os: Arc::new(HostOs),
            holders: Arc::new(TableHolders {
                table: Box::new(|| mux_agent::proc::host().table()),
                connect: Box::new(reach),
                within: GONE,
            }),
        }
    }
}

/// The `server.status` reply to request `id` in `line`: refused unless it is that request's result, with a pid and a
/// holders list whose every entry has a pid.
pub fn parse_status(line: &[u8], id: u64) -> Result<Status, String> {
    let result = mux_agent::goals::rpc::response(line, id).map_err(|e| format!("{e:?}"))?;
    let pid = |v: &serde_json::Value| v.as_u64().and_then(|p| u32::try_from(p).ok());
    let core = pid(&result["pid"]).ok_or("a status without a pid")?;
    let holders = result["holders"]
        .as_array()
        .ok_or("a status without its holders")?
        .iter()
        .map(|h| pid(&h["pid"]).ok_or("a holder without a pid"))
        .collect::<Result<_, _>>()?;
    Ok(Status { pid: core, holders })
}

/// The pid of a core `hc server start --json` started just now: refused unless its uptime is under 10 s.
pub fn parse_started(v: &serde_json::Value) -> Result<u32, String> {
    let uptime = v["uptime_ms"]
        .as_u64()
        .ok_or_else(|| format!("a start without an uptime: {v}"))?;
    if uptime >= 10_000 {
        return Err(format!(
            "a core up {uptime} ms was not started now: not this fixture's"
        ));
    }
    v["pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .ok_or_else(|| format!("a start without a pid: {v}"))
}

/// Another check a fixture registers, read fresh at every release (a multiplexer server that must be gone).
pub type Check = Box<dyn Fn() -> Result<(), String> + Send + Sync>;

struct Inner {
    path: PathBuf,
    literal: PathBuf,
    parts: Parts,
    cores: Vec<Arc<dyn CoreLink>>,
    endpoints: Vec<PathBuf>,
    checks: Vec<Check>,
    children: Vec<Arc<Mutex<Inner>>>,
    gone: bool,
    // A removal that failed part way: the folder is no longer what was proven, so it is never removed again.
    broken: Option<String>,
}

/// How a core's proof ended: it ran, was stopped and every pid it named exited; or nothing answered on its endpoint.
enum Stopped {
    Proven,
    NotRunning,
}

/// Every root made in this process, so a fixture finds the root its folder is in (`Handle::of`).
fn registry() -> MutexGuard<'static, Vec<std::sync::Weak<Mutex<Inner>>>> {
    static ROOTS: Mutex<Vec<std::sync::Weak<Mutex<Inner>>>> = Mutex::new(Vec::new());
    ROOTS.lock().unwrap_or_else(|p| p.into_inner())
}

fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(|p| p.into_inner())
}

impl Inner {
    fn release(&mut self) -> Verdict {
        if self.gone {
            return Verdict::Gone;
        }
        if let Some(why) = &self.broken {
            return Verdict::Kept(vec![why.clone()]);
        }
        let mut why = Vec::new();
        for child in &self.children {
            let mut child = lock(child);
            if let Verdict::Kept(said) = child.release() {
                why.push(format!(
                    "the folder {} inside it is kept: {}",
                    child.path.display(),
                    said.join("; ")
                ));
            }
        }
        let mut gone = Vec::new();
        for core in &self.cores {
            match self.stop(core.as_ref()) {
                Ok(Stopped::Proven) => {}
                Ok(Stopped::NotRunning) => gone.push(core.clone()),
                Err(e) => why.push(e),
            }
        }
        // A core that is gone (crashed) leaves its holders running, and nothing may signal them: a new core on the
        // same private endpoint adopts them, and is stopped through the one proof.
        if why.is_empty() && !gone.is_empty() && self.held_after(BRIEF) {
            for core in gone {
                let adopted = core.start().and_then(|()| match self.stop(core.as_ref())? {
                    Stopped::Proven => Ok(()),
                    Stopped::NotRunning => {
                        Err("the core started to adopt its holders does not answer".into())
                    }
                });
                if let Err(e) = adopted {
                    why.push(format!(
                        "adopting the holders at {}: {e}",
                        core.endpoint().display()
                    ));
                }
            }
        }
        for check in &self.checks {
            if let Err(e) = check() {
                why.push(e);
            }
        }
        if why.is_empty()
            && let Err(e) = self.parts.holders.settle(&self.spellings())
        {
            why.push(format!("held: {e}"));
        }
        // Last, every core's own endpoint once more: a core an hc call started again after its stop (an hc client the
        // fixture did not end first) answers there, and its process may name nothing the holder read sees.
        if why.is_empty() {
            for core in &self.cores {
                match core.status() {
                    Ok(None) => {}
                    Ok(Some(s)) => {
                        // Stopped too, through the same proof, so a failing test leaks nothing; the folder is kept
                        // either way: something ran hc after the stop.
                        let again = match self.stop(core.as_ref()) {
                            Ok(_) => "stopped again through hc".to_string(),
                            Err(e) => format!("not stopped: {e}"),
                        };
                        why.push(format!(
                            "pid {} answers on {} after its stop: a core started again ({again}); never signalled",
                            s.pid,
                            core.endpoint().display()
                        ));
                    }
                    Err(e) => why.push(format!(
                        "{} cannot be shown free after its stop: {e}",
                        core.endpoint().display()
                    )),
                }
            }
        }
        if !why.is_empty() {
            return Verdict::Kept(why);
        }
        match std::fs::remove_dir_all(&self.path) {
            Ok(()) => {
                self.gone = true;
                Verdict::Gone
            }
            Err(e) => {
                let said = format!("the removal of {} failed: {e}", self.path.display());
                self.broken = Some(said.clone());
                Verdict::Kept(vec![said])
            }
        }
    }

    // The one proof for one core: checked status, exit handles on its pid and its holders, the same pid again, the
    // stop, every exit seen. A core that does not answer is no core: the holder read decides.
    fn stop(&self, core: &dyn CoreLink) -> Result<Stopped, String> {
        let at = core.endpoint();
        let Some(first) = core
            .status()
            .map_err(|e| format!("the core at {}: {e}", at.display()))?
        else {
            return Ok(Stopped::NotRunning);
        };
        let pid = first.pid;
        let mut watches = Vec::new();
        for p in std::iter::once(pid).chain(first.holders.iter().copied()) {
            let w = self
                .parts
                .os
                .watch(p, false)
                .map_err(|e| format!("pid {p} (of the core pid {pid}): no exit handle: {e}"))?;
            watches.push((p, w));
        }
        match core.status() {
            Ok(Some(s)) if s.pid == pid => {}
            Ok(None) if watches[0].1.exited(Duration::ZERO) => return Ok(Stopped::Proven),
            other => {
                return Err(format!(
                    "pid {pid}: the core no longer answers as itself ({other:?}), so its handle proves nothing"
                ));
            }
        }
        core.stop().map_err(|e| {
            format!(
                "pid {pid}: hc server stop failed ({e}); the core is kept running, never signalled"
            )
        })?;
        let end = Instant::now() + GONE;
        for (p, w) in &watches {
            let left = end.saturating_duration_since(Instant::now());
            if !w.exited(left) {
                return Err(format!(
                    "pid {p} (of the core pid {pid}) did not exit within {GONE:?} of the stop; never signalled"
                ));
            }
        }
        Ok(Stopped::Proven)
    }

    // Whether the root is still held after reading again for up to `within`: holders that leave by themselves are
    // waited out before a core is started to adopt them.
    fn held_after(&self, within: Duration) -> bool {
        let end = Instant::now() + within;
        loop {
            if self.parts.holders.now(&self.spellings()).is_ok() {
                return false;
            }
            if Instant::now() >= end {
                return true;
            }
            std::thread::sleep(TICK);
        }
    }

    fn spellings(&self) -> Spellings {
        let mut roots = vec![self.literal.clone()];
        let mut push = |p: PathBuf| {
            if !roots.contains(&p) {
                roots.push(p);
            }
        };
        push(self.path.clone());
        // Windows: canonicalize gives the verbatim `\\?\C:\...`; a command line names `C:\...`.
        if let Some(plain) = self.path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
            push(PathBuf::from(plain));
        }
        let mut endpoints: Vec<PathBuf> = self.cores.iter().map(|c| c.endpoint()).collect();
        endpoints.extend(self.endpoints.iter().cloned());
        Spellings { roots, endpoints }
    }

    // The pids the registered cores' own checked replies name now: each core, its holders, its terminals.
    fn named(&self) -> Result<Vec<u32>, String> {
        let mut named = Vec::new();
        for core in &self.cores {
            // A core that is not running names nothing.
            let Some(s) = core.status()? else { continue };
            named.push(s.pid);
            named.extend(s.holders);
            named.extend(core.terminal_pids()?);
        }
        Ok(named)
    }
}

/// A handle on a root that never releases it: what a fixture inside the root keeps.
#[derive(Clone)]
pub struct Handle(Arc<Mutex<Inner>>);

impl Handle {
    /// The deepest live root whose folder holds `dir`.
    pub fn of(dir: &Path) -> Option<Handle> {
        let mut live = registry();
        live.retain(|w| w.strong_count() > 0);
        let mut best: Option<(usize, Arc<Mutex<Inner>>)> = None;
        for w in live.iter() {
            let Some(inner) = w.upgrade() else { continue };
            let depth = {
                let i = lock(&inner);
                if i.gone {
                    continue;
                }
                let held = [&i.path, &i.literal]
                    .into_iter()
                    .find(|p| dir.starts_with(p));
                match held {
                    Some(p) => p.components().count(),
                    None => continue,
                }
            };
            if best.as_ref().is_none_or(|(d, _)| depth > *d) {
                best = Some((depth, inner));
            }
        }
        best.map(|(_, inner)| Handle(inner))
    }
    pub fn path(&self) -> PathBuf {
        lock(&self.0).path.clone()
    }
    /// Registers a core by its endpoint; a later link for the same endpoint replaces the earlier one, so each core
    /// is asked once per release, by the newest link that speaks for it.
    pub fn core(&self, link: Arc<dyn CoreLink>) {
        let mut inner = lock(&self.0);
        let at = link.endpoint();
        inner.cores.retain(|c| c.endpoint() != at);
        inner.cores.push(link);
    }
    /// An endpoint that must refuse a connect before the root goes (a multiplexer server's socket).
    pub fn endpoint(&self, path: PathBuf) {
        lock(&self.0).endpoints.push(path);
    }
    pub fn check(&self, check: Check) {
        lock(&self.0).checks.push(check);
    }
    /// A failure a fixture saw at its own teardown (a server that outlived kill-server): the folder is kept.
    pub fn fault(&self, why: String) {
        lock(&self.0)
            .checks
            .push(Box::new(move || Err(why.clone())));
    }
    /// Every endpoint registered on the root: each core's, and each one a fixture added.
    pub fn endpoints(&self) -> Vec<PathBuf> {
        lock(&self.0).spellings().endpoints
    }
    /// The root's verdict now, from a handle (the release a `Root` runs on drop); the folder goes if it is Gone.
    pub fn release_now(&self) -> Verdict {
        lock(&self.0).release()
    }
    /// The pids the registered cores' own checked replies name now.
    pub fn named(&self) -> Result<Vec<u32>, String> {
        lock(&self.0).named()
    }
    /// The one proof for `link` now, the folder kept: a stop in the middle of a test.
    pub fn stop_core(&self, link: &dyn CoreLink) -> Result<(), String> {
        lock(&self.0).stop(link).map(|_| ())
    }
    /// Fault injection, tests only: SIGKILL (TerminateProcess) of each of `pids`, every one named by a registered core's
    /// own checked status or terminal list. Each is opened by handle and its start checked before any signal, the
    /// replies are read again with every handle open, and a signal goes only while its handle shows no exit; then each
    /// exit is waited on. Anything else signals nothing and is an error.
    pub fn crash(&self, pids: &[u32]) -> Result<(), String> {
        let inner = lock(&self.0);
        let named = inner.named()?;
        if let Some(p) = pids.iter().find(|p| !named.contains(p)) {
            return Err(format!(
                "pid {p} is not named by this fixture's core (it names {named:?})"
            ));
        }
        let os = &inner.parts.os;
        let mut watches = Vec::new();
        for &p in pids {
            let before = os
                .start(p)
                .ok_or_else(|| format!("pid {p}: its start cannot be read"))?;
            let w = os.watch(p, true)?;
            let after = os.start(p);
            if after != Some(before) {
                return Err(format!(
                    "pid {p}: its start changed ({before} then {after:?}): another process"
                ));
            }
            watches.push((p, w));
        }
        let again = inner.named()?;
        if let Some(p) = pids.iter().find(|p| !again.contains(p)) {
            return Err(format!("pid {p} is no longer named by this fixture's core"));
        }
        let mut sent = false;
        for (p, w) in &watches {
            // A zero-timeout look right before the signal: a queued exit means the pid may name another process now,
            // so nothing goes to it. Before any signal that refuses the call; after one, it is a process that ended
            // with an earlier one (a client whose holder was just killed), which is what the crash wanted.
            if w.exited(Duration::ZERO) {
                if sent {
                    continue;
                }
                return Err(format!(
                    "pid {p}: its exit was queued before the signal; nothing sent"
                ));
            }
            w.signal().map_err(|e| format!("pid {p}: {e}"))?;
            sent = true;
            if !w.exited(GONE) {
                return Err(format!(
                    "pid {p} did not exit within {GONE:?} of its signal"
                ));
            }
        }
        Ok(())
    }
}

pub struct Root {
    handle: Handle,
    path: PathBuf,
}

impl Root {
    /// A new fixture folder under the temp base, released with the host's own reads.
    pub fn make(prefix: &str) -> Root {
        Root::make_in(&temp_base(), prefix, hex, Parts::host())
            .unwrap_or_else(|e| panic!("a new {prefix} fixture folder: {e}"))
    }
    pub fn make_in(
        parent: &Path,
        prefix: &str,
        hex: impl FnOnce() -> String,
        parts: Parts,
    ) -> io::Result<Root> {
        let gate = std::env::var("MUX_AGENTS_GATE_ID")
            .ok()
            .filter(|g| !g.is_empty());
        let literal = parent.join(root_name(prefix, gate.as_deref(), &hex()));
        make_dir(&literal)?;
        let path = std::fs::canonicalize(&literal)?;
        let root = Root {
            path: path.clone(),
            handle: Handle(Arc::new(Mutex::new(Inner {
                path,
                literal,
                parts,
                cores: Vec::new(),
                endpoints: Vec::new(),
                checks: Vec::new(),
                children: Vec::new(),
                gone: false,
                broken: None,
            }))),
        };
        registry().push(Arc::downgrade(&root.handle.0));
        Ok(root)
    }
    /// A new folder inside this one, released before it, and keeping it while the child is kept.
    pub fn child(&self, prefix: &str) -> Root {
        self.child_in(prefix, hex, Parts::host())
            .unwrap_or_else(|e| panic!("a new {prefix} fixture folder: {e}"))
    }
    pub fn child_in(
        &self,
        prefix: &str,
        hex: impl FnOnce() -> String,
        parts: Parts,
    ) -> io::Result<Root> {
        let child = Root::make_in(&self.path, prefix, hex, parts)?;
        lock(&self.handle.0).children.push(child.handle.0.clone());
        Ok(child)
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn join(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.path.join(rel)
    }
    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }
    pub fn release(&self) -> Verdict {
        lock(&self.handle.0).release()
    }
}

fn hex() -> String {
    mux_agent::util::hex_id().expect("random bytes")
}

#[cfg(unix)]
fn make_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(windows)]
fn make_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir(path)
}

impl Drop for Root {
    fn drop(&mut self) {
        if let Verdict::Kept(why) = self.release() {
            let message = format!(
                "fixture folder kept at {}: {}",
                self.path().display(),
                why.join("; ")
            );
            if std::thread::panicking() {
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "{message}");
            } else {
                panic!("{message}");
            }
        }
    }
}

/// What a connect to an endpoint found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Refused,
    Accepted,
    Unknown,
}

/// A connect to `endpoint` now: refused only for nothing there or nothing listening.
pub fn reach(endpoint: &Path) -> Reach {
    #[cfg(unix)]
    {
        match std::os::unix::net::UnixStream::connect(endpoint) {
            Ok(_) => Reach::Accepted,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                Reach::Refused
            }
            // A path that holds no socket (a plain file a failed start left) has nothing listening on it. Followed
            // as connect follows it; anything else that cannot be read cannot be told.
            Err(_) => {
                use std::os::unix::fs::FileTypeExt;
                match std::fs::metadata(endpoint) {
                    Ok(m) if !m.file_type().is_socket() => Reach::Refused,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Reach::Refused,
                    _ => Reach::Unknown,
                }
            }
        }
    }
    #[cfg(windows)]
    {
        use mux_agent::goals::rpc::{Failed, connect};
        match connect(endpoint, Instant::now() + Duration::from_secs(5)) {
            Ok(_) => Reach::Accepted,
            Err(Failed::Down) => Reach::Refused,
            Err(_) => Reach::Unknown,
        }
    }
}

type TableFn = dyn Fn() -> io::Result<Vec<mux_agent::proc::Row>> + Send + Sync;
type ConnectFn = dyn Fn(&Path) -> Reach + Send + Sync;

/// The holder read: the process table and a connect to every endpoint, both injected; read again until clean, for at
/// most `within`.
pub struct TableHolders {
    pub table: Box<TableFn>,
    pub connect: Box<ConnectFn>,
    pub within: Duration,
}

impl Holders for TableHolders {
    fn now(&self, spellings: &Spellings) -> Result<(), String> {
        self.read(spellings)
    }
    fn settle(&self, spellings: &Spellings) -> Result<(), String> {
        let end = Instant::now() + self.within;
        loop {
            let read = self.read(spellings);
            if read.is_ok() || Instant::now() >= end {
                return read;
            }
            std::thread::sleep(TICK);
        }
    }
}

impl TableHolders {
    fn read(&self, spellings: &Spellings) -> Result<(), String> {
        let rows =
            (self.table)().map_err(|e| format!("the process table could not be read: {e}"))?;
        let roots: Vec<String> = spellings
            .roots
            .iter()
            .map(|r| r.to_string_lossy().into_owned())
            .collect();
        let stems: Vec<String> = spellings
            .endpoints
            .iter()
            .map(|e| {
                let e = e.to_string_lossy();
                e.strip_suffix(".sock").unwrap_or(&e).to_string()
            })
            .collect();
        let mut held = Vec::new();
        for r in &rows {
            let words = r.argv.iter().flatten().chain(r.path.iter());
            let names = |w: &&String| {
                roots.iter().any(|root| names_root(w, root))
                    || stems.iter().any(|st| names_endpoint(w, st))
            };
            if let Some(word) = words.into_iter().find(names) {
                held.push(format!("pid {} names it: {word}", r.pid));
            } else if r.argv.is_none() && is_core(r) {
                held.push(format!(
                    "pid {}: an hc whose command line cannot be read",
                    r.pid
                ));
            }
        }
        for e in &spellings.endpoints {
            match (self.connect)(e) {
                Reach::Refused => {}
                Reach::Accepted => held.push(format!("{} accepts a connection", e.display())),
                Reach::Unknown => held.push(format!("{} cannot be shown refused", e.display())),
            }
        }
        if held.is_empty() {
            Ok(())
        } else {
            Err(held.join("; "))
        }
    }
}

/// A row whose image or executable is `herdr-core` or `hc` (`.exe` on Windows), in any case.
fn is_core(r: &mux_agent::proc::Row) -> bool {
    let names = r.image.iter().chain(r.path.iter());
    names.into_iter().any(|n| {
        let file = n
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let file = file.strip_suffix(".exe").unwrap_or(&file);
        mux_agent::hc::INSTALL_NAMES.contains(&file)
    })
}

/// The characters that may stand right before a path in a command-line word: its start, `NAME=`, `--flag=`, a list
/// separator or a quote.
const BEFORE: [char; 9] = ['=', ':', ',', ';', '"', '\'', ' ', '\t', '('];

/// Whether `word` names `root` as whole path components. The spellings checked are the ones the caller lists (the
/// root as given, as canonicalized, and on Windows without the `\\?\` prefix), each matched exactly: it must start the
/// word or follow one of `BEFORE`, and end the word, a `/` or `\`, or one of `BEFORE`. Windows compares without case,
/// as its file system does. `/t/mxt-10` does not name `/t/mxt-1`, nor does `/x/t/mxt-1`.
pub fn names_root(word: &str, root: &str) -> bool {
    let (word, root) = if cfg!(windows) {
        (word.to_lowercase(), root.to_lowercase())
    } else {
        (word.to_string(), root.to_string())
    };
    word.match_indices(&root).any(|(at, _)| {
        let before = word[..at].chars().next_back();
        let after = word[at + root.len()..].chars().next();
        before.is_none_or(|c| BEFORE.contains(&c))
            && after.is_none_or(|c| c == '/' || c == '\\' || BEFORE.contains(&c))
    })
}

/// Whether `word` names the endpoint whose name without `.sock` is `stem`: the endpoint itself, or one of its holders'
/// sockets, `<stem>.holder.<id>.sock` (a Windows holder's command line names its pipe, not the folder). Bounded as
/// `names_root` is before the stem; after it, only the end of the word, `.sock` or `.holder.`. Windows ignores case.
pub fn names_endpoint(word: &str, stem: &str) -> bool {
    let (word, stem) = if cfg!(windows) {
        (word.to_lowercase(), stem.to_lowercase())
    } else {
        (word.to_string(), stem.to_string())
    };
    word.match_indices(&stem).any(|(at, _)| {
        let before = word[..at].chars().next_back();
        let rest = &word[at + stem.len()..];
        before.is_none_or(|c| BEFORE.contains(&c))
            && (rest.is_empty() || rest == ".sock" || rest.starts_with(".holder."))
    })
}

/// The real core link: `hc` run in exactly the core's private environment, and raw requests on its own endpoint.
pub struct HcCore {
    hc: PathBuf,
    env: Vec<(OsString, OsString)>,
    cwd: PathBuf,
    endpoint: PathBuf,
}

impl HcCore {
    /// For a core whose private environment is `env`, inside `root`. Refused (a panic) unless that environment names
    /// a private HOME and XDG_RUNTIME_DIR, sets no HC_* but HC_SESSION, and its endpoint is the core's own: inside
    /// the root on Unix; on Windows a pipe named by its own HC_SESSION.
    pub fn new(hc: PathBuf, env: &[(OsString, OsString)], root: &Path) -> HcCore {
        let get = |k: &str| {
            env.iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.to_string_lossy().into_owned())
        };
        if let Some((k, _)) = env.iter().find(|(k, _)| {
            let k = k.to_string_lossy().to_ascii_uppercase();
            k.starts_with("HC_") && k != "HC_SESSION"
        }) {
            panic!("a core's private environment sets {k:?}");
        }
        let session = get("HC_SESSION");
        let pairs: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        let endpoint = mux_agent::goals::keeper_spec::endpoint(
            &mux_agent::ctx::Env::from_pairs(pairs),
            session.as_deref(),
            cfg!(windows),
        )
        .map(PathBuf::from)
        .expect("the private environment names the core's endpoint");
        // Both sides resolved: a fixture may name its folder by the literal `/tmp/...` while the root is `/private/tmp`.
        let real = |p: &Path| std::fs::canonicalize(p).ok();
        let root_real = real(root).expect("the root exists");
        let inside = |k: &str| {
            get(k).is_some_and(|v| real(Path::new(&v)).is_some_and(|v| v.starts_with(&root_real)))
        };
        assert!(
            inside("HOME") || inside("USERPROFILE"),
            "a core's HOME is not inside {}",
            root.display()
        );
        if cfg!(windows) {
            assert!(session.is_some(), "a Windows core needs its own HC_SESSION");
        } else {
            let run = get("XDG_RUNTIME_DIR").unwrap_or_default();
            assert!(
                inside("XDG_RUNTIME_DIR") && !run.is_empty() && endpoint.starts_with(&run),
                "a core's endpoint {} is not inside {}",
                endpoint.display(),
                root.display()
            );
        }
        HcCore {
            hc,
            env: env.to_vec(),
            cwd: root.to_path_buf(),
            endpoint,
        }
    }

    /// `hc <args>` in exactly the private environment, bounded: its stdout, or why it failed.
    pub fn hc(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        let mut c = std::process::Command::new(&self.hc);
        c.env_clear()
            .envs(self.env.iter().cloned())
            .args(args)
            .current_dir(&self.cwd);
        let out = super::bounded::output(&mut c, CALL)
            .map_err(|e| format!("hc {}: {e}", args.join(" ")))?;
        if !out.status.success() {
            return Err(format!(
                "hc {}: {} {}",
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(out.stdout)
    }

    fn call(&self, method: &str) -> Result<Option<Vec<u8>>, String> {
        use mux_agent::goals::rpc::{Failed, connect};
        let deadline = Instant::now() + CALL;
        let mut conn = match connect(&self.endpoint, deadline) {
            Ok(c) => c,
            Err(Failed::Down) => return Ok(None),
            Err(e) => return Err(format!("{method}: {e:?}")),
        };
        let id = request_id();
        let line = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": {}});
        conn.send(&line, deadline)
            .map_err(|e| format!("{method}: {e:?}"))?;
        let reply = conn
            .next_line(deadline)
            .map_err(|e| format!("{method}: {e:?}"))?;
        // The id travels with the reply, so it is checked by the parser of each method.
        let mut tagged = id.to_le_bytes().to_vec();
        tagged.extend(reply);
        Ok(Some(tagged))
    }
}

fn request_id() -> u64 {
    let mut b = [0u8; 8];
    mux_agent::util::random_bytes(&mut b).expect("random bytes");
    // Below 2^53, so a JSON number holds it exactly.
    u64::from_le_bytes(b) >> 12
}

fn untag(tagged: &[u8]) -> (u64, &[u8]) {
    let (id, line) = tagged.split_at(8);
    (u64::from_le_bytes(id.try_into().unwrap()), line)
}

/// The pids a `terminal.list` reply to request `id` names: each terminal's pid and its foreground's.
pub fn parse_terminal_pids(line: &[u8], id: u64) -> Result<Vec<u32>, String> {
    let result = mux_agent::goals::rpc::response(line, id).map_err(|e| format!("{e:?}"))?;
    let list = result["terminals"]
        .as_array()
        .ok_or("a list without terminals")?;
    let pid = |v: &serde_json::Value| v.as_u64().and_then(|p| u32::try_from(p).ok());
    Ok(list
        .iter()
        .flat_map(|t| [pid(&t["pid"]), pid(&t["foreground"]["pid"])])
        .flatten()
        .collect())
}

impl CoreLink for HcCore {
    fn status(&self) -> Result<Option<Status>, String> {
        let Some(tagged) = self.call("server.status")? else {
            return Ok(None);
        };
        let (id, line) = untag(&tagged);
        parse_status(line, id).map(Some)
    }
    fn terminal_pids(&self) -> Result<Vec<u32>, String> {
        let tagged = self.call("terminal.list")?.ok_or("no core answers")?;
        let (id, line) = untag(&tagged);
        parse_terminal_pids(line, id)
    }
    fn stop(&self) -> Result<(), String> {
        self.hc(&["server", "stop", "--json"]).map(|_| ())
    }
    fn start(&self) -> Result<(), String> {
        let out = self.hc(&["server", "start", "--json"])?;
        let v: serde_json::Value =
            serde_json::from_slice(&out).map_err(|e| format!("hc server start: {e}"))?;
        parse_started(&v).map(|_| ())
    }
    fn endpoint(&self) -> PathBuf {
        self.endpoint.clone()
    }
}

/// The host's exit handles.
pub struct HostOs;

impl ProcOs for HostOs {
    fn watch(&self, pid: u32, kill: bool) -> Result<Box<dyn Watch>, String> {
        os::open(pid, kill).map(|w| Box::new(w) as Box<dyn Watch>)
    }
    fn start(&self, pid: u32) -> Option<i64> {
        mux_agent::proc::host().row(pid).and_then(|r| r.start)
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::time::{Duration, Instant};

    pub struct Exit {
        fd: OwnedFd,
        kill: bool,
    }

    pub fn open(pid: u32, kill: bool) -> Result<Exit, String> {
        let p = libc::pid_t::try_from(pid)
            .ok()
            .filter(|&p| p > 0)
            .ok_or("not a pid")?;
        // SAFETY: pidfd_open takes a pid and flags and returns a new fd or -1.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, p, 0) };
        if fd < 0 {
            return Err(format!("pidfd_open: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: a fresh fd nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        Ok(Exit { fd, kill })
    }

    impl super::Watch for Exit {
        fn exited(&self, within: Duration) -> bool {
            let end = Instant::now() + within;
            loop {
                let mut item = libc::pollfd {
                    fd: self.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let ms = end
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .min(i32::MAX as u128) as i32;
                // SAFETY: one live pollfd.
                let n = unsafe { libc::poll(&mut item, 1, ms) };
                if n >= 0
                    || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                {
                    return mux_agent::parse::poll_shows_exit(n, item.revents);
                }
            }
        }
        fn signal(&self) -> Result<(), String> {
            if !self.kill {
                return Err("its handle was opened without the right to signal".into());
            }
            if self.exited(Duration::ZERO) {
                return Err("its exit was seen before the signal; nothing sent".into());
            }
            // SAFETY: a live pidfd; a null siginfo asks for a plain SIGKILL.
            let r = unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    self.fd.as_raw_fd(),
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                )
            };
            if r == 0 {
                Ok(())
            } else {
                Err(format!(
                    "pidfd_send_signal: {}",
                    std::io::Error::last_os_error()
                ))
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod os {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// A kqueue with EVFILT_PROC NOTE_EXIT registered on one pid. The registration names the process that has the pid
    /// at that moment; its exit is queued even if the pid is reused later, so no queued exit means the same process.
    pub struct Exit {
        kq: OwnedFd,
        pid: u32,
        kill: bool,
        seen: AtomicBool,
    }

    pub fn open(pid: u32, kill: bool) -> Result<Exit, String> {
        let p = libc::pid_t::try_from(pid)
            .ok()
            .filter(|&p| p > 0)
            .ok_or("not a pid")?;
        // SAFETY: kqueue takes nothing and returns a new fd or -1.
        let kq = unsafe { libc::kqueue() };
        if kq < 0 {
            return Err(format!("kqueue: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: a fresh fd nothing else owns.
        let kq = unsafe { OwnedFd::from_raw_fd(kq) };
        // SAFETY: an all-zero kevent is valid; its fields are set below.
        let mut ev: libc::kevent = unsafe { std::mem::zeroed() };
        ev.ident = p as usize;
        ev.filter = libc::EVFILT_PROC;
        ev.flags = libc::EV_ADD | libc::EV_ENABLE;
        ev.fflags = libc::NOTE_EXIT;
        // SAFETY: one change, no events out.
        let r = unsafe {
            libc::kevent(
                kq.as_raw_fd(),
                &ev,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if r < 0 {
            let e = std::io::Error::last_os_error();
            return Err(if e.raw_os_error() == Some(libc::ESRCH) {
                "it is gone already (ESRCH at registration): not proven".into()
            } else {
                format!("kevent: {e}")
            });
        }
        Ok(Exit {
            kq,
            pid,
            kill,
            seen: AtomicBool::new(false),
        })
    }

    impl super::Watch for Exit {
        fn exited(&self, within: Duration) -> bool {
            if self.seen.load(Ordering::SeqCst) {
                return true;
            }
            let end = Instant::now() + within;
            loop {
                let left = end.saturating_duration_since(Instant::now());
                let ts = libc::timespec {
                    tv_sec: left.as_secs() as libc::time_t,
                    tv_nsec: left.subsec_nanos() as libc::c_long,
                };
                // SAFETY: an all-zero kevent is a valid out value.
                let mut out: libc::kevent = unsafe { std::mem::zeroed() };
                // SAFETY: no changes, one event out, a valid timeout.
                let n = unsafe {
                    libc::kevent(self.kq.as_raw_fd(), std::ptr::null(), 0, &mut out, 1, &ts)
                };
                if n > 0 && out.fflags & libc::NOTE_EXIT != 0 {
                    self.seen.store(true, Ordering::SeqCst);
                    return true;
                }
                if n == 0 || Instant::now() >= end {
                    return false;
                }
                if n < 0
                    && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                {
                    return false;
                }
            }
        }
        /// A zero-timeout read of the queue right before the signal: no exit queued means the registered process
        /// still has the pid.
        fn signal(&self) -> Result<(), String> {
            if !self.kill {
                return Err("its handle was opened without the right to signal".into());
            }
            if self.exited(Duration::ZERO) {
                return Err("its exit was queued before the signal; nothing sent".into());
            }
            // SAFETY: a plain signal to the pid whose exit is registered and not yet queued.
            if unsafe { libc::kill(self.pid as libc::pid_t, libc::SIGKILL) } == 0 {
                Ok(())
            } else {
                Err(format!("kill: {}", std::io::Error::last_os_error()))
            }
        }
    }
}

#[cfg(windows)]
mod os {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };

    pub struct Exit {
        handle: OwnedHandle,
        kill: bool,
    }

    pub fn open(pid: u32, kill: bool) -> Result<Exit, String> {
        let access = PROCESS_SYNCHRONIZE | if kill { PROCESS_TERMINATE } else { 0 };
        // SAFETY: OpenProcess returns a new handle or null.
        let raw = unsafe { OpenProcess(access, 0, pid) };
        if raw.is_null() {
            return Err(format!("OpenProcess: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: a fresh handle nothing else owns.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        Ok(Exit { handle, kill })
    }

    impl super::Watch for Exit {
        fn exited(&self, within: Duration) -> bool {
            let ms = within.as_millis().min(u32::MAX as u128 - 1) as u32;
            // SAFETY: a live process handle with SYNCHRONIZE.
            unsafe { WaitForSingleObject(self.handle.as_raw_handle(), ms) == WAIT_OBJECT_0 }
        }
        fn signal(&self) -> Result<(), String> {
            if !self.kill {
                return Err("its handle was opened without the right to signal".into());
            }
            if self.exited(Duration::ZERO) {
                return Err("its exit was seen before the signal; nothing sent".into());
            }
            // SAFETY: a live process handle with PROCESS_TERMINATE.
            if unsafe { TerminateProcess(self.handle.as_raw_handle(), 1) } != 0 {
                Ok(())
            } else {
                Err(format!(
                    "TerminateProcess: {}",
                    std::io::Error::last_os_error()
                ))
            }
        }
    }
}
