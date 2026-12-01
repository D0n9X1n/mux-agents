//! The teardown authority's own tests: its maker, `Spawned`, and every rule of a release, with fakes.
#[path = "support/bounded.rs"]
mod bounded;
#[path = "support/teardown.rs"]
mod teardown;

use std::path::{Path, PathBuf};
use teardown::{Root, root_name};

fn fake_root(hex: impl FnOnce() -> String) -> std::io::Result<Root> {
    Root::make_in(&base(), "mxt-", hex, World::new().parts())
}

fn base() -> PathBuf {
    teardown::temp_base()
}

#[test]
fn a_root_name_carries_the_gate_id() {
    assert_eq!(root_name("mxt-", None, "0a1b"), "mxt-0a1b");
    assert_eq!(root_name("mxt-", Some("4242"), "0a1b"), "mxt-g4242-0a1b");
}

// The maker never adopts a folder: a name that exists already is refused, and what is in it stays.
#[test]
fn the_maker_refuses_an_existing_name() {
    let hex = mux_agent::util::hex_id().unwrap();
    let first = fake_root(|| hex.clone()).unwrap();
    std::fs::write(first.path().join("evidence"), "x").unwrap();
    let again = fake_root(|| hex.clone());
    assert_eq!(
        again.err().map(|e| e.kind()),
        Some(std::io::ErrorKind::AlreadyExists),
        "an existing folder was adopted"
    );
    assert!(first.path().join("evidence").is_file());
}

