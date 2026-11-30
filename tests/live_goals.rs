//! The goal keeper on private hc cores (R11, live, Unix): delivery to fake clients, the nudge, the one-keeper lock,
//! its end, and that neither `goal -List` nor the keeper ever starts a core.
//!
//! Each core is private: its own HOME, XDG folders and runtime folder under a fresh `/tmp/mxk-<hex>` folder, a random
//! `HC_SESSION`, and no `HC_SOCKET` or other endpoint variable, so nothing reaches the user's own core. A core is
//! stopped only once it is proven this fixture's own: its start reported an uptime under 10 s and its socket is inside
//! the fixture's folder. Goals are recorded and the keeper started through the library (`team_state::goals`,
//! `goals::verb::start_keeper`), as the verb does after its person check, which needs a multiplexer pane.
#![cfg(all(feature = "live", unix))]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mux_agent::spawn;
use serde_json::{Value, json};

const CALL: Duration = Duration::from_secs(30);
// Generous for loaded runners: a wait only runs this long when something is wrong.
const WAIT: Duration = Duration::from_secs(60);

type OsEnv = Vec<(OsString, OsString)>;

struct Core {
    dir: PathBuf,
    session: String,
    env: OsEnv,
    hc: PathBuf,
    /// The core's pid and start, once proven this fixture's own.
    proven: Option<(u32, Option<i64>)>,
    /// Its canonical id, once started: the lock files of that id are removed when the fixture ends, pass or fail.
    id: Option<String>,
}

