//! A test that runs hc never reaches the user's: every hc a test's PATH resolves (`hc`, `herdr-core`) is under the
//! test's own private folder, or none resolves. Checked before the test runs anything.

use std::path::{Path, PathBuf};

/// The `hc` and `herdr-core` that `path` resolves, as `command -v` would: the first executable of each name.
pub fn resolved(path: &str) -> Vec<PathBuf> {
    ["hc", "herdr-core"]
        .iter()
        .filter_map(|name| {
            std::env::split_paths(path)
                .map(|d| d.join(name))
                .find(|p| executable(p))
        })
        .collect()
}

fn executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(windows)]
    {
        p.is_file()
    }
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
    let base = std::env::temp_dir().join(format!("mxh-{}", std::process::id()));
    let (private, outside) = (base.join("private"), base.join("outside"));
    for d in [&private, &outside] {
        std::fs::create_dir_all(d).unwrap();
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