// Compiles `body` against spawned.rs as a library: whether rustc accepted it, and what it said.
fn compiles(dir: &Path, body: &str) -> (bool, String) {
    let module = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/spawned.rs");
    let sample = dir.join("sample.rs");
    let text = format!(
        "#[path = {:?}]\nmod spawned;\nuse spawned::Spawned;\n{body}\n",
        module.to_string_lossy()
    );
    std::fs::write(&sample, text).unwrap();
    let out = bounded::output(
        std::process::Command::new("rustc")
            .args([
                "--edition",
                "2024",
                "--crate-type",
                "lib",
                "--emit",
                "metadata",
                "-o",
            ])
            .arg(dir.join("sample.rmeta"))
            .arg(&sample),
        bounded::LIMIT,
    )
    .expect("rustc runs");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

// A reaped child can never be killed: a wait consumes the `Spawned`, so a kill after it does not compile, while a kill
// before it does.
#[test]
fn spawned_cannot_kill_after_a_wait() {
    let dir = fake_root(|| mux_agent::util::hex_id().unwrap()).unwrap();
    let (ok, said) = compiles(
        dir.path(),
        "pub fn before(mut s: Spawned) { let _ = s.kill_unreaped(); let _ = s.wait(); }",
    );
    assert!(ok, "a kill before the wait must compile: {said}");
    let (ok, said) = compiles(
        dir.path(),
        "pub fn after(mut s: Spawned) { let _ = s.wait(); let _ = s.kill_unreaped(); }",
    );
    assert!(
        !ok && said.contains("E0382"),
        "a kill after a wait compiled: {said}"
    );
}

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use teardown::{
    CoreLink, Holders, Parts, ProcOs, Reach, Spellings, Status, TableHolders, Verdict, Watch,
};

type Log = Arc<Mutex<Vec<String>>>;

fn say(log: &Log, what: String) {
    log.lock().unwrap().push(what);
}

fn said(log: &Log) -> Vec<String> {
    log.lock().unwrap().clone()
}

fn status(pid: u32) -> Result<Option<Status>, String> {
    Ok(Some(Status {
        pid,
        holders: vec![],
    }))
}

fn hex() -> String {
    mux_agent::util::hex_id().unwrap()
}

// A core: each status call takes the next answer (the last one repeats); a stop fails while `stop_fails` is set.
struct FakeCore {
    log: Log,
    answers: Mutex<VecDeque<Result<Option<Status>, String>>>,
    terminals: Vec<u32>,
    stop_fails: AtomicBool,
    // Once a stop succeeded, every status is this: nothing answers (a stopped core), or a core started again.
    stopped: AtomicBool,
    after_stop: Mutex<Result<Option<Status>, String>>,
}

impl FakeCore {
    fn new(log: &Log, answers: Vec<Result<Option<Status>, String>>) -> Arc<FakeCore> {
        Self::with_terminals(log, answers, vec![])
    }
    fn with_terminals(
        log: &Log,
        answers: Vec<Result<Option<Status>, String>>,
        terminals: Vec<u32>,
    ) -> Arc<FakeCore> {
        Arc::new(FakeCore {
            log: log.clone(),
            answers: Mutex::new(answers.into()),
            terminals,
            stop_fails: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            after_stop: Mutex::new(Ok(None)),
        })
    }
}

impl CoreLink for FakeCore {
    fn status(&self) -> Result<Option<Status>, String> {
        say(&self.log, "status".into());
        if self.stopped.load(Ordering::SeqCst) {
            return self.after_stop.lock().unwrap().clone();
        }
        let mut a = self.answers.lock().unwrap();
        if a.len() > 1 {
            a.pop_front().unwrap()
        } else {
            a[0].clone()
        }
    }
    fn terminal_pids(&self) -> Result<Vec<u32>, String> {
        say(&self.log, "list".into());
        Ok(self.terminals.clone())
    }
    fn stop(&self) -> Result<(), String> {
        say(&self.log, "stop".into());
        if self.stop_fails.load(Ordering::SeqCst) {
            Err("hc server stop exited 1".into())
        } else {
            self.stopped.store(true, Ordering::SeqCst);
            Ok(())
        }
    }
    fn start(&self) -> Result<(), String> {
        say(&self.log, "start".into());
        self.stopped.store(false, Ordering::SeqCst);
        Ok(())
    }
    fn endpoint(&self) -> PathBuf {
        PathBuf::from("/nowhere/h.sock")
    }
}

// The OS: every watch shows an exit while `exits` is set, and its own pid's exit once signalled; each pid's starts are
// its successive answers in `starts` (100 when none is set).
struct FakeOs {
    log: Log,
    exits: Arc<AtomicBool>,
    cascade: Arc<AtomicBool>,
    starts: Arc<Mutex<HashMap<u32, VecDeque<i64>>>>,
}

struct FakeWatch {
    log: Log,
    pid: u32,
    exits: Arc<AtomicBool>,
    signalled: AtomicBool,
    // Set: a signal to any pid ends every watched pid (a holder whose clients go with it).
    cascade: Arc<AtomicBool>,
}

impl Watch for FakeWatch {
    fn exited(&self, _: Duration) -> bool {
        say(&self.log, format!("exited {}", self.pid));
        self.exits.load(Ordering::SeqCst) || self.signalled.load(Ordering::SeqCst)
    }
    fn signal(&self) -> Result<(), String> {
        say(&self.log, format!("signal {}", self.pid));
        self.signalled.store(true, Ordering::SeqCst);
        if self.cascade.load(Ordering::SeqCst) {
            self.exits.store(true, Ordering::SeqCst);
        }
        Ok(())
    }
}

impl ProcOs for FakeOs {
    fn watch(&self, pid: u32, kill: bool) -> Result<Box<dyn Watch>, String> {
        say(
            &self.log,
            format!("watch {pid}{}", if kill { " kill" } else { "" }),
        );
        Ok(Box::new(FakeWatch {
            log: self.log.clone(),
            pid,
            exits: self.exits.clone(),
            signalled: AtomicBool::new(false),
            cascade: self.cascade.clone(),
        }))
    }
    fn start(&self, pid: u32) -> Option<i64> {
        say(&self.log, format!("start {pid}"));
        let mut s = self.starts.lock().unwrap();
        let q = s.entry(pid).or_insert_with(|| VecDeque::from([100]));
        if q.len() > 1 {
            q.pop_front()
        } else {
            q.front().copied()
        }
    }
}

struct FakeHolders {
    log: Log,
    held: Arc<AtomicBool>,
    // Held only until a core's stop: holders a stopped core takes with it.
    until_stop: Arc<AtomicBool>,
    // Held for the first read only: holders that leave by themselves.
    fade: Arc<AtomicBool>,
}

impl Holders for FakeHolders {
    fn settle(&self, _: &Spellings) -> Result<(), String> {
        let stopped = said(&self.log).iter().any(|l| l == "stop");
        say(&self.log, "holders".into());
        let held = self.held.load(Ordering::SeqCst)
            && !(self.until_stop.load(Ordering::SeqCst) && stopped);
        if held && self.fade.load(Ordering::SeqCst) {
            self.held.store(false, Ordering::SeqCst);
        }
        if held {
            Err("pid 9 names the folder".into())
        } else {
            Ok(())
        }
    }
}

struct World {
    log: Log,
    exits: Arc<AtomicBool>,
    cascade: Arc<AtomicBool>,
    held: Arc<AtomicBool>,
    until_stop: Arc<AtomicBool>,
    fade: Arc<AtomicBool>,
    starts: Arc<Mutex<HashMap<u32, VecDeque<i64>>>>,
}

impl World {
    fn new() -> World {
        World {
            log: Arc::default(),
            exits: Arc::new(AtomicBool::new(true)),
            cascade: Arc::new(AtomicBool::new(false)),
            held: Arc::new(AtomicBool::new(false)),
            until_stop: Arc::new(AtomicBool::new(false)),
            fade: Arc::new(AtomicBool::new(false)),
            starts: Arc::default(),
        }
    }
    fn parts(&self) -> Parts {
        Parts {
            os: Arc::new(FakeOs {
                log: self.log.clone(),
                exits: self.exits.clone(),
                cascade: self.cascade.clone(),
                starts: self.starts.clone(),
            }),
            holders: Arc::new(FakeHolders {
                log: self.log.clone(),
                held: self.held.clone(),
                until_stop: self.until_stop.clone(),
                fade: self.fade.clone(),
            }),
        }
    }
    fn root(&self) -> Root {
        Root::make_in(&base(), "mxt-", hex, self.parts()).unwrap()
    }
    fn child(&self, parent: &Root) -> Root {
        parent.child_in("mxt-", hex, self.parts()).unwrap()
    }
}

fn kept(v: &Verdict) -> String {
    match v {
        Verdict::Kept(why) => why.join("; "),
        Verdict::Gone => panic!("removed, though it had to be kept"),
    }
}

// The one proof, in its order: the checked status names the pid, its exit handle opens, a second status names the same
// pid, and only then the stop; the handle shows the exit, then the holder read. A handle opened after the stop would
// watch whatever has the pid by then.
#[test]
fn the_exit_handle_is_opened_before_the_stop() {
    let w = World::new();
    let root = w.root();
    root.handle().core(FakeCore::new(&w.log, vec![status(7)]));
    assert_eq!(root.release(), Verdict::Gone);
    assert_eq!(
        said(&w.log),
        [
            "status", "watch 7", "status", "stop", "exited 7", "holders", "status"
        ]
    );
    assert!(!root.path().exists());
}

// A core that will not stop is kept running and never signalled: the folder stays, and the test fails naming the pid
// and the folder.
#[test]
fn a_stop_failure_keeps_the_folder_and_names_the_pid_and_the_folder() {
    let w = World::new();
    let parent = w.root();
    let child = w.child(&parent);
    let core = FakeCore::new(&w.log, vec![status(7)]);
    core.stop_fails.store(true, Ordering::SeqCst);
    child.handle().core(core.clone());
    let path = child.path().to_path_buf();
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(child)))
        .expect_err("a kept folder must fail the test");
    let message = panic.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(
        path.is_dir(),
        "the folder of a core that would not stop was removed"
    );
    assert!(
        message.contains("pid 7") && message.contains(&path.display().to_string()),
        "{message}"
    );
    assert!(
        !said(&w.log).iter().any(|l| l.starts_with("signal")),
        "{:?}",
        said(&w.log)
    );
    core.stop_fails.store(false, Ordering::SeqCst);
    assert_eq!(parent.release(), Verdict::Gone);
}

