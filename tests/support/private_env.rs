//! The private environment of every test spawn of mux-agent or hc, so no test reaches the user's own hc core.
#![allow(dead_code)] // each crate that includes it uses part of it

use std::cell::RefCell;
use std::ffi::OsStr;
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
    // The real path (macOS /tmp is a link): the lock walk refuses a root reached through one.
    let dir = resolved(&dir);
    MADE.with(|made| made.borrow_mut().push(FixtureDir(dir.clone())));
    dir
}

/// The lock root a test child takes (`MUX_AGENTS_TEST_LOCKS`): `inherited` when it is absolute (a gate names one root
/// for its whole run), else `<dir>/locks` with `dir` resolved, since the lock walk refuses a root reached through a link
/// (macOS /tmp). `dir` must exist.
pub fn locks_for(inherited: Option<&OsStr>, dir: &Path) -> PathBuf {
    match inherited.map(Path::new).filter(|r| r.is_absolute()) {
        Some(root) => root.to_path_buf(),
        None => resolved(dir).join("locks"),
    }
}

/// `dir` without links on Unix; on Windows as it is (a canonical path there has the `\\?\` prefix).
fn resolved(dir: &Path) -> PathBuf {
    if cfg!(unix) {
        std::fs::canonicalize(dir).unwrap()
    } else {
        dir.to_path_buf()
    }
}

/// `locks_for` with this process's own MUX_AGENTS_TEST_LOCKS.
pub fn test_locks(dir: &Path) -> PathBuf {
    locks_for(
        std::env::var_os(mux_agent::state::lock::TEST_LOCKS).as_deref(),
        dir,
    )
}

/// Variables removed by name besides every HC_*: a multiplexer endpoint, a state root and a Claude job folder.
const REMOVED: [&str; 5] = [
    "TMUX",
    "TMUX_PANE",
    "RMUX",
    "MUX_AGENTS_STATE",
    "CLAUDE_JOB_DIR",
];

/// Gives `cmd` a private environment under the fixture folder `dir`: every HC_* it would inherit or was given is
/// removed by name (any case: Windows names ignore it), and so are `REMOVED`; HOME (on Windows also USERPROFILE,
/// APPDATA and LOCALAPPDATA) and XDG_RUNTIME_DIR are fresh folders under `dir`, HC_SESSION is a random `mt-<hex>`, and
/// MUX_AGENTS_TEST_LOCKS (the only lock root a test build takes) is `test_locks(dir)`. Nothing else is cleared.
pub fn private_env(cmd: &mut Command, dir: &Path) {
    let given: Vec<_> = cmd.get_envs().map(|(k, _)| k.to_owned()).collect();
    for name in std::env::vars_os().map(|(k, _)| k).chain(given) {
        let text = name.to_string_lossy();
        if text.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("HC_")) {
            cmd.env_remove(&name);
        }
    }
    for name in REMOVED {
        cmd.env_remove(name);
    }
    let home = dir.join("home");
    let run = dir.join("run");
    for folder in [&home, &run] {
        std::fs::create_dir_all(folder).unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    cmd.env("HOME", &home).env("XDG_RUNTIME_DIR", &run);
    if cfg!(windows) {
        let roaming = home.join("AppData").join("Roaming");
        let local = home.join("AppData").join("Local");
        for folder in [&roaming, &local] {
            std::fs::create_dir_all(folder).unwrap();
        }
        cmd.env("USERPROFILE", &home)
            .env("APPDATA", roaming)
            .env("LOCALAPPDATA", local);
    }
    cmd.env(
        "HC_SESSION",
        format!("mt-{}", mux_agent::util::hex_id().unwrap()),
    )
    .env(mux_agent::state::lock::TEST_LOCKS, test_locks(dir));
}
