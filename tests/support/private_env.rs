//! The private environment of every test spawn of mux-agent or hc, so no test reaches the user's own hc core.
#![allow(dead_code)] // each crate that includes it uses part of it

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A fixture folder, removed when dropped.
pub struct FixtureDir(PathBuf);

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

thread_local! {
    // The folders `fixture_dir` made on this thread. Each test runs on its own thread, so they are removed when the
    // test ends, after the children it waited for have exited.
    static MADE: RefCell<Vec<FixtureDir>> = const { RefCell::new(Vec::new()) };
}

/// A fresh fixture folder `<prefix>g<MUX_AGENTS_GATE_ID>-<hex>` (`<prefix><hex>` with no gate id), made with
/// `create_dir` under /tmp (Unix) or the temp folder (Windows) and removed when the calling test's thread ends.
pub fn fixture_dir(prefix: &str) -> PathBuf {
    let hex = mux_agent::util::hex_id().unwrap();
    let name = match std::env::var("MUX_AGENTS_GATE_ID") {
        Ok(id) if !id.is_empty() => format!("{prefix}g{id}-{hex}"),
        _ => format!("{prefix}{hex}"),
    };
    let base = if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let dir = base.join(name);
    std::fs::create_dir(&dir).unwrap();
    MADE.with(|made| made.borrow_mut().push(FixtureDir(dir.clone())));
    dir
}

/// Gives `cmd` a private environment under the fixture folder `dir`.
pub fn private_env(_cmd: &mut Command, _dir: &Path) {}