// The folder goes only when the handle saw the exit after the stop AND the holder read is clean; either alone keeps it.
#[test]
fn a_removal_needs_the_exit_and_no_holder() {
    for (exits, held) in [(false, false), (true, true), (false, true), (true, false)] {
        let w = World::new();
        w.exits.store(exits, Ordering::SeqCst);
        w.held.store(held, Ordering::SeqCst);
        let root = w.root();
        root.handle().core(FakeCore::new(&w.log, vec![status(7)]));
        let verdict = root.release();
        if exits && !held {
            assert_eq!(verdict, Verdict::Gone);
            continue;
        }
        let why = kept(&verdict);
        assert!(root.path().is_dir(), "exits {exits} held {held}: removed");
        assert!(why.contains("pid"), "{why}");
        w.exits.store(true, Ordering::SeqCst);
        w.held.store(false, Ordering::SeqCst);
        assert_eq!(root.release(), Verdict::Gone);
    }
}

// A second status naming another pid means the handle may watch another process: nothing is stopped, the folder stays.
#[test]
fn a_handle_on_a_pid_the_core_no_longer_names_keeps_the_folder() {
    let w = World::new();
    let root = w.root();
    root.handle()
        .core(FakeCore::new(&w.log, vec![status(7), status(8), status(8)]));
    let why = kept(&root.release());
    assert!(why.contains("pid 7"), "{why}");
    assert!(
        !said(&w.log).contains(&"stop".to_string()),
        "{:?}",
        said(&w.log)
    );
    assert_eq!(root.release(), Verdict::Gone);
}

