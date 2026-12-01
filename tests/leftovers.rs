//! `scripts/dev/leftovers.sh` against synthetic process tables and scans: fake `ps`, `lsof`, `find` and `uname` first on
//! PATH, and a fake `/proc` (`LEFTOVERS_PROC`), each inside a teardown root. Nothing here reads or signals a real
//! process of anyone else's; the checks only read.
#![cfg(unix)]

#[path = "support/bounded.rs"]
mod bounded;
#[path = "support/teardown.rs"]
mod teardown;

use std::path::{Path, PathBuf};
use std::process::Command;

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/dev/leftovers.sh");

/// A fake host for the script: `os` as `uname -s`, a process table from `comm.txt`/`command.txt`, environments from
/// `env.<pid>`, Unix sockets from `lsof.<pid>`, and a Linux `/proc` under `proc/`.
struct Host {
    root: teardown::Root,
    bin: PathBuf,
}

fn write_exe(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

impl Host {
    fn new(os: &str) -> Host {
        let root = teardown::Root::make("mxt-");
        let bin = root.join("bin");
        for sub in ["bin", "data", "tmp", "proc/net"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        let d = root.join("data");
        write_exe(&bin.join("uname"), &format!("#!/bin/sh\necho {os}\n"));
        write_exe(
            &bin.join("ps"),
            &format!(
                r#"#!/bin/sh
F='{d}'
[ -e "$F/ps-fails" ] && {{ echo 'ps: cannot read the table' >&2; exit 1; }}
pid='' env='' comm=''
while [ $# -gt 0 ]; do
  case $1 in -p) pid=$2; shift ;; -wwE | -E) env=1 ;; comm=) comm=1 ;; esac
  shift
done
if [ -n "$pid" ] && [ -n "$env" ]; then cat "$F/env.$pid" 2>/dev/null || exit 1; exit 0; fi
if [ -n "$pid" ]; then grep -q "^ *$pid " "$F/comm.txt" && echo "$pid" && exit 0; exit 1; fi
if [ -n "$comm" ]; then cat "$F/comm.txt"; else cat "$F/command.txt"; fi
"#,
                d = d.display()
            ),
        );
        write_exe(
            &bin.join("lsof"),
            &format!(
                r#"#!/bin/sh
F='{d}'
pid=''
while [ $# -gt 0 ]; do [ "$1" = -p ] && pid=$2; shift; done
[ -e "$F/lsof-fails.$pid" ] && {{ echo 'lsof: WARNING: cannot read' >&2; exit 1; }}
[ -e "$F/lsof.$pid" ] && {{ cat "$F/lsof.$pid"; exit 0; }}
exit 1
"#,
                d = d.display()
            ),
        );
        std::fs::write(
            root.join("proc/net/unix"),
            "Num RefCount Protocol Flags Type St Inode Path\n",
        )
        .unwrap();
        Host { root, bin }
    }

    fn data(&self, name: &str) -> PathBuf {
        self.root.join("data").join(name)
    }

    /// The process table, one `(pid, executable, argv)` per row, in this order.
    fn table(&self, rows: &[(u32, &str, &str)]) {
        let (mut comm, mut command) = (String::new(), String::new());
        for (pid, exe, args) in rows {
            comm.push_str(&format!("  {pid} {exe}\n"));
            command.push_str(&format!(
                "  {pid} {exe}{}{args}\n",
                if args.is_empty() { "" } else { " " }
            ));
        }
        std::fs::write(self.data("comm.txt"), comm).unwrap();
        std::fs::write(self.data("command.txt"), command).unwrap();
    }

    /// The environment `ps -E` shows for `pid` on macOS: its command line, then the variables.
    fn mac_env(&self, pid: u32, command: &str, vars: &str) {
        std::fs::write(
            self.data(&format!("env.{pid}")),
            format!("{command} {vars}\n"),
        )
        .unwrap();
    }

    /// A Linux process: its environment, and a socket descriptor of inode `inode` bound at `path` (if any).
    fn linux_proc(&self, pid: u32, vars: &[&str], socket: Option<(u32, &str)>) {
        let dir = self.root.join(format!("proc/{pid}"));
        std::fs::create_dir_all(dir.join("fd")).unwrap();
        std::fs::write(dir.join("environ"), vars.join("\0") + "\0").unwrap();
        if let Some((inode, path)) = socket {
            std::os::unix::fs::symlink(format!("socket:[{inode}]"), dir.join("fd/3")).unwrap();
            let mut table = std::fs::read_to_string(self.root.join("proc/net/unix")).unwrap();
            table.push_str(&format!(
                "0000000000000000: 00000002 00000000 00010000 0001 01 {inode} {path}\n"
            ));
            std::fs::write(self.root.join("proc/net/unix"), table).unwrap();
        }
    }

    /// `sh leftovers.sh <args>` on this host, under gate `gate` (none: the variable unset): (exit, stdout, stderr).
    fn run(
        &self,
        args: &[&str],
        gate: Option<&str>,
        extra: &[(&str, &Path)],
    ) -> (i32, String, String) {
        let mut c = Command::new("sh");
        c.arg(SCRIPT)
            .args(args)
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
            .env("LEFTOVERS_PROC", self.root.join("proc"))
            .env("TMPDIR", self.root.join("tmp"))
            .env_remove("RUNNER_TEMP");
        match gate {
            Some(g) => c.env("MUX_AGENTS_GATE_ID", g),
            None => c.env_remove("MUX_AGENTS_GATE_ID"),
        };
        for (k, v) in extra {
            c.env(k, v);
        }
        let out = bounded::output(&mut c, bounded::LIMIT).unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn procs(&self, gate: Option<&str>) -> (i32, String, String) {
        self.run(&["procs"], gate, &[])
    }
}

// Another gate's folder named in argv does not hide this gate's leftover: HOME and sockets are read first.
#[test]
fn another_gates_argv_does_not_hide_this_gates_home() {
    let h = Host::new("Darwin");
    let cmd = "/opt/hc/herdr-core hold --socket /tmp/mxl-g222-aaaa/h.sock";
    h.table(&[(
        41,
        "/opt/hc/herdr-core",
        "hold --socket /tmp/mxl-g222-aaaa/h.sock",
    )]);
    h.mac_env(41, cmd, "HOME=/tmp/mxl-g111-bbbb/home PATH=/bin");
    let (code, out, err) = h.procs(Some("111"));
    assert_eq!(code, 1, "{out}{err}");
    assert!(out.contains("ENV 41"), "{out}");
    // Gate 222's own run sees its argv; gate 333 sees neither.
    assert_eq!(h.procs(Some("222")).0, 1);
    assert_eq!(h.procs(Some("333")).0, 0);
}

// A process table that cannot be read is never a clean result.
#[test]
fn a_failed_ps_is_no_clean_result() {
    let h = Host::new("Darwin");
    h.table(&[]);
    std::fs::write(h.data("ps-fails"), "").unwrap();
    let (code, out, err) = h.procs(None);
    assert_eq!(code, 2, "{out}{err}");
    assert!(err.contains("ps"), "{err}");
}

// A running core whose environment cannot be read (macOS) is no clean result, and neither is a socket listing that
// fails for a running process.
#[test]
fn a_failed_macos_read_of_a_running_core_fails() {
    let h = Host::new("Darwin");
    h.table(&[(41, "/opt/hc/herdr-core", "server")]);
    let (code, out, err) = h.procs(None);
    assert_eq!(code, 2, "no environment file: {out}{err}");
    h.mac_env(41, "/opt/hc/herdr-core server", "HOME=/Users/x PATH=/bin");
    assert_eq!(h.procs(None).0, 0, "readable and not a fixture's");
    std::fs::write(h.data("lsof-fails.41"), "").unwrap();
    let (code, out, err) = h.procs(None);
    assert_eq!(code, 2, "a failed socket listing: {out}{err}");
}

// Linux: the socket table, an environment and a descriptor table are read from /proc; a failed read of any of them for
// a running process fails, and a socket bound in a fixture folder is found.
#[test]
fn linux_reads_proc_and_fails_on_a_failed_read() {
    let h = Host::new("Linux");
    h.table(&[(41, "herdr-core", "server")]);
    h.linux_proc(
        41,
        &["HOME=/home/x"],
        Some((777, "/tmp/mxit-g111-cccc/run/herdr-core/s.sock")),
    );
    let (code, out, err) = h.procs(Some("111"));
    assert_eq!(code, 1, "{out}{err}");
    assert!(
        out.contains("SOCKET 41") && out.contains("mxit-g111-cccc"),
        "{out}"
    );
    std::fs::remove_file(h.root.join("proc/net/unix")).unwrap();
    let (code, out, err) = h.procs(Some("111"));
    assert_eq!(code, 2, "no /proc/net/unix: {out}{err}");
    std::fs::write(
        h.root.join("proc/net/unix"),
        "Num RefCount Protocol Flags Type St Inode Path\n",
    )
    .unwrap();
    std::fs::remove_file(h.root.join("proc/41/environ")).unwrap();
    let (code, out, err) = h.procs(Some("111"));
    assert_eq!(code, 2, "no environ for a running pid: {out}{err}");
}

// The verdict is the same whatever order the table lists processes in: one leftover beside a readable stranger is
// exit 1 naming it, and one leftover beside an unreadable core is exit 2 still naming it.
#[test]
fn the_result_does_not_depend_on_the_order_of_the_table() {
    let ours = (
        41,
        "/opt/hc/herdr-core",
        "hold --socket /tmp/mxit-g111-dddd/h.sock",
    );
    let stranger = (42, "/opt/hc/hc", "ls");
    for rows in [[ours, stranger], [stranger, ours]] {
        let h = Host::new("Darwin");
        h.table(&rows);
        h.mac_env(41, &format!("{} {}", ours.1, ours.2), "HOME=/Users/x");
        h.mac_env(42, "/opt/hc/hc ls", "HOME=/Users/x");
        let (code, out, err) = h.procs(Some("111"));
        assert_eq!(code, 1, "{rows:?}: {out}{err}");
        assert!(out.contains("ARGV 41"), "{out}");
        assert!(!out.contains(" 42"), "{out}");
        std::fs::remove_file(h.data("env.42")).unwrap();
        let (code, out, err) = h.procs(Some("111"));
        assert_eq!(code, 2, "{rows:?}: {out}{err}");
        assert!(
            out.contains("ARGV 41") && out.contains("UNREADABLE 42"),
            "{out}"
        );
    }
}

// The executable is read whole, so one installed under a path with blanks is still a core.
#[test]
fn a_core_under_a_path_with_blanks_is_seen() {
    let h = Host::new("Darwin");
    let exe = "/opt/core tools/herdr-core";
    let args = "hold --socket /tmp/mxit-g111-eeee/h.sock";
    h.table(&[(41, exe, args)]);
    h.mac_env(41, &[exe, args].join(" "), "HOME=/Users/x");
    let (code, out, err) = h.procs(Some("111"));
    assert_eq!(code, 1, "{out}{err}");
    assert!(out.contains("ARGV 41"), "{out}");
}

// A fake `find` that reports `line` on stderr and exits 1 for the scan of `place`; every other scan is the real one.
fn fake_find(h: &Host, place: &Path, line: &str) {
    write_exe(
        &h.bin.join("find"),
        &format!(
            "#!/bin/sh\nif [ \"$2\" = '{}' ]; then echo \"{}\" >&2; exit 1; fi\nexec /usr/bin/find \"$@\"\n",
            place.display(),
            line.replace('"', "\\\"")
        ),
    );
}

fn marker(h: &Host) -> String {
    let (code, out, err) = h.run(&["start"], Some("424242"), &[]);
    assert_eq!(code, 0, "{err}");
    out.trim().to_string()
}

// An entry another run removed between find's listing and its stat is no failed scan, in BSD's words and in GNU's
// quoted ones; the same words for an entry that is still there, or for the place itself, are a failed scan.
#[test]
fn a_vanished_entry_is_no_failed_scan_but_a_present_one_is() {
    let h = Host::new("Darwin");
    let place = h.root.join("place");
    std::fs::create_dir(&place).unwrap();
    let gone = place.join("mxl-g424242-gone");
    let there = place.join("mxl-g424242-there");
    std::fs::create_dir(&there).unwrap();
    let runner: &[(&str, &Path)] = &[("RUNNER_TEMP", &place)];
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
        fake_find(&h, &place, &line);
        let m = marker(&h);
        let (code, out, err) = h.run(&["check", &m], Some("424242"), runner);
        assert_eq!(code, want, "{line}: {out}{err}");
    }
    std::fs::remove_dir(&there).unwrap();
}

// A root under an ancestor the scan cannot enter is a failed scan, never a root skipped as absent; a root that does not
// exist is skipped.
#[test]
fn an_inaccessible_root_fails_and_an_absent_one_is_skipped() {
    let h = Host::new("Darwin");
    let shut = h.root.join("shut");
    std::fs::create_dir_all(shut.join("inside")).unwrap();
    let absent = h.root.join("absent");
    let m = marker(&h);
    let (code, out, err) = h.run(&["check", &m], Some("424242"), &[("RUNNER_TEMP", &absent)]);
    assert_eq!(code, 0, "an absent root: {out}{err}");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&shut).is_ok();
    let m = marker(&h);
    let (code, out, err) = h.run(
        &["check", &m],
        Some("424242"),
        &[("RUNNER_TEMP", &shut.join("inside"))],
    );
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
    if readable {
        eprintln!("as root every folder reads: the inaccessible-root case is not run");
        return;
    }
    assert_eq!(code, 2, "a root it cannot enter: {out}{err}");
}

