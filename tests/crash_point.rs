//! Crash exits (launch-1's crash model). The library that ships never exits on MUX_AGENTS_CRASH (A3b); a
//! `test-panic` build stops only when MUX_AGENTS_CRASH names the step (A3c, PM call 8). Children run the steps, so
//! this process keeps its own environment. A `live` build exits on purpose too (b-call 39), so this file checks the
//! builds without it.
#![cfg(not(feature = "live"))]

use std::process::Command;

// a3c call 48: the one bounded runner (o2 call 14). Its `output` drains both pipes with a deadline even after the
// child exits, so a descendant holding them cannot stretch the bound.
#[path = "support/bounded.rs"]
mod bounded;

/// Runs `c` with its output captured through `bounded::output`; past `bounded::LIMIT` it is killed and this fails.
fn output_within(mut c: Command) -> std::process::Output {
    bounded::output(&mut c, bounded::LIMIT)
        .unwrap_or_else(|e| panic!("the crash child did not finish within its bound: {e}"))
}

#[cfg(not(feature = "test-panic"))]
#[test]
fn the_library_never_exits_on_a_crash_variable() {
    if std::env::var_os("MUX_AGENTS_CRASH_CHILD").is_some() {
        mux_agent::state::evidence::crash_point("pending");
        println!("CRASH-POINT-RETURNED");
        return;
    }
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args([
        "--exact",
        "the_library_never_exits_on_a_crash_variable",
        "--nocapture",
        "--test-threads=1",
    ])
    .env("MUX_AGENTS_CRASH_CHILD", "1")
    .env("MUX_AGENTS_CRASH", "pending");
    let out = output_within(c);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("CRASH-POINT-RETURNED"),
        "the child returned"
    );
}

#[cfg(feature = "test-panic")]
const STEPS: [&str; 8] = [
    "allocated",
    "pending",
    "spec",
    "launch",
    "run",
    "address",
    "commit",
    "promote",
];

/// The child: passes every step, printing each, unless MUX_AGENTS_CRASH stops it.
#[cfg(feature = "test-panic")]
#[test]
#[ignore = "run by crash_point_runs_only_when_named"]
fn child_passes_every_step() {
    if std::env::var_os("MUX_AGENTS_CRASH_CHILD").is_none() {
        return;
    }
    for step in STEPS {
        mux_agent::state::evidence::crash_point(step);
        println!("passed {step}");
    }
}

#[cfg(feature = "test-panic")]
fn child(crash: Option<&str>) -> (i32, String) {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args([
        "child_passes_every_step",
        "--exact",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
    ]);
    c.env("MUX_AGENTS_CRASH_CHILD", "1")
        .env_remove("MUX_AGENTS_CRASH");
    if let Some(step) = crash {
        c.env("MUX_AGENTS_CRASH", step);
    }
    let out = output_within(c);
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

// PM call 8 (4to6 item 6): in a test-panic build only a named step stops the process; with the variable removed, or
// naming another step, every step passes.
#[cfg(feature = "test-panic")]
#[test]
fn crash_point_runs_only_when_named() {
    let (code, out) = child(None);
    assert_eq!(code, 0, "no variable: {out}");
    assert!(
        STEPS.iter().all(|s| out.contains(&format!("passed {s}"))),
        "no variable: every step passes: {out}"
    );
    let (code, out) = child(Some("run"));
    assert!(
        out.contains("passed launch") && !out.contains("passed run"),
        "named: stops at run: {out}"
    );
    assert_eq!(code, 86, "named: {out}");
    let (code, out) = child(Some("nowhere"));
    assert_eq!(code, 0, "another name: {out}");
    assert!(
        out.contains("passed promote"),
        "another name: every step passes: {out}"
    );
}

// A featureless test binary (this one: CI runs it without features) is a test build: it carries the marker, so its
// locks take only a private root and refuse without one, never the account's real root.
#[cfg(not(feature = "test-panic"))]
#[test]
fn a_featureless_test_binary_carries_the_test_build_marker() {
    assert!(std::hint::black_box(mux_agent::state::lock::TEST_BUILD));
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args([
        "--exact",
        "release_root_child",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
    ])
    .env("MUX_AGENTS_RELEASE_ROOT_CHILD", "root_of")
    .env_remove(mux_agent::state::lock::TEST_LOCKS);
    let out = output_within(c);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("\nROOT refused 1 state\n"), "{text}");
}