impl Core {
    /// A private core's folders and environment; not started.
    fn new() -> Core {
        let dir = PathBuf::from("/tmp").join(format!("mxk-{}", mux_agent::util::hex_id().unwrap()));
        std::fs::create_dir(&dir).unwrap();
        // The real path (macOS /tmp is a link): the state root is resolved through it.
        let dir = std::fs::canonicalize(&dir).unwrap();
        for sub in ["home", "run", "tmp", "state", "config", "bin"] {
            std::fs::create_dir(dir.join(sub)).unwrap();
        }
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
        let hc = installed_hc(&std::env::var("PATH").unwrap_or_default());
        // A random core session name (not a folder).
        let session = format!("goal-live-{}", mux_agent::util::hex_id().unwrap());
        let p = |s: &str| dir.join(s).into_os_string();
        let bin = hc.parent().unwrap().to_string_lossy().into_owned();
        let env: OsEnv = [
            ("PATH", format!("{bin}:/usr/bin:/bin").into()),
            ("HOME", p("home")),
            ("XDG_RUNTIME_DIR", p("run")),
            ("XDG_STATE_HOME", p("state")),
            ("XDG_CONFIG_HOME", p("config")),
            ("TMPDIR", p("tmp")),
            ("HC_SESSION", session.clone().into()),
            ("MUX_AGENTS_STATE", p("mux-state")),
            ("MUX_AGENTS_GOAL_IDLE_MS", "2000".into()),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v))
        .collect();
        for client in ["claude", "copilot"] {
            std::fs::copy(
                env!("CARGO_BIN_EXE_fake-client"),
                dir.join("bin").join(client),
            )
            .unwrap();
        }
        Core {
            dir,
            session,
            env,
            hc,
            proven: None,
            id: None,
        }
    }

    fn socket(&self) -> PathBuf {
        self.dir
            .join("run")
            .join("herdr-core")
            .join(format!("{}.sock", self.session))
    }

    fn hc(&self, args: &[&str]) -> spawn::Out {
        spawn::captured_env(&self.hc, args, CALL, &self.env).unwrap()
    }

    /// Starts the core and proves it this fixture's own (uptime under 10 s, socket inside its folder); panics
    /// otherwise, and then never stops it.
    fn start(&mut self) -> String {
        let out = self.hc(&["server", "start", "--json"]);
        assert_eq!(out.code, 0, "{out:?}");
        let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
        let uptime = v["uptime_ms"].as_u64().unwrap_or(u64::MAX);
        let socket = self.socket();
        assert!(
            uptime < 10_000 && socket.starts_with(&self.dir) && is_socket(&socket),
            "the core is not proven this fixture's own: {v}"
        );
        let pid = v["pid"].as_u64().unwrap() as u32;
        let table = mux_agent::proc::host().table().unwrap();
        let start = table.iter().find(|r| r.pid == pid).and_then(|r| r.start);
        self.proven = Some((pid, start));
        let id = v["core"]["id"].as_str().unwrap().to_string();
        self.id = Some(canonical(&id));
        id
    }

    /// Stops a proven core; a stop that fails kills the very process this fixture started. Waits until nothing
    /// names this fixture's folder. A core never proven is never stopped.
    fn stop(&mut self) {
        let Some((pid, start)) = self.proven.take() else {
            return;
        };
        let stopped = spawn::captured_env(&self.hc, &["server", "stop", "--json"], CALL, &self.env)
            .is_ok_and(|o| o.code == 0);
        let host = mux_agent::proc::host();
        if !stopped && let Some(opened) = host.open(pid).filter(|o| Some(o.start) == start) {
            host.kill(opened);
        }
        let end = Instant::now() + WAIT;
        while !self.processes().is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The processes whose argv or path names this fixture's folder (its core, holders and terminals).
    fn processes(&self) -> Vec<(u32, String)> {
        let mark = self.dir.to_string_lossy().into_owned();
        let short = mark.strip_prefix("/private").unwrap_or(&mark).to_string();
        let names = |s: &str| s.contains(&mark) || s.contains(&short);
        mux_agent::proc::host()
            .table()
            .unwrap_or_default()
            .into_iter()
            .filter(|r| {
                r.argv.iter().flatten().any(|a| names(a)) || r.path.as_deref().is_some_and(names)
            })
            .map(|r| (r.pid, r.argv.unwrap_or_default().join(" ")))
            .collect()
    }

    /// A raw call on this core's socket.
    fn call(&self, method: &str, params: Value) -> Result<Value, mux_agent::goals::rpc::Failed> {
        let deadline = Instant::now() + CALL;
        mux_agent::goals::rpc::connect(&self.socket(), deadline)?.call(1, method, params, deadline)
    }

    /// The library's view of this core: its environment, state root and the built mux-agent.
    fn ctx(&self) -> mux_agent::ctx::Ctx {
        let env = mux_agent::ctx::Env::from_os(self.env.iter().cloned());
        mux_agent::ctx::Ctx {
            env,
            pid: std::process::id(),
            cwd: self.dir.clone(),
            home: self.dir.join("home"),
            state_root: self.dir.join("mux-state"),
            exe: PathBuf::from(env!("CARGO_BIN_EXE_mux-agent")),
            os: mux_agent::proc::host(),
            mux: std::cell::RefCell::new(None),
            member_mux: std::cell::RefCell::new(mux_agent::mux::MemberMux::Caller),
            hc: Box::new(mux_agent::hc::NativeHc),
            clock: Box::new(mux_agent::ctx::SystemClock),
            admitted: false,
            tty: false,
        }
    }

    /// A fake client (`claude` or `copilot`) in a terminal of its own, a managed member unless `labels` say more; its
    /// typed input goes to `<dir>/it-<name>/input.<pid>.log`. Its address and folder.
    fn client(&self, client: &str, name: &str, labels: Value) -> Fake {
        let it = self.dir.join(format!("it-{name}"));
        std::fs::create_dir(&it).unwrap();
        let mut all = json!({"mux.managed": "1"});
        for (k, v) in labels.as_object().unwrap() {
            all[k] = v.clone();
        }
        let r = self
            .call(
                "terminal.run",
                json!({"argv": [self.dir.join("bin").join(client)], "labels": all, "cwd": self.dir,
                    "env": {"MUX_IT_DIR": it}, "no_parent": true, "outlive_parent": true, "no_notify": true}),
            )
            .unwrap();
        let address = r["address"].as_str().unwrap().to_string();
        let pid = wait("the fake client's start", || {
            std::fs::read_dir(&it).ok()?.flatten().find_map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.strip_prefix("client.")?
                    .strip_suffix(".json")?
                    .parse::<u32>()
                    .ok()
            })
        });
        Fake { address, it, pid }
    }

    /// Records a change to this core's goals, then starts its keeper as `goal` does.
    fn goal(
        &self,
        core_id: &str,
        change: impl FnOnce(&mut mux_agent::goals::Goals),
    ) -> &'static str {
        let ctx = self.ctx();
        mux_agent::agents::team_state::goals(&ctx, core_id, |g| {
            change(g);
            Ok::<_, &str>(())
        })
        .unwrap()
        .unwrap();
        mux_agent::goals::verb::start_keeper(&ctx, core_id)
    }

    /// The keeper processes of `core_id` running now.
    fn keepers(&self, core_id: &str) -> Vec<u32> {
        mux_agent::proc::host()
            .table()
            .unwrap_or_default()
            .into_iter()
            .filter(|r| {
                let argv = r.argv.clone().unwrap_or_default();
                argv.iter().any(|a| a == "goal-keeper") && argv.iter().any(|a| a == core_id)
            })
            .map(|r| r.pid)
            .collect()
    }

    /// The lock files this core's keeper and goals record made in the per-user lock root (mux-agent never removes
    /// one; only these two keys, named for this fixture's own core id, are touched).
    fn remove_locks(core_id: &str) {
        let Some(root) = lock_root() else { return };
        for key in [
            mux_agent::goals::keeper_spec::lock_key(core_id),
            format!("goals-{core_id}"),
        ] {
            let _ = std::fs::remove_file(mux_agent::state::lock::lock_path(&root, &key));
        }
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.stop();
        if let Some(id) = self.id.take() {
            Core::remove_locks(&id);
        }
        let left = self.processes();
        if left.is_empty() {
            let _ = std::fs::remove_dir_all(&self.dir);
        } else {
            // Kept for evidence; the leftover check names the folder.
            eprintln!("processes still name {}: {left:?}", self.dir.display());
        }
    }
}

