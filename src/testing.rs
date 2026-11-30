//! Recording fakes for the `Ctx` seams; clones share one log, so a test keeps a handle after boxing them.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use crate::ctx::{Clock, Ctx, Env};
use crate::error::Res;
use crate::mux::{Kind, Mux, Output};
use crate::parse::Client;
use crate::proc::{Boot, Opened, Os, Row, Signals, Token};

// Answers a matching call from its argv: stateful fakes (a pane table, a queue of probe answers, a failure).
type Script = Rc<dyn Fn(&[String]) -> Res<Output>>;

#[derive(Clone)]
enum Answer {
    Fixed(Output),
    Script(Script),
}

struct Rule {
    contains: String,
    answer: Answer,
}

// Sees each lock event (`+key` or `-key`) and answers text to record with it.
type Probe = Rc<dyn Fn(&str) -> String>;

// Runs after each sleep with how many there have been.
type Wake = Rc<dyn Fn(usize)>;
type Read = Rc<dyn Fn(u64)>;
type HcProbe = Rc<dyn Fn(&[String])>;

struct HcAnswer {
    argv: Option<Vec<String>>,
    result: Res<crate::spawn::Out>,
}

#[derive(Default)]
struct Log {
    rows: Vec<Row>,
    // `table()` fails as an unreadable process table would.
    table_fails: bool,
    os_calls: Vec<String>,
    // OS and multiplexer calls in one order: OS calls as recorded, multiplexer calls as `mux <argv>`.
    events: Vec<String>,
    rules: Vec<Rule>,
    mux_calls: Vec<Vec<String>>,
    hc_bins: HashMap<String, PathBuf>,
    hc_calls: Vec<(PathBuf, Vec<String>, Duration)>,
    hc_answers: VecDeque<HcAnswer>,
    hc_probe: Option<HcProbe>,
    hc_faults: Vec<String>,
    // Every raw request `Hc::raw` was given, in order.
    raw_requests: Vec<serde_json::Value>,
    slept: Vec<u64>,
    // What sandbox() answers; none is an unsandboxed macOS.
    signals: Option<Signals>,
    // Milliseconds since the epoch; sleeping advances it.
    now_ms: u64,
    clients: HashMap<u32, Client>,
    shells: Vec<u32>,
    // o3 call 34 N2: pids whose client identity `client_known` answers as unknown.
    unknown: Vec<u32>,
    // Pids whose process `ended` shows has exited (a zombie not reaped yet).
    ended: Vec<u32>,
    cwds: HashMap<u32, String>,
    // Starts `open` answers in turn (none: unreadable) before it falls back to the row's own.
    opens: HashMap<u32, VecDeque<Option<i64>>>,
    // `+key` on taking a lock and `-key` on releasing it, each followed by the probe's answer when one is set.
    locks: Vec<String>,
    held: Vec<String>,
    probe: Option<Probe>,
    wake: Option<Wake>,
    read: Option<Read>,
    // Lock keys starting with one of these time out, as a lock held elsewhere for 15 s would.
    timeouts: Vec<String>,
    // What `Mux::kind` answers; none is tmux.
    kind: Option<Kind>,
    // Shared with another thread's fakes by `share_locks`: a held key blocks there, as the real lock does.
    gate: Option<std::sync::Arc<Gate>>,
    // Set by `real_locks`: `locked` takes the real per-user lock under this root, with the real clock.
    real_locks: Option<PathBuf>,
    // `deny`: OpenProcess refused; `row` and `open` answer None, `table` lists the pid with no start.
    denied: Vec<u32>,
    // `unlist`: gone from `table`, while `row` and `open` still answer.
    unlisted: Vec<u32>,
    // What `boot` answers; none is Absolute (macOS, Windows).
    boot: Option<Boot>,
    // What `proc_mounts` answers: none is no seam (not Linux); `Some(None)` mountinfo that cannot be read.
    mountinfo: Option<Option<String>>,
}

/// Locks two fakes on two threads contend for, as two processes contend for the real lock: a key held by one blocks
/// the other until it is given back. Counts each wait, so a test can show the contention happened.
#[derive(Default)]
pub struct Gate {
    state: std::sync::Mutex<GateState>,
    freed: std::sync::Condvar,
}

#[derive(Default)]
struct GateState {
    held: Vec<String>,
    waiting: HashMap<String, usize>,
    waited: HashMap<String, usize>,
}

impl Gate {
    /// Takes `key`, waiting (up to 10 s, then panics) while another thread holds it.
    fn take(&self, key: &str) {
        let mut state = self.state.lock().unwrap();
        if state.held.iter().any(|k| k == key) {
            *state.waiting.entry(key.into()).or_default() += 1;
            *state.waited.entry(key.into()).or_default() += 1;
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while state.held.iter().any(|k| k == key) {
                let left = deadline
                    .checked_duration_since(std::time::Instant::now())
                    .unwrap_or_else(|| panic!("lock {key} held for over 10 s"));
                state = self.freed.wait_timeout(state, left).unwrap().0;
            }
            *state.waiting.entry(key.into()).or_default() -= 1;
        }
        state.held.push(key.into());
    }

