//! `mux-agent board` on a real terminal (a pty) against a fake `hc` (spec A, PTY tests): the board's keys stop at an
//! attach, what was typed around it reaches nobody, and a killed attach comes back to the board. The live tests on a
//! private core are in live_board.rs.
#![cfg(unix)]

#[path = "support/bounded.rs"]
mod bounded;
#[path = "support/hc_path.rs"]
mod hc_path;
#[path = "support/private_env.rs"]
mod private_env;
#[path = "support/teardown.rs"]
mod teardown;

use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SNAPSHOT: &str = r#"{"channel":null,"seq":0,"terminals":[{"address":"t1","name":"alpha","cwd":"/tmp/demo/alpha","state":"live","status":{"app":"claude","state":"working"},"status_ms":0,"turn":0,"labels":{}},{"address":"t2","name":"beta","cwd":"/tmp/demo/beta","state":"live","status":{"app":"claude","state":"idle"},"status_ms":0,"turn":1,"labels":{}}]}"#;

// The fake hc: `--version`, `server start|status`, `events` (by `events-mode`) and `attach` (by `attach-mode`), each
// attach logged. `stty` is the attach's own raw mode, as hc's.
fn fake_hc(dir: &Path) -> String {
    format!(
        r#"#!/bin/sh
D='{d}'
env >> "$D/hc-env.log"
case "$1" in
  --version)
    # After a refused takeover the board cannot start again: it fails here, at its own fake (a real hc elsewhere on
    # PATH is never reached).
    if [ -e "$D/no-board-again" ]; then exit 1; fi
    echo "hc 0.1.22" ;;
  server)
    case "$2" in
      start) exit 0 ;;
      status) echo '{{"core":{{"id":"fakecore0123456789abcdef","name":"x"}},"pid":1}}' ;;
    esac ;;
  get)
    # A slow check: the takeover's `hc get` takes a while, and says when it began.
    if [ -e "$D/slow-get" ]; then : > "$D/getting"; sleep 1.5; fi
    # The board cannot come back after this check: its next `--version` fails, and this agent is gone.
    if [ -e "$D/vanish-on-get" ]; then : > "$D/no-board-again"; echo '{{"address":"t1","state":"finished"}}'; exit 0; fi
    if [ -e "$D/gone" ]; then echo '{{"address":"t1","state":"finished"}}'; else echo '{{"address":"t1","state":"live"}}'; fi ;;
  events)
    case "$(cat "$D/events-mode" 2>/dev/null)" in
      nosnap) exit 3 ;;
      dies)
        # The first feed dies while the owner is attached; later feeds serve.
        if mkdir "$D/first-feed" 2>/dev/null; then
          printf '%s\n' '{snap}'
          while [ ! -e "$D/attached" ]; do sleep 0.1; done
          exit 0
        fi
        printf '%s\n' '{snap}'; exec sleep 600 ;;
      *) printf '%s\n' '{snap}'; exec sleep 600 ;;
    esac ;;
  attach)
    ps -o args= -p $PPID >> "$D/attach-parent.log"
    echo "$*" >> "$D/attach.log"
    case "$(cat "$D/attach-mode" 2>/dev/null)" in
      killed) kill -9 $$ ;;
      rawkill) stty raw -echo; kill -9 $$ ;;
      detach)
        stty raw -echo
        while :; do
          c=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' ')
          [ "$c" = 1c ] && break
        done
        : > "$D/detached"
        sleep 1
        stty sane ;;
      away)
        : > "$D/attached"
        sleep 4 ;;
      *)
        stty raw -echo min 0 time 15
        dd bs=256 count=1 2>/dev/null > "$D/attach.got"
        stty sane ;;
    esac ;;
esac
"#,
        d = dir.display(),
        snap = SNAPSHOT
    )
}

struct Board {
    // The pty's mode before the board started.
    first: libc::termios,
    dir: PathBuf,
    master: std::fs::File,
    out: Arc<Mutex<Vec<u8>>>,
    // The board, this test's own child: None once reaped, so it is never signalled after.
    child: Option<bounded::Spawned>,
    exited: Option<ExitStatus>,
    // Declared last: released once the board is gone.
    _root: teardown::Root,
}

