//! `scripts/dev/leftovers.sh check` under a gate id, against folders this test plants: a gate sees only its own
//! `<prefix>g<id>-` folders, a run with no gate id sees every fixture folder as before, and an entry another run removed
//! mid-scan is no failed scan while a real failure still is (a fake `find` first on PATH says what find says then).
#![cfg(unix)]

#[path = "support/bounded.rs"]
mod bounded;

use std::path::{Path, PathBuf};
use std::process::Command;

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/dev/leftovers.sh");

/// A folder of this test's own (made new, refused if it exists), removed when dropped: a scratch `tmp`, a `bin` for a
/// fake `find`, and `place`, the RUNNER_TEMP root its checks scan.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        let dir = std::env::temp_dir().join(mux_agent::util::fixture_name("mxl-"));
        std::fs::create_dir(&dir).expect("a fresh folder of this test's own");
        let dir = std::fs::canonicalize(dir).unwrap();
        for sub in ["tmp", "bin", "place"] {
            std::fs::create_dir(dir.join(sub)).unwrap();
        }
        Scratch(dir)
    }
    fn place(&self) -> PathBuf {
        self.0.join("place")
    }
    /// `sh leftovers.sh <args>` with this folder's tmp and place, under `gate` (None: the variable unset).
    fn run(&self, args: &[&str], gate: Option<&str>) -> (i32, String, String) {
        let path = std::env::var("PATH").unwrap_or_default();
        let mut c = Command::new("sh");
        c.arg(SCRIPT)
            .args(args)
            .env("PATH", format!("{}:{path}", self.0.join("bin").display()))
            .env("TMPDIR", self.0.join("tmp"))
            .env("RUNNER_TEMP", self.place());
        match gate {
            Some(g) => c.env("MUX_AGENTS_GATE_ID", g),
            None => c.env_remove("MUX_AGENTS_GATE_ID"),
        };
        let out = bounded::output(&mut c, bounded::LIMIT).unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
    fn marker(&self, gate: Option<&str>) -> String {
        let (code, out, err) = self.run(&["start"], gate);
        assert_eq!(code, 0, "{err}");
        // Folders planted after the marker are newer than it: the clock must move past its time.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        out.trim().to_string()
    }
    /// A fake `find` that reports `line` on stderr and exits 1 for the scan of the place; every other scan is real.
    fn fake_find(&self, line: &str) {
        let real = String::from_utf8(
            bounded::output(
                Command::new("sh").args(["-c", "command -v find"]),
                bounded::LIMIT,
            )
            .unwrap()
            .stdout,
        )
        .unwrap();
        let exe = self.0.join("bin/find");
        std::fs::write(
            &exe,
            format!(
                "#!/bin/sh\nif [ \"$2\" = '{}' ]; then echo \"{}\" >&2; exit 1; fi\nexec '{}' \"$@\"\n",
                self.place().display(),
                line.replace('"', "\\\""),
                real.trim()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Two gate ids no other run uses: this process's pid with a digit before it.
fn gates() -> (String, String) {
    let pid = std::process::id();
    (format!("8{pid}"), format!("9{pid}"))
}

/// A folder name gate `gate` makes with `prefix`, through the one maker.
fn named(prefix: &str, gate: &str) -> String {
    mux_agent::util::fixture_name_for(prefix, Some(gate), &mux_agent::util::hex_id().unwrap())
}

fn plant(place: &Path, name: &str) -> PathBuf {
    let dir = place.join(name);
    std::fs::create_dir(&dir).unwrap();
    dir
}

// A gate's check reports its own folders only: another gate's folder is not its leftover. A run with no gate id sees
// every fixture folder, tagged or not, as before.
#[test]
fn a_gate_sees_only_its_own_folders_and_no_gate_sees_all() {
    let s = Scratch::new();
    let (ours, theirs) = gates();
    let m = s.marker(Some(&ours));
    let own = plant(&s.place(), &named("mxit-", &ours));
    let other = plant(&s.place(), &named("mxit-", &theirs));
    let plain = plant(&s.place(), "mxc-0a1b2c3d4e5f");
    let (code, out, err) = s.run(&["check", &m], Some(&ours));
    assert_eq!(code, 1, "{out}{err}");
    assert!(out.contains(&own.display().to_string()), "{out}");
    assert!(
        !out.contains(&other.display().to_string()),
        "another gate's folder: {out}"
    );
    assert!(
        !out.contains(&plain.display().to_string()),
        "an untagged folder: {out}"
    );
    let m = s.marker(None);
    std::fs::remove_dir(&own).unwrap();
    std::fs::remove_dir(&other).unwrap();
    std::fs::remove_dir(&plain).unwrap();
    let own = plant(&s.place(), &named("mxit-", &ours));
    let plain = plant(&s.place(), "mxc-0a1b2c3d4e5f");
    let (code, out, err) = s.run(&["check", &m], None);
    assert_eq!(code, 1, "{out}{err}");
    for p in [&own, &plain] {
        assert!(out.contains(&p.display().to_string()), "no gate: {out}");
    }
    let m = s.marker(None);
    let (code, out, err) = s.run(&["check", &m], Some("x1"));
    assert_eq!(code, 2, "a gate id that is no pid: {out}{err}");
}

// An entry another run removed between find's listing and its stat is no failed scan, in BSD's words and in GNU's
// quoted ones; the same words for an entry still there, or for the place itself, and any other error, are a failed scan.
#[test]
fn a_vanished_entry_is_no_failed_scan_but_a_real_failure_is() {
    let s = Scratch::new();
    let (ours, _) = gates();
    let place = s.place();
    let gone = place.join(named("mxit-", &ours));
    let there = plant(&place, &named("mxc-", &ours));
    for (line, want) in [
        (
            format!("find: {}: No such file or directory", gone.display()),
            0,
        ),
        (
            format!("find: '{}': No such file or directory", gone.display()),
            0,
        ),
        (
            format!("find: '{}': No such file or directory", there.display()),
            2,
        ),
        (
            format!("find: {}: No such file or directory", place.display()),
            2,
        ),
        (format!("find: '{}': Permission denied", gone.display()), 2),
    ] {
        s.fake_find(&line);
        let m = s.marker(Some(&ours));
        let (code, out, err) = s.run(&["check", &m], Some(&ours));
        assert_eq!(code, want, "{line}: {out}{err}");
    }
}

// The script's own self-test passes with no gate id and under one it inherits: it scopes each of its runs itself.
#[test]
fn the_self_test_passes_with_and_without_an_inherited_gate() {
    let (ours, _) = gates();
    for gate in [None, Some(ours.as_str())] {
        let mut c = Command::new("sh");
        c.arg(SCRIPT).arg("self-test").env_remove("RUNNER_TEMP");
        match gate {
            Some(g) => c.env("MUX_AGENTS_GATE_ID", g),
            None => c.env_remove("MUX_AGENTS_GATE_ID"),
        };
        let out = bounded::output(&mut c, bounded::LIMIT).unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && text.contains("self-test ok"),
            "gate {gate:?}: {text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