    /// Takes `key` when no thread holds it, never waiting; false when it is held.
    fn try_take(&self, key: &str) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.held.iter().any(|k| k == key) {
            return false;
        }
        state.held.push(key.into());
        true
    }

    fn give(&self, key: &str) {
        self.state.lock().unwrap().held.retain(|k| k != key);
        self.freed.notify_all();
    }

    /// Whether `key` is held now.
    pub fn held(&self, key: &str) -> bool {
        self.state.lock().unwrap().held.iter().any(|k| k == key)
    }

    /// How many threads wait for `key` now.
    pub fn waiting(&self, key: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .waiting
            .get(key)
            .copied()
            .unwrap_or(0)
    }

    /// How many times a thread had to wait for `key`.
    pub fn waited(&self, key: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .waited
            .get(key)
            .copied()
            .unwrap_or(0)
    }
}

thread_local! {
    // The fakes whose ctx was made last on this thread; `locked` records into them.
    static CURRENT: RefCell<Option<Fakes>> = const { RefCell::new(None) };
}

/// Stands in for `state::lock::with_lock` in tests: records the hold in the current fakes and runs `f`. A
/// second hold of a held key panics, as the real lock would time out on it; a key set by `lock_timeout` refuses
/// 2 `lock` as the real lock does after its wait. With a shared `Gate`, a key another thread holds is waited for.
pub fn locked<T>(key: &str, f: impl FnOnce() -> Res<T>) -> Res<T> {
    let fakes = CURRENT
        .with(|current| current.borrow().clone())
        .expect("a lock taken before Fakes::ctx on this thread");
    let timed_out = fakes.0.borrow().timeouts.iter().any(|t| key.starts_with(t));
    if timed_out {
        fakes.0.borrow_mut().locks.push(format!("!{key}"));
        return crate::error::refuse(2, "lock", "timed out waiting for the agent lock");
    }
    let real = fakes.0.borrow().real_locks.clone();
    if let Some(root) = real {
        let mut ctx = fakes.ctx();
        ctx.clock = Box::new(crate::ctx::SystemClock);
        return crate::state::lock::with_lock_at(&ctx, &root, key, || {
            fakes.lock_event('+', key);
            let out = f();
            fakes.lock_event('-', key);
            out
        });
    }
    let gate = fakes.0.borrow().gate.clone();
    if let Some(gate) = &gate {
        gate.take(key);
    }
    fakes.lock_event('+', key);
    let out = f();
    fakes.lock_event('-', key);
    if let Some(gate) = &gate {
        gate.give(key);
    }
    out
}

/// Stands in for `state::lock::try_with_lock`: one attempt, never waiting. A key set by `lock_timeout`, or held by
/// another thread through a shared `Gate`, is busy (recorded as `?key`) and answers `None` without running `f`.
pub fn try_locked<T>(key: &str, f: impl FnOnce() -> Res<T>) -> Res<Option<T>> {
    let fakes = CURRENT
        .with(|current| current.borrow().clone())
        .expect("a lock taken before Fakes::ctx on this thread");
    let busy_here = fakes.0.borrow().timeouts.iter().any(|t| key.starts_with(t));
    if busy_here {
        fakes.0.borrow_mut().locks.push(format!("?{key}"));
        return Ok(None);
    }
    // adopt-3e call 15: with `real_locks`, the real one zero wait under that root (as `locked`'s real branch).
    let real = fakes.0.borrow().real_locks.clone();
    if let Some(root) = real {
        let mut ctx = fakes.ctx();
        ctx.clock = Box::new(crate::ctx::SystemClock);
        let got = crate::state::lock::try_with_lock_at(&ctx, &root, key, || {
            fakes.lock_event('+', key);
            let out = f();
            fakes.lock_event('-', key);
            out
        })?;
        if got.is_none() {
            fakes.0.borrow_mut().locks.push(format!("?{key}"));
        }
        return Ok(got);
    }
    let gate = fakes.0.borrow().gate.clone();
    if gate.as_ref().is_some_and(|gate| !gate.try_take(key)) {
        fakes.0.borrow_mut().locks.push(format!("?{key}"));
        return Ok(None);
    }
    fakes.lock_event('+', key);
    let out = f();
    fakes.lock_event('-', key);
    if let Some(gate) = &gate {
        gate.give(key);
    }
    out.map(Some)
}

#[derive(Clone, Default)]
pub struct Fakes(Rc<RefCell<Log>>);

impl Fakes {
    /// A process the fake table lists, opens and answers `row` for.
    pub fn process(&self, row: Row) {
        self.0.borrow_mut().rows.push(row);
    }