struct Fake {
    address: String,
    it: PathBuf,
    pid: u32,
}

impl Fake {
    /// Every line typed into the client so far.
    fn input(&self) -> Vec<String> {
        std::fs::read_to_string(self.it.join(format!("input.{}.log", self.pid)))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    /// The client reports `state` (OSC 7501), as Claude Code does.
    fn say(&self, state: &str) {
        let line = format!("@say\t\x1b]7501;state={state}:app=claude\x1b\\\n");
        let tmp = self.it.join("cmd.tmp");
        std::fs::write(&tmp, line).unwrap();
        std::fs::rename(&tmp, self.it.join(format!("cmd.{}", self.pid))).unwrap();
        wait("the client to take its command", || {
            (!self.it.join(format!("cmd.{}", self.pid)).exists()).then_some(())
        });
    }

    fn wait_input(&self, lines: &[&str]) {
        wait(&format!("{lines:?} typed into {}", self.address), || {
            (self.input() == lines).then_some(())
        });
    }
}

fn is_socket(p: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_socket())
}

fn wait<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + WAIT;
    loop {
        if let Some(v) = ready() {
            return v;
        }
        assert!(Instant::now() < end, "no {what} within {WAIT:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `<passwd home>/.local/state/mux-agents/locks`, resolved: the per-user lock root whatever HOME is.
fn lock_root() -> Option<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: an all-zero passwd is a valid out value; getpwuid_r fills it from `buf`.
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    // SAFETY: `pwd`, `buf` (with its length) and `found` are valid for the call.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut found,
        )
    };
    if rc != 0 || found.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: pw_dir points at a NUL-terminated string inside `buf`, still live.
    let home = unsafe { CStr::from_ptr(pwd.pw_dir) };
    let home = std::fs::canonicalize(std::ffi::OsStr::from_bytes(home.to_bytes())).ok()?;
    Some(home.join(".local/state/mux-agents/locks"))
}

/// The hc binary `path` names, as the product finds it; a run without one fails loudly, never skips.
fn installed_hc(path: &str) -> PathBuf {
    mux_agent::hc::INSTALL_NAMES
        .iter()
        .find_map(|name| mux_agent::mux::find_on_path(name, path))
        .expect("live tests require hc (or herdr-core) on PATH")
}

// CI installs the binary as `herdr-core` only (its bundle has no `hc`): the fixture finds it under either install name,
// in the product's order.
#[test]
fn the_fixture_finds_hc_under_either_install_name() {
    use std::os::unix::fs::PermissionsExt;
    let dir = PathBuf::from("/tmp").join(format!("mxk-{}", mux_agent::util::hex_id().unwrap()));
    std::fs::create_dir(&dir).unwrap();
    let only = dir.join("herdr-core");
    std::fs::write(&only, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&only, std::fs::Permissions::from_mode(0o755)).unwrap();
    let found = std::panic::catch_unwind(|| installed_hc(&dir.to_string_lossy()));
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(found.ok(), Some(only));
}

fn canonical(id: &str) -> String {
    mux_agent::agents::team_state::canonical_core_id(id).unwrap()
}