/// No hc at all: resolving a lock root runs none.
#[cfg(not(feature = "test-panic"))]
struct NoHc;

#[cfg(not(feature = "test-panic"))]
impl mux_agent::hc::Hc for NoHc {
    fn find(&self, _: &str, _: &str) -> Option<std::path::PathBuf> {
        None
    }
    fn captured(
        &self,
        _: &std::path::Path,
        _: &[&str],
        _: std::time::Duration,
    ) -> mux_agent::error::Res<mux_agent::spawn::Out> {
        Err(mux_agent::error::Refusal::internal("no hc here"))
    }
}

/// The child of the release-root tests: prints what `MUX_AGENTS_RELEASE_ROOT_CHILD` names under this process's own
/// environment, which the parent varies. Resolving a root only reads.
#[cfg(not(feature = "test-panic"))]
#[test]
#[ignore = "the child the release-root tests start"]
fn release_root_child() {
    let Some(what) = std::env::var_os("MUX_AGENTS_RELEASE_ROOT_CHILD") else {
        return;
    };
    let got = match what.to_str() {
        Some("admission_root") => mux_agent::state::lock::admission_root(),
        _ => {
            let ctx = mux_agent::ctx::Ctx {
                env: mux_agent::ctx::Env::from_os(std::env::vars_os()),
                pid: std::process::id(),
                cwd: std::env::temp_dir(),
                home: std::env::temp_dir(),
                state_root: std::env::temp_dir(),
                exe: std::env::current_exe().unwrap(),
                os: mux_agent::proc::host(),
                mux: std::cell::RefCell::new(None),
                member_mux: std::cell::RefCell::new(mux_agent::mux::MemberMux::Caller),
                hc: Box::new(NoHc),
                clock: Box::new(mux_agent::ctx::SystemClock),
                admitted: false,
                tty: false,
            };
            mux_agent::state::lock::root_of(&ctx)
        }
    };
    match got {
        Ok(root) => println!("\nROOT {}", root.display()),
        Err(e) => println!("\nROOT refused {} {}", e.code, e.check),
    }
}

// The release build's root (`admission_root`, what root_of takes when the build is not a test build) follows no
// variable of the process: a child resolving it under conflicting HOME, XDG_STATE_HOME, MUX_AGENTS_STATE and
// MUX_AGENTS_TEST_LOCKS (each a decoy folder) prints the same root as a child with none of them, none under a decoy,
// and nothing is written to a decoy.
#[cfg(not(feature = "test-panic"))]
#[test]
fn the_release_lock_root_follows_no_variable() {
    let base = std::env::temp_dir().join(mux_agent::util::fixture_name("mxr-"));
    std::fs::create_dir(&base).unwrap();
    let base = std::fs::canonicalize(&base).unwrap();
    let decoys: Vec<std::path::PathBuf> = ["home", "xdg", "state", "locks"]
        .iter()
        .map(|d| base.join(d))
        .collect();
    for d in &decoys {
        std::fs::create_dir(d).unwrap();
    }
    let child = |vars: &[(&str, &std::path::Path)]| {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args([
            "--exact",
            "release_root_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("MUX_AGENTS_RELEASE_ROOT_CHILD", "admission_root");
        for name in [
            "HOME",
            "XDG_STATE_HOME",
            "MUX_AGENTS_STATE",
            mux_agent::state::lock::TEST_LOCKS,
        ] {
            c.env_remove(name);
        }
        c.envs(vars.iter().map(|(k, v)| (*k, *v)));
        let out = output_within(c);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.lines()
            .find_map(|l| l.strip_prefix("ROOT ").map(str::to_owned))
            .unwrap_or_else(|| panic!("no root: {text}"))
    };
    let conflicting = child(&[
        ("HOME", &decoys[0]),
        ("XDG_STATE_HOME", &decoys[1]),
        ("MUX_AGENTS_STATE", &decoys[2]),
        (mux_agent::state::lock::TEST_LOCKS, &decoys[3]),
    ]);
    let plain = child(&[]);
    let empty = decoys
        .iter()
        .all(|d| std::fs::read_dir(d).unwrap().next().is_none());
    let _ = std::fs::remove_dir_all(&base);
    assert_eq!(conflicting, plain);
    assert!(
        !conflicting.contains(base.to_str().unwrap()),
        "{conflicting} follows a decoy"
    );
    assert!(empty, "resolving the release root wrote under a decoy");
}