    /// Later `table()` reads fail, as an unreadable process table does.
    pub fn table_fails(&self) {
        self.0.borrow_mut().table_fails = true;
    }

    /// The process `pid` is gone: no row, no open.
    pub fn forget(&self, pid: u32) {
        self.0.borrow_mut().rows.retain(|r| r.pid != pid);
    }

    /// Windows' `OpenProcess` refused (PM call 10): `row` and `open` answer None for `pid`, and `table` lists it, as
    /// Toolhelp does, with its pid and ppid and no start.
    pub fn deny(&self, pid: u32) {
        self.0.borrow_mut().denied.push(pid);
    }

    /// The /proc seam present (as on Linux): `Some(text)` is mountinfo, `None` mountinfo that cannot be read.
    pub fn mountinfo(&self, text: Option<&str>) {
        self.0.borrow_mut().mountinfo = Some(text.map(String::from));
    }

    /// What `Os::boot` answers from now on (r2b call 27).
    pub fn set_boot(&self, boot: Boot) {
        self.0.borrow_mut().boot = Some(boot);
    }

    /// The process table no longer lists `pid`, while `row` and `open` still answer for it: a just-exited Windows
    /// process whose handle still opens (PM call 17).
    pub fn unlist(&self, pid: u32) {
        self.0.borrow_mut().unlisted.push(pid);
    }

    /// The first rule whose text appears in the space-joined argv answers; anything else exits 0 with no output.
    pub fn mux_rule(&self, contains: &str, code: i32, stdout: &str, stderr: &str) {
        let output = Output {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        };
        self.0.borrow_mut().rules.push(Rule {
            contains: contains.into(),
            answer: Answer::Fixed(output),
        });
    }

    /// A rule checked before every other, answered by `script` from the call's argv.
    pub fn mux_script(&self, contains: &str, script: impl Fn(&[String]) -> Res<Output> + 'static) {
        self.0.borrow_mut().rules.insert(
            0,
            Rule {
                contains: contains.into(),
                answer: Answer::Script(Rc::new(script)),
            },
        );
    }

    /// The multiplexer `Mux::kind` names.
    pub fn mux_kind(&self, kind: Kind) {
        self.0.borrow_mut().kind = Some(kind);
    }

    /// A rule checked before every earlier one, so a test can change an answer mid-way.
    pub fn mux_first(&self, contains: &str, code: i32, stdout: &str, stderr: &str) {
        self.mux_rule(contains, code, stdout, stderr);
        let mut log = self.0.borrow_mut();
        let rule = log.rules.pop().expect("pushed above");
        log.rules.insert(0, rule);
    }

    /// The client `client_of` names for this pid.
    pub fn client(&self, pid: u32, client: Client) {
        self.0.borrow_mut().clients.insert(pid, client);
    }

    /// o3 call 34 N2: `client_known` answers unknown for `pid` (its client identity cannot be resolved).
    pub fn client_unknown(&self, pid: u32) {
        self.0.borrow_mut().unknown.push(pid);
    }

    /// `ended` answers true for `pid`: its process exited and is not reaped yet, so the table still lists it.
    pub fn ended(&self, pid: u32) {
        self.0.borrow_mut().ended.push(pid);
    }

    /// A pid `is_shell` answers true for.
    pub fn shell(&self, pid: u32) {
        self.0.borrow_mut().shells.push(pid);
    }

    /// The kernel cwd `Os::cwd` answers for this pid.
    pub fn kernel_cwd(&self, pid: u32, cwd: &str) {
        self.0.borrow_mut().cwds.insert(pid, cwd.into());
    }

    /// The starts the next `open` calls of this pid answer, in order; none is an unreadable start.
    pub fn opens(&self, pid: u32, starts: &[Option<i64>]) {
        self.0
            .borrow_mut()
            .opens
            .entry(pid)
            .or_default()
            .extend(starts.iter().copied());
    }

    /// Moves the last listed row to the front, so `row` answers it for its pid.
    pub fn prefer_last(&self) {
        let mut log = self.0.borrow_mut();
        let last = log.rows.pop().expect("a listed row");
        log.rows.insert(0, last);
    }

    /// What the fake OS says about a sandbox.
    pub fn signals(&self, signals: Signals) {
        self.0.borrow_mut().signals = Some(signals);
    }

    /// OS and multiplexer calls in the order they were made.
    pub fn events(&self) -> Vec<String> {
        self.0.borrow().events.clone()
    }

    pub fn os_calls(&self) -> Vec<String> {
        self.0.borrow().os_calls.clone()
    }

    pub fn mux_calls(&self) -> Vec<Vec<String>> {
        self.0.borrow().mux_calls.clone()
    }

    pub fn hc_install(&self, name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        self.0
            .borrow_mut()
            .hc_bins
            .insert(name.into(), path.clone());
        path
    }