// Every temporary file comes from mktemp, so a file of a predictable name is never truncated or removed; and the script
// never signals anything.
#[test]
fn temp_files_come_from_mktemp_and_nothing_is_signalled() {
    let text = std::fs::read_to_string(SCRIPT).unwrap();
    let code: Vec<&str> = text
        .lines()
        .map(|l| l.trim_start())
        .filter(|l| !l.starts_with('#'))
        .collect();
    assert!(!code.iter().any(|l| l.contains("$$")), "a pid-named path");
    for line in &code {
        for (at, _) in line.match_indices(">\"$") {
            let name: String = line[at + 3..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let made = format!("{name}=$(mktemp");
            assert!(
                code.iter().any(|l| l.contains(&made)),
                "{line}: ${name} is not a file mktemp made"
            );
        }
    }
    for word in ["kill ", "pkill", "killall", "kill -"] {
        assert!(
            !code.iter().any(|l| l.contains(word)),
            "the script signals: {word}"
        );
    }
}

// The self-test passes with no gate and under one it inherits: it scopes each of its own runs itself.
#[test]
fn the_self_test_passes_with_and_without_an_inherited_gate() {
    for gate in [None, Some("777")] {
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

// A gate's check reports its own folders only: another gate's folder, or an untagged one, is not its leftover. A run with
// no gate id sees every fixture folder, tagged or not, as before; a gate id that is no pid is refused.
#[test]
fn a_gate_sees_only_its_own_folders_and_no_gate_sees_all() {
    let h = Host::new("Darwin");
    let place = h.root.join("place");
    std::fs::create_dir(&place).unwrap();
    let runner: &[(&str, &Path)] = &[("RUNNER_TEMP", &place)];
    let pid = std::process::id();
    let (ours, theirs) = (format!("8{pid}"), format!("9{pid}"));
    let plant = |prefix: &str, gate: Option<&str>| {
        let hex = mux_agent::util::hex_id().unwrap();
        let dir = place.join(mux_agent::util::fixture_name_for(prefix, gate, &hex));
        std::fs::create_dir(&dir).unwrap();
        dir
    };
    // Folders planted after a marker are newer than it: the clock moves past its time first.
    let tagged = marker(&h);
    let bare = marker(&h);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let own = plant("mxit-", Some(&ours));
    let other = plant("mxit-", Some(&theirs));
    let plain = plant("mxc-", None);
    let (code, out, err) = h.run(&["check", &tagged], Some(&ours), runner);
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
    let (code, out, err) = h.run(&["check", &bare], None, runner);
    assert_eq!(code, 1, "{out}{err}");
    for p in [&own, &other, &plain] {
        assert!(out.contains(&p.display().to_string()), "no gate: {out}");
    }
    let m = marker(&h);
    let (code, out, err) = h.run(&["check", &m], Some("x1"), runner);
    assert_eq!(code, 2, "a gate id that is no pid: {out}{err}");
    for p in [own, other, plain] {
        std::fs::remove_dir(p).unwrap();
    }
}