// A parent asks every child it made for its verdict, dropped or not: a live child that is Kept keeps the parent.
#[test]
fn a_parent_keeps_its_folder_while_a_live_child_is_kept() {
    let w = World::new();
    let parent = w.root();
    let child = w.child(&parent);
    let core = FakeCore::new(&w.log, vec![status(7)]);
    core.stop_fails.store(true, Ordering::SeqCst);
    child.handle().core(core.clone());
    let why = kept(&parent.release());
    assert!(parent.path().is_dir() && child.path().is_dir(), "{why}");
    assert!(why.contains(&child.path().display().to_string()), "{why}");
    core.stop_fails.store(false, Ordering::SeqCst);
    assert_eq!(parent.release(), Verdict::Gone);
    assert_eq!(child.release(), Verdict::Gone);
}

// A check a fixture registered (a multiplexer server that must be gone) keeps the folder while it fails.
#[test]
fn a_failed_check_keeps_the_folder() {
    let w = World::new();
    let root = w.root();
    let up = Arc::new(AtomicBool::new(true));
    let seen = up.clone();
    root.handle().check(Box::new(move || {
        if seen.load(Ordering::SeqCst) {
            Err("tmux -S /x/s survived its stop".into())
        } else {
            Ok(())
        }
    }));
    let why = kept(&root.release());
    assert!(why.contains("survived its stop"), "{why}");
    assert!(root.path().is_dir());
    up.store(false, Ordering::SeqCst);
    assert_eq!(root.release(), Verdict::Gone);
}

// The core's status is read from its own reply only: another request's id, an error, no pid or no JSON is refused.
#[test]
fn a_reply_with_the_wrong_request_id_is_refused() {
    let ok = br#"{"jsonrpc":"2.0","id":41,"result":{"pid":7,"holders":[{"pid":9,"instance":"a","current":true,"terminals":1}]}}"#;
    assert_eq!(
        teardown::parse_status(ok, 41),
        Ok(Status {
            pid: 7,
            holders: vec![9]
        })
    );
    for bad in [
        &br#"{"jsonrpc":"2.0","id":40,"result":{"pid":7,"holders":[]}}"#[..],
        br#"{"jsonrpc":"2.0","id":41,"error":{"code":1,"message":"x"}}"#,
        br#"{"jsonrpc":"2.0","id":41,"result":{"holders":[]}}"#,
        br#"{"jsonrpc":"2.0","id":41,"result":{"pid":7}}"#,
        br#"{"jsonrpc":"2.0","id":41,"result":{"pid":7,"holders":[{"instance":"a"}]}}"#,
        b"not json",
    ] {
        assert!(
            teardown::parse_status(bad, 41).is_err(),
            "accepted {}",
            String::from_utf8_lossy(bad)
        );
    }
    let list = br#"{"jsonrpc":"2.0","id":5,"result":{"terminals":[{"pid":20,"foreground":{"pid":21}},{"pid":null,"foreground":null}]}}"#;
    assert_eq!(teardown::parse_terminal_pids(list, 5), Ok(vec![20, 21]));
    assert!(teardown::parse_terminal_pids(list, 6).is_err());
}

fn row(pid: u32, image: &str, argv: Option<&[&str]>) -> mux_agent::proc::Row {
    mux_agent::proc::Row {
        pid,
        ppid: 1,
        start: Some(1),
        path: None,
        argv: argv.map(|a| a.iter().map(|s| s.to_string()).collect()),
        image: Some(image.into()),
    }
}

// Paths in the separator of the OS under test, so the same cases hold on Windows.
fn p(unix: &str) -> String {
    if cfg!(windows) {
        format!("C:{}", unix.replace('/', "\\"))
    } else {
        unix.to_string()
    }
}

