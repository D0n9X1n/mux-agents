//! A test that runs hc never reaches the user's: every hc a test's PATH resolves (`hc`, `herdr-core`) is under the
//! test's own private folder, or none resolves. Checked before the test runs anything.

use std::path::{Path, PathBuf};

/// The `hc` and `herdr-core` that `path` resolves, as the board resolves them (`mux_agent::hc::NativeHc::find`): the
/// first executable of each name in an absolute entry. A relative entry is skipped there, so it is skipped here.
pub fn resolved(path: &str) -> Vec<PathBuf> {
    use mux_agent::hc::Hc;
    mux_agent::hc::INSTALL_NAMES
        .iter()
        .filter_map(|name| mux_agent::hc::NativeHc.find(name, path))
        .collect()
}

/// Panics unless every hc `path` resolves is under `private`.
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
