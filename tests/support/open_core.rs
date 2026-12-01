//! The hc cores `mux-agent open` starts in a live test (slice 3a), adopted and stopped only here.
//!
//! `open` registers each new workspace with its own `sw-<8 hex>` core and starts it. In a live test it runs with the
//! test's private HOME and XDG folders, every `HC_*` unset by name and no `HC_SOCKET`, so the core's socket can only
//! land inside the test's private folder. This fixture adopts such a core only with proof, read right after `open`
//! returns: one `hc server start --json` with the same private environment and that `HC_SESSION` must report an uptime
//! under 10 s, and the core's socket (`$XDG_RUNTIME_DIR/herdr-core/<core>.sock`) must be a socket whose real path is
//! inside the folder. Then its pid and start are recorded. A failed proof stops nothing, keeps the folder and fails,
//! naming the pid, the socket and the folder.
//!
//! Only `stop_all` stops a core, and only a recorded one: its `server status` must still name the recorded pid, and
//! that pid must still have the recorded start; then `server stop`. A recorded process whose core no longer answers is
//! ended by its (pid, start) alone. Every holder of an adopted core's socket is ended the same way. Anything that
//! cannot be proven or ended keeps the folder (`core-stop-failed`) and is reported. The caller kills the multiplexer
//! server first, so no board is left to start a core again.
#![allow(dead_code)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

/// How young a core must be to be adopted: the product's own `check_fresh` bound.
const FRESH_MS: u64 = 10_000;
/// The bound of one hc call, and of a stopped core's exit.
const CALL: Duration = Duration::from_secs(30);
const GONE: Duration = Duration::from_secs(10);

struct Adopted {
    core: String,
    pid: u32,
    start: i64,
    socket: PathBuf,
}

pub struct OpenCores {
    hc: PathBuf,
    dir: PathBuf,
    env: Vec<(OsString, OsString)>,
    adopted: Vec<Adopted>,
    failures: Vec<String>,
}