// `goal -List` on a stopped private core is refused and leaves it stopped: no socket appears and no new core process
// names the private runtime folder, before and after.
#[test]
fn a_list_on_a_stopped_core_leaves_it_stopped() {
    let mut core = Core::new();
    core.start();
    core.stop();
    assert!(!is_socket(&core.socket()), "the core did not stop");
    let before = core.processes();
    assert!(before.is_empty(), "{before:?}");
    let out = spawn::captured_env(
        Path::new(env!("CARGO_BIN_EXE_mux-agent")),
        &["goal", "-List"],
        CALL,
        &core.env,
    )
    .unwrap();
    assert_eq!(out.code, 1, "{out:?}");
    assert!(out.stdout.contains("not running"), "{out:?}");
    // Long enough for a core a call started to bind its socket.
    std::thread::sleep(Duration::from_secs(3));
    assert!(!is_socket(&core.socket()), "a list started a core");
    assert_eq!(core.processes(), before, "a list started a process");
    assert!(
        !core
            .dir
            .join("run")
            .join("herdr-core")
            .read_dir()
            .is_ok_and(|mut d| d.any(|e| e.is_ok_and(|e| is_socket(&e.path())))),
        "a socket appeared in the private runtime folder"
    );
}

// A goal set on a running Claude Code agent reaches it as `/goal <text>` exactly once; a replace and a clear arrive in
// order; a second keeper of the core exits at once; after the clear the keeper ends and nothing of it is left.
#[test]
fn a_goal_reaches_claude_once_then_a_replace_and_a_clear_in_order_and_the_keeper_ends() {
    let mut core = Core::new();
    let id = canonical(&core.start());
    let fake = core.client("claude", "c1", json!({}));
    // Mid-session: the client has run a while before its goal is set.
    std::thread::sleep(Duration::from_secs(1));
    let set = Instant::now();
    let a = fake.address.clone();
    assert_eq!(
        core.goal(&id, |g| {
            g.set(Some(&a), "ship the parser", 1).unwrap();
        }),
        "started"
    );
    fake.wait_input(&["/goal ship the parser"]);
    eprintln!("delivered {:?} after the set", set.elapsed());
    assert!(
        set.elapsed() < Duration::from_secs(15),
        "{:?}",
        set.elapsed()
    );
    // A second keeper of the same core takes no lock and exits at once.
    let out = mux_agent::spawn::captured_env(
        Path::new(env!("CARGO_BIN_EXE_mux-agent")),
        &["goal-keeper", &id],
        CALL,
        &core.env,
    )
    .unwrap();
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(core.keepers(&id).len(), 1, "one keeper");
    // Nothing is given twice.
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(fake.input(), ["/goal ship the parser"]);
    // Replace, then clear: in order, each once.
    core.goal(&id, |g| {
        g.set(Some(&a), "ship it now", 2).unwrap();
    });
    fake.wait_input(&["/goal ship the parser", "/goal ship it now"]);
    core.goal(&id, |g| {
        g.clear(Some(&a));
    });
    fake.wait_input(&["/goal ship the parser", "/goal ship it now", "/goal clear"]);
    // The keeper ends: its process and its terminal are gone (it runs with `rm`).
    wait("the keeper's end", || {
        core.keepers(&id).is_empty().then_some(())
    });
    let list = core.call("terminal.list", json!({"all": true})).unwrap();
    let names: Vec<_> = list["terminals"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str().map(String::from))
        .collect();
    assert!(
        !names.iter().any(|n| n.starts_with("goal-keeper-")),
        "{names:?}"
    );
    let record = mux_agent::agents::team_state::goals_read(&core.ctx(), &id).unwrap();
    assert!(
        record.is_empty() && record.delivery.is_empty(),
        "{record:?}"
    );
    core.stop();
}