impl Board {
    fn start(events: &str, attach: &str) -> Board {
        Board::start_with(events, attach, &[])
    }

    fn start_with(
        events: &str,
        attach: &str,
        extra: &[(&std::ffi::OsStr, &std::ffi::OsStr)],
    ) -> Board {
        Board::start_in(events, attach, extra, None)
    }

    // `shell`: the board runs under it, as under a person's shell (the session leader), which reads the terminal
    // after the board ends.
    fn start_in(
        events: &str,
        attach: &str,
        extra: &[(&std::ffi::OsStr, &std::ffi::OsStr)],
        shell: Option<&str>,
    ) -> Board {
        let root = teardown::Root::make("mxb-");
        let dir = root.path().to_path_buf();
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::fs::write(dir.join("events-mode"), events).unwrap();
        std::fs::write(dir.join("attach-mode"), attach).unwrap();
        let hc = bin.join("hc");
        std::fs::write(&hc, fake_hc(&dir)).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (mut master, mut slave) = (0, 0);
        let mut size = libc::winsize {
            ws_row: 30,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: valid out pointers and a window size.
        let made = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut size,
            )
        };
        assert_eq!(made, 0, "openpty");
        // SAFETY: a zeroed termios for tcgetattr to fill, read from the fresh pty.
        let mut first: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: openpty's slave descriptor and a live termios.
        assert_eq!(unsafe { libc::tcgetattr(slave, &mut first) }, 0);
        // SAFETY: openpty's descriptors, owned here.
        let (master, slave) = unsafe {
            (
                std::fs::File::from_raw_fd(master),
                std::fs::File::from_raw_fd(slave),
            )
        };
        let mut command = match shell {
            None => {
                let mut c = Command::new(env!("CARGO_BIN_EXE_mux-agent"));
                c.arg("board");
                c
            }
            Some(script) => {
                let mut c = Command::new("/bin/sh");
                c.args(["-c", script, "sh", env!("CARGO_BIN_EXE_mux-agent")]);
                c
            }
        };
        command
            .env_clear()
            // Only the fake hc: never one in /usr/bin or /bin.
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HOME", dir.join("home"))
            .env("TERM", "xterm-256color")
            .env("MUX_AGENTS_STATE", dir.join("state"))
            .env(
                mux_agent::state::lock::TEST_LOCKS,
                private_env::test_locks(&dir),
            )
            .envs(extra.iter().copied())
            .current_dir(&dir)
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave));
        // The PATH the board gets, after `extra` (which may replace it): every hc it resolves is the private fake.
        let path = command
            .get_envs()
            .find(|(k, _)| *k == "PATH")
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_default();
        // A refusal leaves nothing behind: the root is released as the panic goes on.
        hc_path::assert_private(&path, &dir);
        // SAFETY: async-signal-safe calls only: a new session whose controlling terminal is the pty.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let child = bounded::start(&mut command).unwrap();
        // `command` holds the slave copies until dropped: the reader sees the end once the board is gone.
        drop(command);
        let out = Arc::new(Mutex::new(Vec::new()));
        let mut reader = master.try_clone().unwrap();
        let sink = out.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        let board = Board {
            first,
            dir,
            master,
            out,
            child: Some(child),
            exited: None,
            _root: root,
        };
        board.wait_for("the first frame", |b| {
            b.screen().contains("alpha") || b.screen().contains("feed down")
        });
        board
    }

    // The text since the last frame began, without SGR.
    fn frame(&self) -> String {
        let s = self.screen();
        let last = s.rsplit("\u{1b}[?2026h").next().unwrap_or("").to_string();
        let mut out = String::new();
        let mut chars = last.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                for d in chars.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    fn screen(&self) -> String {
        String::from_utf8_lossy(&self.out.lock().unwrap()).into_owned()
    }

    fn type_(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).unwrap();
        self.master.flush().unwrap();
    }

    fn attaches(&self) -> usize {
        std::fs::read_to_string(self.dir.join("attach.log")).map_or(0, |t| t.lines().count())
    }

    fn wait_for(&self, what: &str, done: impl Fn(&Board) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done(self) {
            assert!(Instant::now() < end, "never: {what}\n{}", self.screen());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    // The board took its terminal back after `n` attaches: it enters its screen once more each time.
    fn back(&self, n: usize) {
        self.wait_for("the board back", |b| {
            b.screen().matches("\u{1b}[?1049h").count() > n
        });
        // Then one frame drawn after it.
        std::thread::sleep(Duration::from_millis(300));
    }

    // The pty's mode, as the shell after the board would get it.
    fn mode(&self) -> libc::termios {
        use std::os::fd::AsRawFd;
        // SAFETY: a zeroed termios for tcgetattr to fill.
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: the pty master (its line settings are the slave's) and a live termios.
        assert_eq!(
            unsafe { libc::tcgetattr(self.master.as_raw_fd(), &mut t) },
            0
        );
        t
    }

    // The board's exit once it has ended (reaped then, and kept); None while it runs.
    fn exit(&mut self) -> Option<ExitStatus> {
        if let Some(child) = self.child.take() {
            match child.try_wait() {
                Ok(bounded::Waited::Exited(s)) => self.exited = Some(s),
                Ok(bounded::Waited::Running(c)) => self.child = Some(c),
                Err((_, e)) => panic!("the board's wait: {e}"),
            }
        }
        self.exited
    }

    fn running(&mut self) -> bool {
        self.exit().is_none()
    }

    // `q` ends it, with its reply.
    fn quit(&mut self) {
        self.type_(b"q");
        let end = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(s) = self.exit() {
                break s;
            }
            if Instant::now() >= end {
                let screen = self.screen();
                let tail: String = screen
                    .chars()
                    .rev()
                    .take(1500)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                panic!("q did not end the board\n...{}", tail.escape_debug());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(0), "{}", self.screen());
        self.wait_for("the reply", |b| b.screen().contains(r#""verb":"board""#));
    }
}

fn row(frame: &str, name: &str) -> String {
    frame
        .split("\r\n")
        .find(|l| l.contains(name))
        .unwrap_or("")
        .to_string()
}

impl Drop for Board {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            let _ = child.end();
        }
    }
}

#[test]
fn keys_in_the_read_that_holds_enter_never_reach_the_board() {
    let mut b = Board::start("", "read");
    // One read: Enter, then `q`. The board stops at Enter; the `q` is dropped, so the board does not quit.
    b.type_(b"j");
    std::thread::sleep(Duration::from_millis(300));
    b.type_(b"\rq");
    b.wait_for("the attach", |b| b.attaches() == 1);
    b.back(1);
    assert!(
        b.running(),
        "the q after Enter reached the board\n{}",
        b.screen()
    );
    assert_eq!(b.attaches(), 1);
    let log = std::fs::read_to_string(b.dir.join("attach.log")).unwrap();
    assert_eq!(log.trim(), "attach t1 --history 2000");
    // The q never reached the attach either: it was in the board's read.
    assert_eq!(std::fs::read(b.dir.join("attach.got")).unwrap(), b"");
    b.quit();
}

#[test]
fn keys_typed_right_after_enter_never_reach_the_board() {
    let mut b = Board::start("", "read");
    b.type_(b"\r");
    std::thread::sleep(Duration::from_millis(15));
    b.type_(b"q");
    b.back(1);
    assert!(
        b.running(),
        "the q typed after Enter reached the board\n{}",
        b.screen()
    );
    assert_eq!(b.attaches(), 1);
    b.quit();
}

#[test]
fn keys_buffered_at_ctrl_backslash_do_nothing() {
    let mut b = Board::start("", "detach");
    b.type_(b"j");
    std::thread::sleep(Duration::from_millis(300));
    b.type_(b"p");
    b.wait_for("the attach", |b| b.attaches() == 1);
    std::thread::sleep(Duration::from_millis(300));
    b.type_(b"\x1c");
    b.wait_for("the detach", |b| b.dir.join("detached").exists());
    // Typed while the attach is leaving and nothing reads: an Enter and a q, which would attach or quit.
    b.type_(b"\rq");
    b.back(1);
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        b.running(),
        "a key buffered at ctrl+\\ quit the board\n{}",
        b.screen()
    );
    assert_eq!(b.attaches(), 1, "a key buffered at ctrl+\\ attached again");
    let log = std::fs::read_to_string(b.dir.join("attach.log")).unwrap();
    assert_eq!(log.trim(), "attach t1 --history 2000 --observe");
    b.quit();
}

#[test]
fn a_killed_attach_comes_back_to_the_board() {
    let mut b = Board::start("", "killed");
    b.type_(b"\r");
    b.wait_for("the attach", |b| b.attaches() == 1);
    b.wait_for("the board again", |b| {
        b.screen().contains("the attach ended with 137")
    });
    b.back(1);
    assert!(b.running());
    b.quit();
}

#[test]
fn an_attach_killed_in_raw_mode_leaves_the_terminal_as_it_was() {
    let mut b = Board::start("", "rawkill");
    let before = b.first;
    b.type_(b"\r");
    b.wait_for("the attach", |b| b.attaches() == 1);
    b.back(1);
    b.quit();
    let after = b.mode();
    let cooked = libc::ICANON | libc::ECHO;
    assert_eq!(before.c_lflag & cooked, cooked, "the pty started cooked");
    assert_eq!(
        after.c_lflag & cooked,
        cooked,
        "the board restored the attach's raw mode"
    );
}

// The privacy check reads the environment the board gets: a PATH that `extra` puts in place of the private one, and
// that reaches another hc first, is refused before the board starts, and that hc never runs.
#[test]
fn an_extra_path_that_reaches_another_hc_is_refused() {
    let other_root = teardown::Root::make("mxh-");
    let other = other_root.path().to_path_buf();
    let ran = other.join("ran");
    let hc = other.join("hc");
    std::fs::write(&hc, format!("#!/bin/sh\n: > '{}'\nexit 1\n", ran.display())).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", other.display());
    let started = std::panic::catch_unwind(|| {
        Board::start_with("", "read", &[("PATH".as_ref(), path.as_ref())]);
    });
    let message = started.as_ref().err().map(|p| {
        p.downcast_ref::<String>()
            .cloned()
            .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default()
    });
    let reached = ran.exists();
    drop(other_root);
    assert!(!reached, "the board ran an hc outside its private folder");
    assert!(
        message
            .as_deref()
            .is_some_and(|m| m.contains("outside its private folder")),
        "an extra PATH reaching another hc was not refused: {message:?}"
    );
}

#[test]
fn no_inherited_hc_variable_reaches_any_hc_call() {
    let mut b = Board::start_with(
        "",
        "read",
        &[
            ("HC_SESSION".as_ref(), "inherited".as_ref()),
            ("HC_SOCKET".as_ref(), "/nowhere/h.sock".as_ref()),
            ("HC_TERMINAL_ID".as_ref(), "t9".as_ref()),
            // A name that is not UTF-8: matched by its bytes, so the takeover does not get it either.
            (
                std::os::unix::ffi::OsStrExt::from_bytes(b"HC_\xff"),
                "odd".as_ref(),
            ),
        ],
    );
    b.type_(b"\r");
    b.wait_for("the attach", |b| b.attaches() == 1);
    b.back(1);
    b.quit();
    // Every call (`--version`, start, status, events, attach) logged its HC_* variables: none.
    // Every call (`--version`, start, status, events, attach) logged its whole environment: no line starts HC_,
    // read as bytes (a name that is not UTF-8 included).
    let log = std::fs::read(b.dir.join("hc-env.log")).unwrap();
    let leaked: Vec<String> = log
        .split(|&c| c == b'\n')
        .filter(|l| l.starts_with(b"HC_"))
        .map(|l| String::from_utf8_lossy(l).into_owned())
        .collect();
    assert!(
        leaked.is_empty(),
        "an inherited HC_* reached hc: {leaked:?}"
    );
}

#[test]
fn a_lone_esc_after_a_refused_enter_does_not_quit() {
    let mut b = Board::start("nosnap", "read");
    b.wait_for("down", |b| b.screen().contains("feed down"));
    // One read: Enter (refused) then a lone Esc, which the decoder would hold and later read as quit.
    b.type_(b"\r\x1b");
    std::thread::sleep(Duration::from_millis(900));
    assert!(b.running(), "the Esc after a refused Enter quit the board");
    b.quit();
}

// The takeover is another process: `hc attach` runs under `mux-agent take`, never under a board, and the board
// comes back afterwards with the row still selected and what it saw kept.
#[test]
fn the_takeover_runs_across_the_exec_boundary_and_the_board_comes_back() {
    let mut b = Board::start("", "read");
    // beta (t2) is done at turn 1, listed first: take it over, come back: seen, so idle; still selected.
    b.wait_for("beta done", |b| row(&b.frame(), "beta").contains("done"));
    b.type_(b"\r");
    b.wait_for("the attach", |b| b.attaches() == 1);
    b.back(1);
    let parent = std::fs::read_to_string(b.dir.join("attach-parent.log")).unwrap();
    assert!(
        parent.contains(" take t2 0 ") && !parent.split(" -- ").next().unwrap().contains(" board"),
        "hc attach ran under {parent:?}"
    );
    b.wait_for("beta seen", |b| row(&b.frame(), "beta").contains("idle"));
    assert!(
        row(&b.frame(), "beta").starts_with('\u{203a}')
            || b.frame().contains("\u{203a} \u{b7} idle"),
        "beta still selected:\n{}",
        b.frame()
    );
    b.quit();
}

#[test]
fn take_refuses_an_agent_that_went_and_comes_back_saying_so() {
    let mut b = Board::start("", "read");
    std::fs::write(b.dir.join("gone"), "").unwrap();
    b.type_(b"\r");
    b.wait_for("the notice", |b| b.screen().contains("that agent is gone"));
    assert_eq!(b.attaches(), 0, "nothing was attached");
    b.quit();
}

#[test]
fn enter_and_p_are_refused_while_the_feed_is_down() {
    let mut b = Board::start("nosnap", "read");
    b.wait_for("down", |b| b.screen().contains("feed down"));
    // A refused Enter drops the rest of its read too: the q after it does not quit.
    b.type_(b"\rq");
    std::thread::sleep(Duration::from_millis(800));
    assert!(b.running(), "the q after a refused Enter reached the board");
    b.type_(b"\r");
    b.wait_for("the refusal", |b| {
        b.screen().contains("no agent selected") || b.screen().contains("the feed is down")
    });
    b.type_(b"p");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(b.attaches(), 0);
    b.quit();
}

// What is typed while take checks the core and the agent (a slow `hc get`) reaches nobody: not the attach, and a
// Ctrl-C then does not end the takeover.
#[test]
fn keys_typed_while_take_checks_reach_nobody() {
    let mut b = Board::start("", "read");
    std::fs::write(b.dir.join("slow-get"), "").unwrap();
    b.type_(b"\r");
    b.wait_for("the check", |b| b.dir.join("getting").exists());
    b.type_(b"\x03xyz");
    b.wait_for("the attach", |b| b.attaches() == 1);
    b.back(1);
    assert_eq!(
        std::fs::read(b.dir.join("attach.got")).unwrap(),
        b"",
        "keys typed during the check reached the attach"
    );
    assert!(b.running(), "a Ctrl-C during the check ended the takeover");
    b.quit();
}

// A refused takeover drops what was typed during its checks itself: when hc went away during them, the board does
// not come back, and the line typed then never reaches whatever reads the terminal next (the shell).
#[test]
fn keys_typed_during_a_refused_check_never_reach_the_shell() {
    // The shell after the board: it reads with a short timeout whatever the terminal still holds.
    let shell = r#""$1" board; stty -icanon min 0 time 5; dd bs=256 count=1 2>/dev/null > "$PWD/after"; : > "$PWD/read""#;
    let mut b = Board::start_in("", "read", &[], Some(shell));
    std::fs::write(b.dir.join("slow-get"), "").unwrap();
    std::fs::write(b.dir.join("vanish-on-get"), "").unwrap();
    b.type_(b"\r");
    b.wait_for("the check", |b| b.dir.join("getting").exists());
    b.type_(b"echo LEAK\r");
    b.wait_for("the shell read", |b| b.dir.join("read").exists());
    let after = std::fs::read(b.dir.join("after")).unwrap();
    assert!(
        after.is_empty(),
        "the shell read what was typed during the check: {:?}",
        String::from_utf8_lossy(&after)
    );
}