fn spellings() -> Spellings {
    Spellings {
        roots: vec![PathBuf::from(p("/t/mxt-1"))],
        endpoints: vec![PathBuf::from(p("/t/mxt-1/run/h.sock"))],
    }
}

fn reader(rows: io::Result<Vec<mux_agent::proc::Row>>, reach: Reach) -> TableHolders {
    let rows = Mutex::new(Some(rows));
    TableHolders {
        table: Box::new(move || rows.lock().unwrap().take().unwrap_or_else(|| Ok(vec![]))),
        connect: Box::new(move |_| reach),
        within: Duration::ZERO,
    }
}

// A table that cannot be read is no proof that nothing holds the folder.
#[test]
fn a_failed_holder_read_keeps_the_folder() {
    let r = reader(
        Err(io::Error::other("proc_listallpids failed")),
        Reach::Refused,
    );
    let why = r.settle(&spellings()).expect_err("a failed read passed");
    assert!(why.contains("proc_listallpids failed"), "{why}");
}

// What holds the folder: a process naming it (whole path components), a herdr-core or hc row that cannot be read, an
// endpoint that accepts or cannot be told refused. A name that only starts the same does not.
#[test]
fn the_holder_read_counts_what_names_the_root_or_cannot_be_read() {
    let sp = spellings();
    let other = p("/t/mxt-10/x");
    let deeper = p("/x/t/mxt-1");
    let clean = vec![
        row(5, "sh", Some(&["sh", &other])),
        row(6, "sh", Some(&["sh", &deeper])),
        row(7, "herdr-core", Some(&["herdr-core", "server"])),
    ];
    assert_eq!(
        reader(Ok(clean.clone()), Reach::Refused).settle(&sp),
        Ok(())
    );
    let socket = p("/t/mxt-1/run/h.holder.1.sock");
    let home = format!("HOME={}", p("/t/mxt-1/home"));
    let mut by_argv = clean.clone();
    by_argv.push(row(
        9,
        "herdr-core",
        Some(&["herdr-core", "hold", "--socket", &socket]),
    ));
    let mut by_value = clean.clone();
    by_value.push(row(9, "env", Some(&["env", &home])));
    let mut by_path = clean.clone();
    let mut exe = row(9, "claude", Some(&["claude"]));
    exe.path = Some(p("/t/mxt-1/bin/claude"));
    by_path.push(exe);
    let mut unreadable = clean.clone();
    unreadable.push(row(9, "herdr-core", None));
    let mut unreadable_hc = clean.clone();
    unreadable_hc.push(row(9, "HC.EXE", None));
    for (what, rows) in [
        ("argv", by_argv),
        ("a variable's value", by_value),
        ("the executable", by_path),
        ("an unreadable herdr-core", unreadable),
        ("an unreadable HC.EXE", unreadable_hc),
    ] {
        let why = reader(Ok(rows), Reach::Refused)
            .settle(&sp)
            .expect_err(what);
        assert!(why.contains("pid 9"), "{what}: {why}");
    }
    for reach in [Reach::Accepted, Reach::Unknown] {
        let why = reader(Ok(clean.clone()), reach)
            .settle(&sp)
            .expect_err("an endpoint that is not refused");
        assert!(why.contains("h.sock"), "{why}");
    }
}

// crash() signals only what the core's own checked replies name: each pid's start, its handle, its start again; the
// replies read again with every handle open; then per pid a zero-timeout look for a queued exit, the signal, the
// wait for its exit.
#[test]
fn crash_opens_each_handle_and_checks_its_start_before_the_signal() {
    let w = World::new();
    w.exits.store(false, Ordering::SeqCst);
    let root = w.root();
    root.handle()
        .core(FakeCore::with_terminals(&w.log, vec![status(7)], vec![11]));
    root.handle().crash(&[7, 11]).unwrap();
    assert_eq!(
        said(&w.log),
        [
            "status",
            "list",
            "start 7",
            "watch 7 kill",
            "start 7",
            "start 11",
            "watch 11 kill",
            "start 11",
            "status",
            "list",
            "exited 7",
            "signal 7",
            "exited 7",
            "exited 11",
            "signal 11",
            "exited 11"
        ]
    );
    w.exits.store(true, Ordering::SeqCst);
    assert_eq!(root.release(), Verdict::Gone);
}

