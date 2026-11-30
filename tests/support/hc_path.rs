//! A test that runs hc never reaches the user's: the hc a test's PATH makes the board run is under the test's own
//! private folder, or none resolves. Checked before the test runs anything.

use std::path::{Path, PathBuf};

/// The hc that `path` makes the board run, found by the board's own `mux_agent::hc::locate` with the native finder:
/// the first `hc` on PATH, else the first `herdr-core`, each in an absolute entry (a relative entry is skipped there,
/// so it is skipped here). None or one.
pub fn resolved(path: &str) -> Vec<PathBuf> {
    let ctx = mux_agent::ctx::Ctx {
        env: mux_agent::ctx::Env::from_pairs([("PATH", path)]),
        pid: std::process::id(),
        cwd: std::env::temp_dir(),
        home: std::env::temp_dir(),
        state_root: std::env::temp_dir(),
        exe: std::env::current_exe().unwrap_or_default(),
        os: mux_agent::proc::host(),
        mux: std::cell::RefCell::new(None),
        member_mux: std::cell::RefCell::new(mux_agent::mux::MemberMux::Caller),
        hc: Box::new(mux_agent::hc::NativeHc),
        clock: Box::new(mux_agent::ctx::SystemClock),
        admitted: false,
        tty: false,
    };
    mux_agent::hc::locate(&ctx).into_iter().collect()
}

/// Panics unless the hc `path` makes the board run is under `private`.
pub fn assert_private(path: &str, private: &Path) {
    let private = std::fs::canonicalize(private).unwrap_or_else(|_| private.to_path_buf());
    for hc in resolved(path) {
        let at = std::fs::canonicalize(&hc).unwrap_or(hc.clone());
        assert!(
            at.starts_with(&private),
            "a test's PATH reaches an hc outside its private folder: {} (private: {})",
            hc.display(),
            private.display()
        );
    }
}

#[cfg(unix)]
#[test]
fn an_hc_outside_the_private_folder_is_refused() {
    // A fresh folder of this test's own: made here (refused if it exists), so the removal below never takes another's.
    let base = std::env::temp_dir().join(format!("mxh-{}", mux_agent::util::hex_id().unwrap()));
    std::fs::create_dir(&base).expect("a fresh folder of this test's own");
    let (private, outside) = (base.join("private"), base.join("outside"));
    for d in [&private, &outside] {
        std::fs::create_dir(d).unwrap();
        let hc = d.join("hc");
        std::fs::write(&hc, "#!/bin/sh\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let ok = format!("{}:{}", private.display(), outside.display());
    assert_private(&ok, &private);
    let bad = format!("{}:{}", outside.display(), private.display());
    let refused = std::panic::catch_unwind(|| assert_private(&bad, &private));
    let _ = std::fs::remove_dir_all(&base);
    assert!(
        refused.is_err(),
        "an hc before the private one was let through"
    );
}

// A folder named as the refusal test once named its own (by this process's pid, which an earlier process may have
// had) is not that test's: it is left as it was.
#[cfg(unix)]
#[test]
fn the_refusal_test_removes_only_the_folder_it_made() {
    let theirs = std::env::temp_dir().join(format!("mxh-{}", std::process::id()));
    std::fs::create_dir(&theirs).expect("a fresh folder named by this pid");
    std::fs::write(theirs.join("kept"), "").unwrap();
    an_hc_outside_the_private_folder_is_refused();
    let kept = theirs.join("kept").exists();
    let _ = std::fs::remove_dir_all(&theirs);
    assert!(kept, "the refusal test removed a folder it did not make");
}

// A relative PATH entry is skipped, as the board's own resolver skips it: an hc it reaches from the test's cwd is not
// the hc the board runs, so it neither counts nor is refused. The hc that runs is the private one after it.
#[cfg(unix)]
#[test]
fn a_relative_path_entry_does_not_count() {
    let base = std::env::temp_dir().join(format!("mxh-{}", mux_agent::util::hex_id().unwrap()));
    std::fs::create_dir(&base).expect("a fresh folder of this test's own");
    let (private, outside) = (base.join("private"), base.join("outside"));
    for d in [&private, &outside] {
        std::fs::create_dir(d).unwrap();
        let hc = d.join("hc");
        std::fs::write(&hc, "#!/bin/sh\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // `outside`, reached from the cwd by a relative path: enough `..` to reach the root, then its absolute path.
    let real = std::fs::canonicalize(&outside).unwrap();
    let relative = format!(
        "{}{}",
        "../".repeat(64),
        real.to_string_lossy().trim_start_matches('/')
    );
    assert!(Path::new(&relative).join("hc").is_file(), "{relative}");
    let path = format!("{relative}:{}", private.display());
    let found = std::panic::catch_unwind(|| {
        assert_private(&path, &private);
        resolved(&path)
    });
    let _ = std::fs::remove_dir_all(&base);
    assert_eq!(
        found.expect("a relative entry was counted"),
        [private.join("hc")]
    );
}

// The guard checks the one hc the board runs, found as the board finds it (`mux_agent::hc::locate`): `hc` anywhere on
// PATH before `herdr-core` anywhere on it. A private `hc`, then a `herdr-core` outside later on PATH, passes: the board
// never reaches that `herdr-core`. A private `herdr-core`, then an `hc` outside later on PATH, is refused: the board
// runs that `hc`.
#[cfg(unix)]
#[test]
fn only_the_hc_the_board_runs_is_checked() {
    let base = std::env::temp_dir().join(format!("mxh-{}", mux_agent::util::hex_id().unwrap()));
    std::fs::create_dir(&base).expect("a fresh folder of this test's own");
    let (private, outside) = (base.join("private"), base.join("outside"));
    let exe = |d: &Path, name: &str| {
        std::fs::create_dir_all(d).unwrap();
        let hc = d.join(name);
        std::fs::write(&hc, "#!/bin/sh\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    exe(&private.join("bin"), "hc");
    exe(&outside, "herdr-core");
    exe(&private.join("core"), "herdr-core");
    exe(&outside.join("bin"), "hc");
    let first = format!("{}:{}", private.join("bin").display(), outside.display());
    let passed = std::panic::catch_unwind(|| {
        assert_private(&first, &private);
        resolved(&first)
    });
    let second = format!(
        "{}:{}",
        private.join("core").display(),
        outside.join("bin").display()
    );
    let refused = std::panic::catch_unwind(|| assert_private(&second, &private));
    let _ = std::fs::remove_dir_all(&base);
    assert_eq!(
        passed.expect("a herdr-core the board never runs was refused"),
        [private.join("bin/hc")]
    );
    assert!(refused.is_err(), "the hc the board runs was let through");
}