    pub fn hc_answer(&self, answer: Res<crate::spawn::Out>) {
        self.0.borrow_mut().hc_answers.push_back(HcAnswer {
            argv: None,
            result: answer,
        });
    }

    pub fn hc_expect(&self, argv: &[&str], result: Res<crate::spawn::Out>) {
        self.0.borrow_mut().hc_answers.push_back(HcAnswer {
            argv: Some(argv.iter().map(|s| s.to_string()).collect()),
            result,
        });
    }

    pub fn hc_done(&self) -> Res<()> {
        let log = self.0.borrow();
        if log.hc_faults.is_empty() && log.hc_answers.is_empty() {
            Ok(())
        } else {
            Err(crate::error::Refusal::internal(
                "hc fixture was not fully satisfied",
            ))
        }
    }

    pub fn hc_probe(&self, probe: impl Fn(&[String]) + 'static) {
        self.0.borrow_mut().hc_probe = Some(Rc::new(probe));
    }

    pub fn hc_calls(&self) -> Vec<(PathBuf, Vec<String>, Duration)> {
        self.0.borrow().hc_calls.clone()
    }

    /// Every raw request `Hc::raw` was given, in order.
    pub fn raw_requests(&self) -> Vec<serde_json::Value> {
        self.0.borrow().raw_requests.clone()
    }

    pub fn slept(&self) -> Vec<u64> {
        self.0.borrow().slept.clone()
    }

    /// The lock events `locked` recorded, in order.
    pub fn locks(&self) -> Vec<String> {
        self.0.borrow().locks.clone()
    }

    /// Runs at every lock event with the event (`+key` or `-key`); a non-empty answer is added to the event, so a
    /// test sees, or changes, state while a lock is held.
    pub fn lock_probe(&self, probe: impl Fn(&str) -> String + 'static) {
        self.0.borrow_mut().probe = Some(Rc::new(probe));
    }

    /// Runs after every sleep with the count of sleeps so far, so a test changes what the next read sees.
    pub fn sleep_probe(&self, probe: impl Fn(usize) + 'static) {
        self.0.borrow_mut().wake = Some(Rc::new(probe));
    }

    /// Runs at every read of the clock with the time read (ms), so a test acts between a check and what follows it.
    pub fn clock_probe(&self, probe: impl Fn(u64) + 'static) {
        self.0.borrow_mut().read = Some(Rc::new(probe));
    }

    /// Every later lock whose key starts with `prefix` times out (recorded as `!key`) without running its body.
    pub fn lock_timeout(&self, prefix: &str) {
        self.0.borrow_mut().timeouts.push(prefix.into());
    }

    /// Later locks go through `gate`, which another thread's fakes share: a key one holds blocks the other.
    pub fn share_locks(&self, gate: std::sync::Arc<Gate>) {
        self.0.borrow_mut().gate = Some(gate);
    }

    /// Later locks are the real per-user locks (`state::lock`) under `root`, waited for on the real clock, so two
    /// threads whose fakes name one root contend as two processes do. Lock events are still recorded and probed.
    pub fn real_locks(&self, root: &Path) {
        self.0.borrow_mut().real_locks = Some(root.to_path_buf());
    }

    /// Forgets the recorded OS, multiplexer, hc, sleep and lock calls.
    pub fn clear_log(&self) {
        let mut log = self.0.borrow_mut();
        log.os_calls.clear();
        log.mux_calls.clear();
        log.hc_calls.clear();
        log.events.clear();
        log.slept.clear();
        log.locks.clear();
    }

    /// Moves the clock on without a sleep.
    pub fn advance(&self, by: Duration) {
        self.0.borrow_mut().now_ms += by.as_millis() as u64;
    }

    pub fn ctx(&self) -> Ctx {
        CURRENT.with(|current| *current.borrow_mut() = Some(self.clone()));
        Ctx {
            env: Env::default(),
            pid: 4242,
            cwd: PathBuf::from("/work"),
            home: PathBuf::from("/home/user"),
            state_root: PathBuf::from("/state"),
            exe: PathBuf::from("/bin/mux-agent"),
            os: Box::new(self.clone()),
            mux: RefCell::new(Some(Box::new(self.clone()))),
            member_mux: RefCell::new(crate::mux::MemberMux::Caller),
            hc: Box::new(self.clone()),
            clock: Box::new(self.clone()),
            admitted: false,
            tty: false,
        }
    }
}

impl Fakes {
    fn os_call(&self, call: String) {
        let mut log = self.0.borrow_mut();
        log.events.push(call.clone());
        log.os_calls.push(call);
    }

    fn lock_event(&self, sign: char, key: &str) {
        if sign == '+' {
            assert!(
                !self.0.borrow().held.iter().any(|k| k == key),
                "lock {key} taken while held"
            );
        }
        let probe = self.0.borrow().probe.clone();
        let event = format!("{sign}{key}");
        let seen = probe
            .map(|probe| probe(&event))
            .filter(|seen| !seen.is_empty());
        let mut log = self.0.borrow_mut();
        if sign == '+' {
            log.held.push(key.into());
        } else {
            log.held.retain(|k| k != key);
        }
        log.locks.push(match seen {
            Some(seen) => format!("{event} {seen}"),
            None => event,
        });
    }