#[test]
fn crash_refuses_a_pid_the_core_does_not_name() {
    let w = World::new();
    w.exits.store(false, Ordering::SeqCst);
    let root = w.root();
    root.handle().core(FakeCore::new(&w.log, vec![status(7)]));
    let why = root
        .handle()
        .crash(&[7, 12])
        .expect_err("a pid no reply names");
    assert!(why.contains("pid 12"), "{why}");
    let acted = said(&w.log)
        .into_iter()
        .any(|l| l.starts_with("watch") || l.starts_with("signal"));
    assert!(!acted, "{:?}", said(&w.log));
    w.exits.store(true, Ordering::SeqCst);
    assert_eq!(root.release(), Verdict::Gone);
}

#[test]
fn crash_refuses_a_pid_whose_start_changed() {
    let w = World::new();
    w.exits.store(false, Ordering::SeqCst);
    w.starts
        .lock()
        .unwrap()
        .insert(7, VecDeque::from([100, 200]));
    let root = w.root();
    root.handle().core(FakeCore::new(&w.log, vec![status(7)]));
    let why = root.handle().crash(&[7]).expect_err("a changed start");
    assert!(why.contains("start changed"), "{why}");
    assert!(
        !said(&w.log).iter().any(|l| l.starts_with("signal")),
        "{:?}",
        said(&w.log)
    );
    w.exits.store(true, Ordering::SeqCst);
    assert_eq!(root.release(), Verdict::Gone);
}

#[test]
fn crash_refuses_a_pid_whose_exit_is_queued() {
    let w = World::new();
    let root = w.root();
    root.handle().core(FakeCore::new(&w.log, vec![status(7)]));
    let why = root
        .handle()
        .crash(&[7])
        .expect_err("an exit already queued");
    assert!(why.contains("exit"), "{why}");
    assert!(
        !said(&w.log).iter().any(|l| l.starts_with("signal")),
        "{:?}",
        said(&w.log)
    );
    assert_eq!(root.release(), Verdict::Gone);
}

// The real handle: once the exit of the process it watches is seen, it sends nothing. The child is this test's own and
// unreaped throughout, so its pid cannot name another process; it ends by itself when its stdin closes.
#[test]
fn a_real_watch_that_saw_the_exit_refuses_the_signal() {
    let mut command = if cfg!(windows) {
        let mut c = std::process::Command::new("findstr");
        c.arg("x");
        c
    } else {
        std::process::Command::new("cat")
    };
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null());
    let mut child = bounded::Spawned::start(&mut command).unwrap();
    let watch = teardown::HostOs
        .watch(child.id(), true)
        .expect("a handle on a running child");
    assert!(!watch.exited(Duration::ZERO), "an exit seen while it runs");
    drop(child.stdin());
    assert!(
        watch.exited(Duration::from_secs(60)),
        "the child never exited"
    );
    let why = watch
        .signal()
        .expect_err("signalled a process whose exit was seen");
    assert!(why.contains("exit"), "{why}");
    child.wait().unwrap();
}

// A stop in the middle of a test is the same proof as a release's, and keeps the folder; a failed one names the pid.
#[test]
fn a_stop_mid_test_runs_the_one_proof_and_keeps_the_folder() {
    let w = World::new();
    let root = w.root();
    let core = FakeCore::new(&w.log, vec![status(7)]);
    root.handle().core(core.clone());
    assert_eq!(root.handle().stop_core(core.as_ref()), Ok(()));
    assert_eq!(
        said(&w.log),
        ["status", "watch 7", "status", "stop", "exited 7"]
    );
    assert!(root.path().is_dir());
    // Running again, its next stop fails.
    core.start().unwrap();
    core.stop_fails.store(true, Ordering::SeqCst);
    let why = root
        .handle()
        .stop_core(core.as_ref())
        .expect_err("a failed stop");
    assert!(why.contains("pid 7"), "{why}");
    core.stop_fails.store(false, Ordering::SeqCst);
    assert_eq!(root.release(), Verdict::Gone);
}