impl OpenCores {
    /// For the test folder `dir` (canonical), with `base` the private environment the test's server runs with: every
    /// `HC_*` of it is dropped, so only the `HC_SESSION` of a core this fixture names is ever set.
    pub fn new(hc: PathBuf, dir: &Path, base: &[(&'static str, OsString)]) -> OpenCores {
        let env = base
            .iter()
            .filter(|(k, _)| !k.starts_with("HC_"))
            .map(|(k, v)| (OsString::from(k), v.clone()))
            .collect();
        OpenCores {
            hc,
            dir: dir.to_path_buf(),
            env,
            adopted: Vec::new(),
            failures: Vec::new(),
        }
    }

    fn var(&self, name: &str) -> Option<PathBuf> {
        self.env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| PathBuf::from(v))
    }

    /// Where `core`'s socket must be: `$XDG_RUNTIME_DIR/herdr-core/<core>.sock` of the private environment.
    fn socket_of(&self, core: &str) -> PathBuf {
        self.var("XDG_RUNTIME_DIR")
            .expect("the private environment names XDG_RUNTIME_DIR")
            .join("herdr-core")
            .join(format!("{core}.sock"))
    }

    /// One hc call for `core` with exactly the private environment and its `HC_SESSION`: its stdout, or why not. The
    /// output goes to files, so a core the call starts never holds a pipe of this test.
    fn run(&self, core: &str, args: &[&str]) -> Result<String, String> {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let (out, err) = (
            self.dir.join(format!("open-core-{n}.out")),
            self.dir.join(format!("open-core-{n}.err")),
        );
        let mut command = std::process::Command::new(&self.hc);
        command
            .env_clear()
            .envs(self.env.iter().cloned())
            .env("HC_SESSION", core)
            .args(args)
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&out).map_err(|e| e.to_string())?)
            .stderr(std::fs::File::create(&err).map_err(|e| e.to_string())?);
        let mut child = crate::bounded::start(&mut command).map_err(|e| e.to_string())?;
        let end = Instant::now() + CALL;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
                _ => {
                    // This hc client only, never the core it reached.
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("hc {args:?} did not finish within {CALL:?}"));
                }
            }
        };
        let text = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
        if !status.success() {
            return Err(format!("hc {args:?}: {status}: {}", text(&err)));
        }
        Ok(text(&out))
    }

    /// Whether `core` is one this fixture adopted.
    pub fn has(&self, core: &str) -> bool {
        self.adopted.iter().any(|a| a.core == core)
    }

    /// The pid recorded for an adopted core.
    pub fn pid(&self, core: &str) -> Option<u32> {
        self.adopted.iter().find(|a| a.core == core).map(|a| a.pid)
    }

    /// The core `server status` names for `core` now (its pid), or None when it does not answer.
    pub fn status_pid(&self, core: &str) -> Option<u32> {
        let out = self.run(core, &["server", "status", "--json"]).ok()?;
        let v: Value = serde_json::from_str(out.trim()).ok()?;
        v["pid"].as_u64().map(|p| p as u32)
    }

    /// Adopts, with its proof, every session registered under `root` whose core this fixture has not adopted yet.
    /// Called right after each `open` returns, whatever it answered. Panics on a failed proof (after keeping the
    /// folder), unless the thread is already unwinding.
    pub fn adopt_new(&mut self, root: &Path) {
        let registered = mux_agent::session::list(root).unwrap_or_default();
        for core in registered.iter().filter_map(|s| s.core.clone()) {
            if self.has(&core) {
                continue;
            }
            if let Err(why) = self.adopt(&core) {
                self.keep(&why);
                if !std::thread::panicking() {
                    panic!("{why}");
                }
            }
        }
    }

    fn adopt(&mut self, core: &str) -> Result<(), String> {
        if !mux_agent::session::is_core_name(core) {
            return Err(format!("{core:?} is not a session core; nothing adopted"));
        }
        let socket = self.socket_of(core);
        let folder = self.dir.display().to_string();
        let started = self.run(core, &["server", "start", "--json"]);
        let v: Value = started
            .as_deref()
            .ok()
            .and_then(|o| serde_json::from_str(o.trim()).ok())
            .unwrap_or(Value::Null);
        let uptime = v["uptime_ms"].as_u64();
        let pid = v["pid"].as_u64().map(|p| p as u32);
        let inside = {
            use std::os::unix::fs::FileTypeExt;
            let is_socket =
                std::fs::symlink_metadata(&socket).is_ok_and(|m| m.file_type().is_socket());
            let real = std::fs::canonicalize(&socket).ok();
            let dir = std::fs::canonicalize(&self.dir).ok();
            is_socket && matches!((real, dir), (Some(r), Some(d)) if r.starts_with(&d))
        };
        let start = pid.and_then(|p| mux_agent::proc::host().open(p).map(|o| o.start));
        match (uptime, pid, start) {
            (Some(up), Some(pid), Some(start)) if up < FRESH_MS && inside => {
                self.adopted.push(Adopted {
                    core: core.to_string(),
                    pid,
                    start,
                    socket,
                });
                Ok(())
            }
            _ => Err(format!(
                "core {core} not proven this test's: pid {pid:?}, uptime {uptime:?} ms, socket {} (inside the \
                 folder: {inside}), folder {folder}; nothing was stopped and the folder is kept ({started:?})",
                socket.display()
            )),
        }
    }

    /// An hc call on an adopted core (to start agents on it); refused for any other.
    pub fn hc(&self, core: &str, args: &[&str]) -> Result<String, String> {
        if !self.has(core) {
            return Err(format!("{core} is not an adopted core"));
        }
        self.run(core, args)
    }

    /// Keeps the folder for evidence: `Dir` removes nothing while `core-stop-failed` is there.
    fn keep(&mut self, why: &str) {
        self.failures.push(why.to_string());
        let _ = std::fs::write(self.dir.join("core-stop-failed"), self.failures.join("\n"));
        eprintln!("{why}");
    }

    /// Stops every adopted core (proven again first) and ends every holder of its socket. Once only.
    pub fn stop_all(&mut self) {
        let host = mux_agent::proc::host();
        let same = |pid: u32, start: i64| host.open(pid).is_some_and(|o| o.start == start);
        for a in std::mem::take(&mut self.adopted) {
            let answers = self.status_pid(&a.core);
            if answers == Some(a.pid) && same(a.pid, a.start) {
                let _ = self.run(&a.core, &["server", "stop", "--json"]);
            } else if answers.is_some() {
                self.keep(&format!(
                    "core {} answers with pid {answers:?}, not the recorded {}: not stopped",
                    a.core, a.pid
                ));
                continue;
            }
            // Still the recorded process after the stop (or its core no longer answers): ended by its (pid, start).
            if same(a.pid, a.start)
                && let Some(opened) = host.open(a.pid).filter(|o| o.start == a.start)
            {
                let end = Instant::now() + GONE;
                while same(a.pid, a.start) && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(50));
                }
                if same(a.pid, a.start) {
                    host.kill(opened);
                }
            }
            // The holders of this core's socket (its terminals), each by its pid and start.
            let marks = vec![crate::support::private_core::holder_mark(
                &a.socket.to_string_lossy(),
            )];
            let mut left = Vec::new();
            if let Ok(table) = host.table() {
                left = crate::support::private_core::leftovers(&table, &marks);
                for &(pid, start) in &left {
                    if let Some(opened) = host.open(pid).filter(|o| Some(o.start) == start) {
                        host.kill(opened);
                    }
                }
            }
            let end = Instant::now() + GONE;
            let alive =
                |&(pid, start): &(u32, Option<i64>)| host.open(pid).map(|o| o.start) == start;
            while (left.iter().any(alive) || same(a.pid, a.start)) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(50));
            }
            let still: Vec<_> = left.iter().filter(|p| alive(p)).collect();
            if same(a.pid, a.start) || !still.is_empty() {
                self.keep(&format!(
                    "core {} (pid {}) or its holders {still:?} still run",
                    a.core, a.pid
                ));
            }
        }
        if !self.failures.is_empty() && !std::thread::panicking() {
            panic!("open cores: {}", self.failures.join("; "));
        }
    }
}

