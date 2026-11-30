//! The teardown authority's own tests: its maker, `Spawned`, and every rule of a release, with fakes.
#[path = "support/bounded.rs"]
mod bounded;
#[path = "support/spawned.rs"]
mod spawned;
#[path = "support/teardown.rs"]
mod teardown;

use std::path::{Path, PathBuf};
use teardown::{Root, root_name};

fn base() -> PathBuf {
    std::env::temp_dir()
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
    let first = Root::make_in(&base(), "mxt-", || hex.clone()).unwrap();
    std::fs::write(first.path().join("evidence"), "x").unwrap();
    let again = Root::make_in(&base(), "mxt-", || hex.clone());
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
            .args(["--edition", "2024", "--crate-type", "lib", "--emit", "metadata", "-o"])
            .arg(dir.join("sample.rmeta"))
            .arg(&sample),
        bounded::LIMIT,
    )
    .expect("rustc runs");
    (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
}

// A reaped child can never be killed: a wait consumes the `Spawned`, so a kill after it does not compile, while a kill
// before it does.
#[test]
fn spawned_cannot_kill_after_a_wait() {
    let dir = Root::make_in(&base(), "mxt-", || mux_agent::util::hex_id().unwrap()).unwrap();
    let (ok, said) = compiles(
        dir.path(),
        "pub fn before(mut s: Spawned) { let _ = s.kill(); let _ = s.wait(); }",
    );
    assert!(ok, "a kill before the wait must compile: {said}");
    let (ok, said) = compiles(
        dir.path(),
        "pub fn after(mut s: Spawned) { let _ = s.wait(); let _ = s.kill(); }",
    );
    assert!(!ok && said.contains("E0382"), "a kill after a wait compiled: {said}");
}