    fn listed(&self, pid: u32) -> Option<Row> {
        self.0.borrow().rows.iter().find(|r| r.pid == pid).cloned()
    }
}

// Every answer comes from the registered rows and per-pid answers; nothing is ever killed.
impl Os for Fakes {
    fn row(&self, pid: u32) -> Option<Row> {
        self.os_call(format!("row {pid}"));
        if self.0.borrow().denied.contains(&pid) {
            return None;
        }
        self.listed(pid)
    }

    fn table(&self) -> std::io::Result<Vec<Row>> {
        self.os_call("table".into());
        if self.0.borrow().table_fails {
            return Err(std::io::Error::other("unreadable process table"));
        }
        let log = self.0.borrow();
        Ok(log
            .rows
            .iter()
            .filter(|r| !log.unlisted.contains(&r.pid))
            .map(|r| match log.denied.contains(&r.pid) {
                true => Row {
                    start: None,
                    path: None,
                    argv: None,
                    ..r.clone()
                },
                false => r.clone(),
            })
            .collect())
    }

    fn open(&self, pid: u32) -> Option<Opened> {
        self.os_call(format!("open {pid}"));
        if self.0.borrow().denied.contains(&pid) {
            return None;
        }
        let queued = self
            .0
            .borrow_mut()
            .opens
            .get_mut(&pid)
            .and_then(VecDeque::pop_front);
        match queued {
            Some(start) => start.map(|start| Opened::new(pid, start, None)),
            None => self
                .listed(pid)
                .and_then(|r| r.start.map(|start| Opened::new(r.pid, start, None))),
        }
    }

    fn kill(&self, opened: Opened) -> bool {
        self.os_call(format!("kill {}", opened.pid));
        false
    }

    fn cwd(&self, pid: u32) -> Option<String> {
        self.os_call(format!("cwd {pid}"));
        self.0.borrow().cwds.get(&pid).cloned()
    }

    fn client_of(&self, row: &Row) -> Option<Client> {
        self.os_call(format!("client_of {}", row.pid));
        self.0.borrow().clients.get(&row.pid).copied()
    }

    fn client_known(&self, row: &Row) -> Option<Option<Client>> {
        let unknown = self.0.borrow().unknown.contains(&row.pid);
        (!unknown).then(|| self.client_of(row))
    }

    fn is_shell(&self, row: &Row) -> bool {
        self.os_call(format!("is_shell {}", row.pid));
        self.0.borrow().shells.contains(&row.pid)
    }

    fn same_start(&self, opened: i64, listed: i64) -> bool {
        opened == listed
    }

    fn token(&self) -> Option<Token> {
        None
    }

    fn sandbox(&self) -> Signals {
        self.os_call("sandbox".into());
        let signals = self.0.borrow().signals.clone();
        signals.unwrap_or(Signals::SandboxCheck(0))
    }

    fn boot(&self) -> Boot {
        self.0.borrow().boot.clone().unwrap_or(Boot::Absolute)
    }

    fn proc_mounts(&self) -> Option<std::io::Result<String>> {
        let mountinfo = self.0.borrow().mountinfo.clone();
        mountinfo.map(|t| t.ok_or_else(|| std::io::Error::other("unreadable mountinfo")))
    }

    fn ended(&self, row: &Row) -> bool {
        self.os_call(format!("ended {}", row.pid));
        self.0.borrow().ended.contains(&row.pid)
    }
}

/// A row whose command line cannot be read.
pub fn unknown_argv(pid: u32, ppid: u32, start: i64) -> Row {
    Row {
        argv: None,
        ..row(pid, ppid, start)
    }
}

/// A row whose start is unknown (Windows: listed by Toolhelp but not openable).
pub fn unknown_start(pid: u32, ppid: u32) -> Row {
    Row {
        start: None,
        ..row(pid, ppid, 0)
    }
}

/// occupy-3 H6: the client 150 (start 1500) registry entry for case `none`, `other` (names another conversation) or
/// `torn`.
pub fn seed_entry(ctx: &Ctx, case: &str) {
    let entry = crate::state::live::path(ctx, Client::Claude, 150, 1500);
    match case {
        "other" => {
            let other = "33333333-3333-4333-8333-333333333333";
            crate::state::live::report(ctx, Client::Claude, 150, 1500, other, "resume").unwrap();
        }
        "torn" => {
            std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
            std::fs::write(&entry, b"{\"se").unwrap();
        }
        _ => {}
    }
}

/// A row with no path, and a command line that is its image alone, as a readable process has.
pub fn row(pid: u32, ppid: u32, start: i64) -> Row {
    Row {
        pid,
        ppid,
        start: Some(start),
        path: None,
        argv: Some(vec!["fixture".into()]),
        image: Some("fixture".into()),
    }
}