// A session goal reaches every managed member of its core, one started later included; a Copilot member gets it as a
// plain message; a kept shell gets nothing; a member of another core gets nothing.
#[test]
fn a_session_goal_reaches_its_cores_members_and_a_later_one_and_no_one_else() {
    let mut core = Core::new();
    let id = canonical(&core.start());
    let mut other = Core::new();
    let other_id = canonical(&other.start());
    let one = core.client("claude", "one", json!({}));
    let two = core.client("claude", "two", json!({}));
    let pilot = core.client("copilot", "pilot", json!({}));
    let kept = core.client("claude", "kept", json!({"mux.kept": "k:$3"}));
    let elsewhere = other.client("claude", "elsewhere", json!({}));
    core.goal(&id, |g| {
        g.set(None, "keep the tests green", 1).unwrap();
    });
    one.wait_input(&["/goal keep the tests green"]);
    two.wait_input(&["/goal keep the tests green"]);
    pilot.wait_input(&["Your goal: keep the tests green"]);
    let later = core.client("claude", "later", json!({}));
    later.wait_input(&["/goal keep the tests green"]);
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        kept.input().is_empty(),
        "a kept shell got {:?}",
        kept.input()
    );
    assert!(
        elsewhere.input().is_empty(),
        "another core's member got {:?}",
        elsewhere.input()
    );
    assert!(
        other.keepers(&other_id).is_empty(),
        "the other core got a keeper"
    );
    for f in [&one, &two, &later] {
        assert_eq!(f.input(), ["/goal keep the tests green"], "{}", f.address);
    }
    // Ended: the clear reaches the Claude Code members; Copilot has nothing to clear.
    core.goal(&id, |g| {
        g.clear(None);
    });
    for f in [&one, &two, &later] {
        f.wait_input(&["/goal keep the tests green", "/goal clear"]);
    }
    wait("the keeper's end", || {
        core.keepers(&id).is_empty().then_some(())
    });
    assert_eq!(pilot.input(), ["Your goal: keep the tests green"]);
    core.stop();
    other.stop();
}

// An idle agent with a goal gets one nudge per idle period (the idle time is 2 s here), and none while it is blocked.
#[test]
fn one_nudge_per_idle_period_and_none_while_blocked() {
    let mut core = Core::new();
    let id = canonical(&core.start());
    let fake = core.client("claude", "idle", json!({}));
    let a = fake.address.clone();
    core.goal(&id, |g| {
        g.set(Some(&a), "ship it", 1).unwrap();
    });
    fake.wait_input(&["/goal ship it"]);
    let nudge = "Continue toward your goal: ship it";
    fake.say("working");
    fake.say("idle");
    fake.wait_input(&["/goal ship it", nudge]);
    // The same idle period: no second nudge, well past the idle time.
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(fake.input(), ["/goal ship it", nudge]);
    // A new idle period: one more.
    fake.say("working");
    fake.say("idle");
    fake.wait_input(&["/goal ship it", nudge, nudge]);
    // Blocked: none, however long.
    fake.say("blocked");
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(fake.input(), ["/goal ship it", nudge, nudge]);
    core.goal(&id, |g| {
        g.clear(Some(&a));
    });
    core.stop();
}

// With its core stopped, a keeper starts nothing (no socket, no core process naming the private runtime folder) and
// ends after the grace.
#[test]
fn with_its_core_stopped_a_keeper_starts_nothing_and_ends_after_the_grace() {
    let mut core = Core::new();
    let id = canonical(&core.start());
    // Recorded only: no keeper runs in the core, so the one run below is the only one and holds the lock.
    mux_agent::agents::team_state::goals(&core.ctx(), &id, |g| g.set(Some("t99"), "ship it", 1))
        .unwrap()
        .unwrap();
    core.stop();
    assert!(!is_socket(&core.socket()));
    assert!(core.processes().is_empty(), "{:?}", core.processes());
    // A keeper of the stopped core, run directly: it waits, starting nothing, then ends.
    let mut keeper = std::process::Command::new(env!("CARGO_BIN_EXE_mux-agent"));
    keeper
        .env_clear()
        .envs(core.env.iter().cloned())
        .args(["goal-keeper", &id])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let started = Instant::now();
    let mut child = keeper.spawn().unwrap();
    // Still waiting well inside the grace (30 s): a lower bound only, so a slow runner cannot break it.
    std::thread::sleep(Duration::from_secs(10));
    assert!(
        child.try_wait().unwrap().is_none(),
        "the keeper ended before the grace"
    );
    assert!(!is_socket(&core.socket()), "the keeper started a core");
    let end = Instant::now() + Duration::from_secs(120);
    let code = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the keeper did not end within 120 s of its core's stop");
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(code.success(), "{code:?}");
    assert!(
        started.elapsed() >= Duration::from_secs(25),
        "{:?}",
        started.elapsed()
    );
    assert!(!is_socket(&core.socket()), "a core started");
    let left: Vec<_> = core
        .processes()
        .into_iter()
        .filter(|(pid, _)| *pid != child.id())
        .collect();
    assert!(left.is_empty(), "{left:?}");
}