// A core that is gone (killed by crash) may leave its holders running, and nothing may signal them: the release starts a
// new core on the same private endpoint, which adopts them, and stops it through the one proof. A core gone with nothing
// held is not started again.
#[test]
fn a_gone_core_whose_holders_remain_is_started_and_stopped_through_hc() {
    let w = World::new();
    let root = w.root();
    let gone: Result<Option<Status>, String> = Ok(None);
    root.handle()
        .core(FakeCore::new(&w.log, vec![gone.clone(), status(8)]));
    // The holders end with the adopting core's stop.
    w.held.store(true, Ordering::SeqCst);
    w.until_stop.store(true, Ordering::SeqCst);
    assert_eq!(root.release(), Verdict::Gone);
    let seen = said(&w.log);
    let from = seen.iter().position(|l| l == "start").expect("no start");
    assert_eq!(
        seen[from..],
        [
            "start", "status", "watch 8", "status", "stop", "exited 8", "holders", "status"
        ],
        "{seen:?}"
    );
    let w = World::new();
    let root = w.root();
    root.handle().core(FakeCore::new(&w.log, vec![gone]));
    assert_eq!(root.release(), Verdict::Gone);
    assert!(
        !said(&w.log).contains(&"start".to_string()),
        "{:?}",
        said(&w.log)
    );
}

// A start counts only for a core it started just now: hc reports an uptime under 10 s. A core that was already running
// (an older uptime), or a reply without one, is never adopted as this fixture's own.
#[test]
fn a_start_is_ours_only_with_an_uptime_under_ten_seconds() {
    let ok = serde_json::json!({"pid": 7, "uptime_ms": 120, "core": {"id": "c"}});
    assert_eq!(teardown::parse_started(&ok), Ok(7));
    for bad in [
        serde_json::json!({"pid": 7, "uptime_ms": 10_000}),
        serde_json::json!({"pid": 7}),
        serde_json::json!({"uptime_ms": 5}),
        serde_json::json!("started"),
    ] {
        assert!(teardown::parse_started(&bad).is_err(), "accepted {bad}");
    }
}

// On Windows a holder's command line names its pipe, `<endpoint stem>.holder.<id>.sock`, not the folder: that counts
// as holding it too. A pipe whose name only starts the same does not.
#[test]
fn a_holder_naming_the_endpoint_holds_the_root() {
    let sp = Spellings {
        roots: vec![PathBuf::from(p("/t/mxt-1"))],
        endpoints: vec![PathBuf::from(r"\\.\pipe\mt-0a1b")],
    };
    let ours = r"\\.\pipe\mt-0a1b.holder.77.sock";
    let theirs = r"\\.\pipe\mt-0a1bc.holder.77.sock";
    let clean = vec![row(
        5,
        "herdr-core.exe",
        Some(&["herdr-core.exe", "hold", "--socket", theirs]),
    )];
    assert_eq!(
        reader(Ok(clean.clone()), Reach::Refused).settle(&sp),
        Ok(())
    );
    let mut held = clean;
    held.push(row(
        9,
        "herdr-core.exe",
        Some(&["herdr-core.exe", "hold", "--socket", ours]),
    ));
    let why = reader(Ok(held), Reach::Refused)
        .settle(&sp)
        .expect_err("a holder of the pipe");
    assert!(why.contains("pid 9"), "{why}");
}

// A fixture inside a root finds that root by its folder: the deepest live root that holds it. A folder outside every
// live root, or one whose root was released, has none, so a core can never register on a folder no root owns.
#[test]
fn a_folder_finds_the_deepest_live_root_that_holds_it() {
    let w = World::new();
    let parent = w.root();
    let child = w.child(&parent);
    let inner = child.join("core");
    std::fs::create_dir(&inner).unwrap();
    let found = teardown::Handle::of(&inner).expect("the child root");
    assert_eq!(found.path(), child.path());
    assert_eq!(
        teardown::Handle::of(&parent.join("x")).unwrap().path(),
        parent.path()
    );
    let elsewhere = parent.path().with_file_name("mxt-not-a-root");
    assert!(teardown::Handle::of(&elsewhere).is_none());
    assert_eq!(child.release(), Verdict::Gone);
    assert_eq!(
        teardown::Handle::of(&parent.join("x")).unwrap().path(),
        parent.path()
    );
    drop(child);
    assert_eq!(parent.release(), Verdict::Gone);
    assert!(teardown::Handle::of(&parent.join("x")).is_none());
}