impl Mux for Fakes {
    fn run(&self, args: &[&str]) -> Res<Output> {
        let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let line = args.join(" ");
        let answer = {
            let mut log = self.0.borrow_mut();
            log.mux_calls.push(argv.clone());
            log.events.push(format!("mux {line}"));
            log.rules
                .iter()
                .find(|r| line.contains(&r.contains))
                .map(|r| r.answer.clone())
        };
        // The log is released first, so a script may read the fakes.
        match answer {
            None => Ok(Output::default()),
            Some(Answer::Fixed(output)) => Ok(output),
            Some(Answer::Script(script)) => script(&argv),
        }
    }

    fn kind(&self) -> Kind {
        self.0.borrow().kind.unwrap_or(Kind::Tmux)
    }
}

impl crate::hc::Hc for Fakes {
    fn find(&self, name: &str, _path: &str) -> Option<PathBuf> {
        self.0.borrow().hc_bins.get(name).cloned()
    }

    fn captured(&self, path: &Path, args: &[&str], timeout: Duration) -> Res<crate::spawn::Out> {
        let mut log = self.0.borrow_mut();
        log.hc_calls.push((
            path.into(),
            args.iter().map(|s| s.to_string()).collect(),
            timeout,
        ));
        let actual: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let answer = match log.hc_answers.pop_front() {
            Some(answer)
                if answer
                    .argv
                    .as_ref()
                    .is_none_or(|expected| *expected == actual) =>
            {
                answer.result
            }
            Some(_) => {
                log.hc_faults
                    .push(format!("unexpected hc argv: {actual:?}"));
                Err(crate::error::Refusal::internal("unexpected hc argv"))
            }
            None => {
                log.hc_faults
                    .push(format!("unconfigured hc call: {actual:?}"));
                Err(crate::error::Refusal::internal("unconfigured hc fake"))
            }
        };
        let probe = log.hc_probe.clone();
        drop(log);
        if let Some(probe) = probe {
            probe(&actual);
        }
        answer
    }

    /// A raw request is an hc call `["@raw", <method>]` at the endpoint, answered from the same queue (`hc_expect`):
    /// stdout is the result, or `{"error": …}` for an error response; a nonzero code is no answer.
    fn raw(
        &self,
        endpoint: &Path,
        request: &serde_json::Value,
        within: Duration,
    ) -> Option<serde_json::Value> {
        self.0.borrow_mut().raw_requests.push(request.clone());
        let method = request["method"].as_str().unwrap_or_default();
        let out = self.captured(endpoint, &["@raw", method], within).ok()?;
        if out.code != 0 {
            return None;
        }
        let answer: serde_json::Value = serde_json::from_str(out.stdout.trim()).ok()?;
        let id = request["id"].clone();
        Some(match answer.get("error") {
            Some(e) => serde_json::json!({"jsonrpc": "2.0", "id": id, "error": e}),
            None => serde_json::json!({"jsonrpc": "2.0", "id": id, "result": answer}),
        })
    }
}

impl Clock for Fakes {
    fn now(&self) -> SystemTime {
        let (ms, read) = {
            let log = self.0.borrow();
            (log.now_ms, log.read.clone())
        };
        if let Some(read) = read {
            read(ms);
        }
        SystemTime::UNIX_EPOCH + Duration::from_millis(ms)
    }

    fn sleep(&self, duration: Duration) {
        let wake = {
            let mut log = self.0.borrow_mut();
            let ms = duration.as_millis() as u64;
            log.slept.push(ms);
            log.now_ms += ms;
            log.wake.clone().map(|wake| (wake, log.slept.len()))
        };
        // The log is released first, so the probe may read the fakes.
        if let Some((wake, count)) = wake {
            wake(count);
        }
    }
}

/// A fresh folder under the canonical temp dir (macOS /var is a link to /private/var), removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> TempDir {
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let path = base.join(format!("mux-agent-test-{}", crate::util::hex_id().unwrap()));
        std::fs::create_dir(&path).unwrap();
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Call 20: a directory link at `link` naming `target` (which need not exist). A symlink on Unix; on Windows a
/// directory symlink, else (no symlink privilege) a junction (`mklink /J`). Panics with the path when neither can be
/// made or the result is not a link: a link case never skips.
pub fn link_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, link).map_err(|e| e.to_string());
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_dir(target, link)
        .or_else(|e| mklink_junction(target, link).map_err(|j| format!("{e}; mklink /J: {j}")));
    if let Err(e) = made {
        panic!(
            "cannot link {} to {}: {e}",
            link.display(),
            target.display()
        );
    }
    assert!(
        std::fs::symlink_metadata(link).is_ok_and(|m| m.file_type().is_symlink()),
        "not a link: {}",
        link.display()
    );
}