/// Every `herdr-core hold --socket <path>` process in `table` whose socket is inside `dir` (as given, or under its real
/// path: macOS `/tmp` is `/private/tmp`), as `pid command`: what a test leaves running there, whichever of its cores
/// started it.
pub fn holders_under(table: &[mux_agent::proc::Row], dir: &Path) -> Vec<String> {
    let mut forms = vec![dir.to_path_buf()];
    if let Ok(real) = std::fs::canonicalize(dir) {
        forms.push(real);
    }
    // macOS: `/tmp` is a link to `/private/tmp`, so a socket may be named under either.
    let snapshot = forms.clone();
    for f in snapshot {
        if let Ok(rest) = f.strip_prefix("/private/tmp") {
            forms.push(Path::new("/tmp").join(rest));
        } else if let Ok(rest) = f.strip_prefix("/tmp") {
            forms.push(Path::new("/private/tmp").join(rest));
        }
    }
    let inside = |socket: &str| forms.iter().any(|f| Path::new(socket).starts_with(f));
    table
        .iter()
        .filter(|r| {
            r.argv.as_deref().is_some_and(|argv| {
                argv.windows(3)
                    .any(|w| w[0] == "hold" && w[1] == "--socket" && inside(&w[2]))
            })
        })
        .map(|r| {
            format!(
                "{} {}",
                r.pid,
                r.argv.as_deref().unwrap_or_default().join(" ")
            )
        })
        .collect()
}

impl Drop for OpenCores {
    fn drop(&mut self) {
        self.stop_all();
    }
}

// The scan the open tests' guard runs when a test ends: a holder whose socket is inside the test's folder, by its given
// or its real path, is named; a holder of another folder (one whose name only starts the same) and a process that
// names the folder without holding are not.
#[test]
fn holders_under_names_only_the_holders_inside_the_folder() {
    let row = |pid: u32, argv: &[&str]| mux_agent::proc::Row {
        pid,
        ppid: 1,
        start: Some(1),
        path: None,
        argv: Some(argv.iter().map(|a| a.to_string()).collect()),
        image: None,
    };
    let table = [
        row(
            10,
            &[
                "/x/herdr-core",
                "hold",
                "--socket",
                "/private/tmp/mxit-1-1/h.holder.a.sock",
            ],
        ),
        row(
            11,
            &[
                "/x/herdr-core",
                "hold",
                "--socket",
                "/tmp/mxit-1-1/run/herdr-core/sw-0123abcd.holder.b.sock",
            ],
        ),
        row(
            12,
            &[
                "/x/herdr-core",
                "hold",
                "--socket",
                "/private/tmp/mxit-1-10/h.holder.c.sock",
            ],
        ),
        row(
            13,
            &["/bin/sh", "-c", "ls /private/tmp/mxit-1-1/h.holder.a.sock"],
        ),
        row(14, &["/x/herdr-core", "hold", "--socket"]),
    ];
    let named = holders_under(&table, Path::new("/private/tmp/mxit-1-1"));
    assert_eq!(named.len(), 2, "{named:?}");
    assert!(
        named[0].starts_with("10 ") && named[1].starts_with("11 "),
        "{named:?}"
    );
}