// A crash of several pids in one call: once one is signalled, a later one that exits by itself (a client whose holder
// was just killed) is not signalled, and that is no failure. Before any signal, a queued exit still refuses the call.
#[test]
fn crash_sends_nothing_to_a_pid_that_exits_with_an_earlier_one() {
    let w = World::new();
    w.exits.store(false, Ordering::SeqCst);
    let root = w.root();
    root.handle()
        .core(FakeCore::with_terminals(&w.log, vec![status(7)], vec![11]));
    // Pid 11 exits as soon as pid 7 is signalled.
    w.cascade.store(true, Ordering::SeqCst);
    assert_eq!(root.handle().crash(&[7, 11]), Ok(()));
    assert!(
        !said(&w.log).contains(&"signal 11".to_string()),
        "{:?}",
        said(&w.log)
    );
    assert_eq!(root.release(), Verdict::Gone);
}

// Nothing listens on a path with no socket at it: a missing path and a file that is not a socket are refused, so a
// failed start that left a plain file at the endpoint does not keep the folder. A socket nobody listens on is refused
// too; one that listens is accepted.
#[cfg(unix)]
#[test]
fn reach_refuses_a_path_where_no_socket_can_listen() {
    let w = World::new();
    let root = w.root();
    assert_eq!(teardown::reach(&root.join("none.sock")), Reach::Refused);
    std::fs::write(root.join("file.sock"), "").unwrap();
    assert_eq!(teardown::reach(&root.join("file.sock")), Reach::Refused);
    let listener = std::os::unix::net::UnixListener::bind(root.join("live.sock")).unwrap();
    assert_eq!(teardown::reach(&root.join("live.sock")), Reach::Accepted);
    drop(listener);
    assert_eq!(teardown::reach(&root.join("live.sock")), Reach::Refused);
    assert_eq!(root.release(), Verdict::Gone);
}

// One endpoint has one link: a second link registered for the same endpoint replaces the first, so a core is asked
// once per release, by the newest link that speaks for it.
#[test]
fn a_second_link_for_an_endpoint_replaces_the_first() {
    let w = World::new();
    let root = w.root();
    let first = FakeCore::new(&w.log, vec![status(7)]);
    let second = FakeCore::new(&w.log, vec![status(7)]);
    second.stop_fails.store(true, Ordering::SeqCst);
    root.handle().core(first);
    root.handle().core(second.clone());
    let why = kept(&root.release());
    assert!(why.contains("pid 7"), "{why}");
    assert_eq!(
        said(&w.log).iter().filter(|l| *l == "stop").count(),
        1,
        "{:?}",
        said(&w.log)
    );
    second.stop_fails.store(false, Ordering::SeqCst);
    assert_eq!(root.release(), Verdict::Gone);
}

// Holders of a gone core that leave by themselves are waited out first: no core is started to adopt them.
#[test]
fn holders_that_leave_by_themselves_start_no_core() {
    let w = World::new();
    let root = w.root();
    root.handle().core(FakeCore::new(&w.log, vec![Ok(None)]));
    w.held.store(true, Ordering::SeqCst);
    w.fade.store(true, Ordering::SeqCst);
    assert_eq!(root.release(), Verdict::Gone);
    assert!(
        !said(&w.log).contains(&"start".to_string()),
        "{:?}",
        said(&w.log)
    );
}

// A core that comes back on its endpoint after its stop (an hc call that started it again) keeps the folder: the
// release asks every core's endpoint once more after the holder read, and names the pid that answers there.
#[test]
fn a_core_that_starts_again_after_its_stop_keeps_the_folder_naming_it() {
    let w = World::new();
    let root = w.root();
    // The proof's two reads see pid 7; every read after its stop sees pid 9, a core started again.
    let core = FakeCore::new(&w.log, vec![status(7)]);
    *core.after_stop.lock().unwrap() = status(9);
    root.handle().core(core.clone());
    let why = kept(&root.release());
    assert!(why.contains("pid 9") && why.contains("h.sock"), "{why}");
    assert!(root.path().is_dir());
    // The core that came back is stopped through the same proof, so the failure leaks nothing: a second stop, and the
    // exit of pid 9 seen after it.
    let seen = said(&w.log);
    let stops: Vec<usize> = seen
        .iter()
        .enumerate()
        .filter(|(_, l)| *l == "stop")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(stops.len(), 2, "{seen:?}");
    assert!(
        seen[stops[1]..].contains(&"exited 9".to_string()),
        "{seen:?}"
    );
    // Once nothing answers there any more, the folder goes: this test leaves nothing behind.
    *core.after_stop.lock().unwrap() = Ok(None);
    assert_eq!(root.release(), Verdict::Gone);
}