/// A file link at `link` naming `target`: a symlink on Unix, a file symlink on Windows. Windows has no junction for
/// a file, so a host without symlink rights returns the error and the caller skips that case with a message.
pub fn link_file(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    return std::os::windows::fs::symlink_file(target, link);
}

/// A FIFO at `at` (Unix): opening it to read blocks until a writer comes.
#[cfg(unix)]
pub fn fifo(at: &Path) {
    let c = std::ffi::CString::new(at.to_str().unwrap()).unwrap();
    // SAFETY: a valid C path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0, "mkfifo");
}

/// `mklink /J link target`, through spawn.rs, the one place a child process starts (tests/repo.rs).
#[cfg(windows)]
fn mklink_junction(target: &Path, link: &Path) -> Result<(), String> {
    let shell = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd".into());
    let (l, t) = (link.to_str().unwrap(), target.to_str().unwrap());
    match crate::spawn::captured(
        Path::new(&shell),
        &["/C", "mklink", "/J", l, t],
        Duration::from_secs(10),
    ) {
        Ok(o) if o.code == 0 => Ok(()),
        Ok(o) => Err(format!("{}{}", o.stdout, o.stderr)),
        Err(j) => Err(j.to_string()),
    }
}

/// A directory junction at `link` (Windows), the link a user without symlink rights makes.
#[cfg(windows)]
pub fn junction(target: &Path, link: &Path) {
    if let Err(e) = mklink_junction(target, link) {
        panic!("cannot make the junction {}: {e}", link.display());
    }
}

/// A wrong file type planted where a reader or writer expects a regular file or a real folder (PM call 13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrong {
    Folder,
    /// A directory link (`link_dir`) to a folder beside it, `<name>.target`.
    Link,
    /// The same with its target removed.
    Dangling,
    #[cfg(windows)]
    Junction,
    #[cfg(unix)]
    Fifo,
}

impl Wrong {
    pub fn all() -> Vec<Wrong> {
        let mut all = vec![Wrong::Folder, Wrong::Link, Wrong::Dangling];
        #[cfg(windows)]
        all.push(Wrong::Junction);
        #[cfg(unix)]
        all.push(Wrong::Fifo);
        all
    }
}

/// `kind` at `at` (its parent exists). A link's target is `at.with_extension("target")`, left empty.
pub fn plant(kind: Wrong, at: &Path) {
    let aside = at.with_extension("target");
    match kind {
        Wrong::Folder => std::fs::create_dir(at).unwrap(),
        Wrong::Link | Wrong::Dangling => {
            std::fs::create_dir(&aside).unwrap();
            link_dir(&aside, at);
            if kind == Wrong::Dangling {
                std::fs::remove_dir(&aside).unwrap();
            }
        }
        #[cfg(windows)]
        Wrong::Junction => {
            std::fs::create_dir(&aside).unwrap();
            junction(&aside, at);
        }
        #[cfg(unix)]
        Wrong::Fifo => {
            let c = std::ffi::CString::new(at.to_str().unwrap()).unwrap();
            // SAFETY: a valid C path.
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        }
    }
}

/// Whether nothing was written through a planted link: its target is missing or empty.
pub fn untouched(at: &Path) -> bool {
    std::fs::read_dir(at.with_extension("target")).map_or(true, |mut d| d.next().is_none())
}

/// PM call 16: every folder from `root` down to `dir`, made one at a time, mode 0700 on Unix, as
/// `private_unix::private_dirs` requires of an existing state root. Fixtures make state roots only through this.
pub fn private_tree(root: &Path, dir: &Path) {
    let rest = dir.strip_prefix(root).expect("dir is under root");
    let make = |p: &Path| {
        if !p.exists() {
            std::fs::create_dir(p).unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0o700))
                .unwrap();
        }
    };
    let mut at = root.to_path_buf();
    make(&at);
    for part in rest.components() {
        at.push(part);
        make(&at);
    }
}

/// Runs `spawn` until it is not refused with "text file busy" (ETXTBSY), at most `tries` times, 20 ms apart. A
/// program a test has just copied can be refused on Linux: a child another test forks while the copy is open for
/// writing holds that open until it runs its own program. Once it has run, no write is open anywhere, so later
/// runs of it never meet ETXTBSY.
pub fn wait_runnable<T>(
    tries: u32,
    mut spawn: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    const ETXTBSY: i32 = 26;
    let mut left = tries.max(1);
    loop {
        match spawn() {
            Err(e) if e.raw_os_error() == Some(ETXTBSY) && left > 1 => {
                left -= 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            done => return done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn hc_probe_runs_after_logging_without_borrowing_log() {
        let f = Fakes::default();
        let seen = f.clone();
        let bin = f.hc_install("hc");
        f.hc_probe(move |args| {
            assert_eq!(seen.hc_calls().last().unwrap().1, args);
            if args == ["run"] {
                seen.hc_expect(
                    &["get"],
                    Ok(crate::spawn::Out {
                        stdout: "next".into(),
                        ..Default::default()
                    }),
                );
            }
        });
        f.hc_expect(
            &["run"],
            Ok(crate::spawn::Out {
                stdout: "first".into(),
                ..Default::default()
            }),
        );
        assert_eq!(
            crate::hc::Hc::captured(&f, &bin, &["run"], Duration::ZERO)
                .unwrap()
                .stdout,
            "first"
        );
        assert_eq!(
            crate::hc::Hc::captured(&f, &bin, &["get"], Duration::ZERO)
                .unwrap()
                .stdout,
            "next"
        );
        f.hc_done().unwrap();
        f.hc_expect(&["get"], Ok(crate::spawn::Out::default()));
        assert!(crate::hc::Hc::captured(&f, &bin, &["wrong"], Duration::ZERO).is_err());
        f.clear_log();
        assert!(f.hc_done().is_err());
    }

    #[test]
    fn hc_strict_fixture_detects_swallowed_errors() {
        let f = Fakes::default();
        let bin = f.hc_install("hc");
        let _ =
            crate::hc::Hc::captured(&f, &bin, &["get", "t1", "--json"], Duration::from_secs(15));
        f.clear_log();
        assert_eq!(
            f.hc_done().unwrap_err().message,
            "unexpected error (hc fixture was not fully satisfied)"
        );
        let f = Fakes::default();
        f.hc_expect(&["--version"], Ok(crate::spawn::Out::default()));
        assert!(f.hc_done().is_err());
        let _ = crate::hc::Hc::captured(
            &f,
            &bin,
            &["ls", "--all", "--json"],
            Duration::from_secs(15),
        );
        assert!(f.hc_done().is_err());
        let f = Fakes::default();
        f.hc_expect(
            &["get", "t1", "--json"],
            Err(crate::error::Refusal::internal("timeout")),
        );
        assert!(
            crate::hc::Hc::captured(&f, &bin, &["get", "t1", "--json"], Duration::from_secs(15))
                .is_err()
        );
        f.hc_done().unwrap();
    }

    // ETXTBSY: Linux refuses to run a file another process still holds open for writing.
    const BUSY: i32 = 26;

    #[test]
    fn wait_runnable_retries_only_a_busy_file() {
        let mut calls = 0;
        let ran = wait_runnable(5, || {
            calls += 1;
            if calls < 3 {
                Err(io::Error::from_raw_os_error(BUSY))
            } else {
                Ok(calls)
            }
        });
        assert_eq!((ran.unwrap(), calls), (3, 3));

        // Busy every time: gives up after `tries`, with that error.
        let mut calls = 0;
        let ran: io::Result<()> = wait_runnable(4, || {
            calls += 1;
            Err(io::Error::from_raw_os_error(BUSY))
        });
        assert_eq!((ran.unwrap_err().raw_os_error(), calls), (Some(BUSY), 4));

        // Any other error is not retried.
        let mut calls = 0;
        let ran: io::Result<()> = wait_runnable(4, || {
            calls += 1;
            Err(io::Error::from_raw_os_error(2))
        });
        assert_eq!((ran.unwrap_err().raw_os_error(), calls), (Some(2), 1));
    }
}

/// `root` itself and everything under it: a folder `None`, a file its bytes. Only a missing `root` maps to nothing,
/// so making the root (even empty) is seen. A refusal test compares it before and after: nothing made.
pub type Tree = std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>>;

pub fn tree(root: &std::path::Path) -> Tree {
    let mut all = Tree::new();
    match std::fs::symlink_metadata(root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Ok(m) if m.is_dir() => {
            all.insert(root.to_path_buf(), None);
            for entry in std::fs::read_dir(root).unwrap() {
                all.extend(tree(&entry.unwrap().path()));
            }
        }
        _ => {
            all.insert(root.to_path_buf(), Some(std::fs::read(root).unwrap()));
        }
    }
    all
}

#[test]
fn tree_sees_an_empty_folder_and_every_byte() {
    let d = TempDir::new();
    let root = d.path().join("root");
    assert_eq!(tree(&root), Tree::new(), "a missing root is empty");
    std::fs::create_dir(&root).unwrap();
    let empty = tree(&root);
    assert_ne!(empty, Tree::new(), "an existing empty root is seen");
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    assert_ne!(tree(&root), empty, "an empty folder is seen");
    std::fs::write(root.join("a/f"), b"1").unwrap();
    let one = tree(&root);
    std::fs::write(root.join("a/f"), b"2").unwrap();
    assert_ne!(tree(&root), one, "a changed byte is seen");
    std::fs::write(d.path().join("file"), b"1").unwrap();
    assert_eq!(
        tree(&d.path().join("file"))
            .into_values()
            .collect::<Vec<_>>(),
        [Some(b"1".to_vec())],
        "a file root"
    );
}
