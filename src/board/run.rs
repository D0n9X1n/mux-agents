//! The board on a real terminal: the supervisor's thread, the key loop, and the attach (spec A decisions 2, 3, 6).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value};

use crate::board::feed::{Shared, Source, Sub, Supervisor, Ticks, WallTicks};
use crate::board::hcenv;
use crate::board::ui::{self, Cmd, Cursor, Look, Size, View};
use crate::cli::Request;
use crate::ctx::{Ctx, SystemClock};
use crate::error::{Res, refuse};
use crate::sidebar::input::{self, Waited};
use crate::sidebar::keys::{Decoder, Keymap};
use crate::spawn::{self, Got, Streamed};

/// How long one start or status call may take.
const CALL: Duration = Duration::from_secs(15);
/// Scrollback an attach shows first.
const HISTORY: &str = "2000";

/// The default core through `hc` and its events through the guard.
pub struct HcSource {
    pub hc: PathBuf,
    pub exe: PathBuf,
    pub env: Vec<(String, String)>,
}

/// The core id `server status --json` names.
pub fn core_id(status: &str) -> Option<String> {
    let v: Value = serde_json::from_str(status.trim()).ok()?;
    v.get("core")?.get("id")?.as_str().map(str::to_string)
}

impl Source for HcSource {
    fn connect(&mut self) -> Result<String, String> {
        // One bounded start; whether it found a core running or started one, the status read decides.
        // The core it may start outlives the call: no job holds it (spec A decision 2).
        let _ = spawn::captured_start(&self.hc, &["server", "start"], CALL, &self.env);
        let out = spawn::captured_env(&self.hc, &["server", "status", "--json"], CALL, &self.env)
            .map_err(|_| "hc did not answer".to_string())?;
        if out.code != 0 {
            return Err("no core".into());
        }
        core_id(&out.stdout).ok_or_else(|| "no core".to_string())
    }

    fn subscribe(&mut self) -> Result<Box<dyn Sub>, String> {
        let hc = self.hc.to_string_lossy();
        let args = ["feed-guard", "--", &hc, "events", "--json"];
        spawn::streamed(&self.exe, &args, &self.env)
            .map(|s| Box::new(Feed(s)) as Box<dyn Sub>)
            .map_err(|_| "the feed did not start".to_string())
    }
}

struct Feed(Streamed);

impl Sub for Feed {
    fn next(&mut self, wait: Duration) -> Got {
        self.0.next(wait)
    }

    fn cancel(&mut self) {
        // Windows: the guard and the feed are in the job before anything runs; checked before every cancel.
        debug_assert!(self.0.contained(), "a feed process outside its job");
        self.0.cancel();
    }
}

/// `mux-agent feed-guard -- <program> <args>`: hidden; `None` for anything else.
pub fn guard_main(args: &[String]) -> Option<i32> {
    let [verb, dash, program, rest @ ..] = args else {
        return None;
    };
    if verb != "feed-guard" || dash != "--" {
        return None;
    }
    Some(spawn::guarded(Path::new(program), rest, &SystemClock).unwrap_or(127))
}

#[cfg(unix)]
mod term {
    use super::Size;

    pub fn size() -> Option<Size> {
        // SAFETY: a zeroed winsize for TIOCGWINSZ to fill.
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: stdout and a live winsize.
        let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0;
        (ok && ws.ws_col > 0 && ws.ws_row > 0).then(|| Size {
            width: usize::from(ws.ws_col),
            height: usize::from(ws.ws_row),
        })
    }

    /// Typed but not yet read: dropped.
    pub fn flush() {
        // SAFETY: plain call on stdin.
        unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) };
    }

    /// The terminal's mode when the board started, put back after each attach: an attach killed in raw mode leaves
    /// that raw mode behind, and the board's own setup would otherwise save it as the mode to restore at the end.
    pub struct Mode(Option<libc::termios>);

    pub fn mode() -> Mode {
        // SAFETY: a zeroed termios for tcgetattr to fill; read only when it succeeds.
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: stdin and a live termios.
        let ok = unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut t) } == 0;
        Mode(ok.then_some(t))
    }

    /// The mode the board draws in: on Unix the one it started in.
    pub fn drawing(start: &Mode) -> Mode {
        Mode(start.0)
    }

    impl Mode {
        pub fn restore(&self) {
            if let Some(t) = &self.0 {
                // SAFETY: the mode tcgetattr gave.
                unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, t) };
            }
        }
    }

    /// SIGINT and SIGQUIT ignored while an attach runs (the child inherits it); the actions they had.
    pub struct Quiet([libc::sighandler_t; 2]);

    pub fn quiet() -> Quiet {
        // SAFETY: setting the ignore disposition; the old ones are kept to put back.
        unsafe {
            Quiet([
                libc::signal(libc::SIGINT, libc::SIG_IGN),
                libc::signal(libc::SIGQUIT, libc::SIG_IGN),
            ])
        }
    }

    impl Drop for Quiet {
        fn drop(&mut self) {
            // SAFETY: putting back the dispositions `quiet` read.
            unsafe {
                libc::signal(libc::SIGINT, self.0[0]);
                libc::signal(libc::SIGQUIT, self.0[1]);
            }
        }
    }
}

#[cfg(windows)]
mod term {
    use super::Size;
    use windows_sys::Win32::System::Console::{
        CONSOLE_MODE, CONSOLE_SCREEN_BUFFER_INFO, CTRL_BREAK_EVENT, CTRL_C_EVENT,
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, FlushConsoleInputBuffer, GetConsoleMode,
        GetConsoleScreenBufferInfo, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        SetConsoleCtrlHandler, SetConsoleMode,
    };

    pub fn size() -> Option<Size> {
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        // SAFETY: the process's own output handle and a live struct.
        let ok =
            unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut info) } != 0;
        let w = i32::from(info.srWindow.Right) - i32::from(info.srWindow.Left) + 1;
        let h = i32::from(info.srWindow.Bottom) - i32::from(info.srWindow.Top) + 1;
        (ok && w > 0 && h > 0).then_some(Size {
            width: w as usize,
            height: h as usize,
        })
    }

    pub fn flush() {
        // SAFETY: the process's own input handle.
        unsafe { FlushConsoleInputBuffer(GetStdHandle(STD_INPUT_HANDLE)) };
    }

    /// The console's input and output modes when the board started, put back after each attach.
    pub struct Mode([Option<CONSOLE_MODE>; 2]);

    pub fn mode() -> Mode {
        let read = |std| {
            let mut m: CONSOLE_MODE = 0;
            // SAFETY: the process's own handle and a live mode.
            (unsafe { GetConsoleMode(GetStdHandle(std), &mut m) } != 0).then_some(m)
        };
        Mode([read(STD_INPUT_HANDLE), read(STD_OUTPUT_HANDLE)])
    }

    /// The mode the board draws in: output with virtual-terminal processing on (its frames are escape sequences),
    /// set now; the input mode as it started.
    pub fn drawing(start: &Mode) -> Mode {
        let [input, output] = start.0;
        let output = output.map(|m| m | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        let drawing = Mode([input, output]);
        drawing.restore();
        drawing
    }

    impl Mode {
        pub fn restore(&self) {
            for (std, m) in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE]
                .into_iter()
                .zip(self.0)
            {
                if let Some(m) = m {
                    // SAFETY: the process's own handle and the mode it had.
                    unsafe { SetConsoleMode(GetStdHandle(std), m) };
                }
            }
        }
    }

    // The board's own handler while an attach runs: Ctrl-C and Ctrl-Break end the attach, never the board.
    unsafe extern "system" fn swallow(event: u32) -> windows_sys::core::BOOL {
        (event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT).into()
    }

    /// Ctrl-C and Ctrl-Break swallowed by the board's own handler while an attach runs; the process's Ctrl-C flag
    /// (whatever it inherited) is never touched. The attach reads the console raw, so its keys are input there.
    pub struct Quiet;

    pub fn quiet() -> Quiet {
        // SAFETY: `swallow` is a valid handler for the process's life.
        unsafe { SetConsoleCtrlHandler(Some(swallow), 1) };
        Quiet
    }

    impl Drop for Quiet {
        fn drop(&mut self) {
            // SAFETY: the handler added in `quiet`.
            unsafe { SetConsoleCtrlHandler(Some(swallow), 0) };
        }
    }
}

const ENTER: &str = "\u{1b}[?1049h\u{1b}[?25l";
const LEAVE: &str = "\u{1b}[?25h\u{1b}[?1049l";

fn out(text: &str) {
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(text.as_bytes());
    let _ = o.flush();
}

fn lock(shared: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|p| p.into_inner())
}

/// `mux-agent board`: the default core's agents, live, until `q` or Esc. Needs a terminal on stdin and stdout.
pub fn board(ctx: &Ctx, _request: &Request) -> Res<Map<String, Value>> {
    use std::io::IsTerminal;
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal())
        || crate::paint::dumb(&ctx.env)
    {
        return refuse(2, "usage", "board needs a terminal");
    }
    let vars: Vec<(String, String)> = ctx
        .env
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let env = hcenv::default_env(vars);
    // The takeover's environment: the process's own, as the OS has it, without any HC_*.
    let attach_env = hcenv::default_env_os(std::env::vars_os());
    // Found on PATH and its version checked with the board's environment: no inherited HC_* reaches any hc call.
    let hc = crate::hc::locate(ctx)?;
    let version = spawn::captured_env(&hc, &["--version"], CALL, &env);
    if !version.is_ok_and(|out| out.code == 0 && crate::hc::version_ok(&out.stdout)) {
        return refuse(1, "hc", crate::hc::INSTALL);
    }
    let source = HcSource {
        hc: hc.clone(),
        exe: ctx.exe.clone(),
        env,
    };
    let supervisor = Supervisor::new(Box::new(source));
    let shared = supervisor.shared.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = stop.clone();
        std::thread::spawn(move || supervisor.run(&WallTicks::new(), &stop))
    };
    let look = Look {
        color: crate::paint::color_on(&ctx.env, true),
        ascii: crate::paint::ascii(&ctx.env),
    };
    let keys = Keymap::default();
    let ticks = WallTicks::new();
    // The mode to draw in (Windows: VT output on), restored after each attach; the starting mode at the end.
    let start = term::mode();
    let mode = term::drawing(&start);
    let board = Board {
        shared: &shared,
        hc: &hc,
        attach_env: &attach_env,
        look,
        keys: &keys,
        ctx,
        ticks: &ticks,
        mode: &mode,
    };
    let result = run(&board);
    start.restore();
    stop.store(true, Ordering::SeqCst);
    // The supervisor's turn waits at most a second, then cancels its feed (guard and feed gone, reader joined).
    let _ = thread.join();
    let mut data = Map::new();
    let s = lock(&shared);
    data.insert("subscriptions".into(), s.subscriptions.into());
    if let Some(core) = &s.core {
        data.insert("core".into(), core.clone().into());
    }
    // A changed core id is shown on screen and kept here (spec A decision 1).
    let changes: Vec<Value> = s
        .core_changes
        .iter()
        .map(|(old, new)| serde_json::json!({"from": old, "to": new}))
        .collect();
    if !changes.is_empty() {
        data.insert("coreChanges".into(), changes.into());
    }
    drop(s);
    result.map(|()| data)
}

/// What the key loop and the attach share for the board's whole run.
struct Board<'a> {
    shared: &'a Arc<Mutex<Shared>>,
    hc: &'a Path,
    attach_env: &'a [(std::ffi::OsString, std::ffi::OsString)],
    look: Look,
    keys: &'a Keymap,
    ctx: &'a Ctx,
    ticks: &'a WallTicks,
    mode: &'a term::Mode,
}

fn run(board: &Board) -> Res<()> {
    let Board {
        shared,
        look,
        keys,
        ctx,
        ticks,
        ..
    } = *board;
    let mut input = input::open(&ctx.env);
    out(ENTER);
    let mut decoder = Decoder::new(keys.clone());
    let mut cursor = Cursor::default();
    let mut help = false;
    let mut notice: Option<String> = None;
    let result = loop {
        // Draw.
        {
            let mut s = lock(shared);
            let bell = ui::bells(s.model.take_alerts().len());
            if let Some((old, new)) = s.core_changed.take() {
                let changed = format!(
                    "the core changed: {} is now {}",
                    old.chars().take(8).collect::<String>(),
                    new.chars().take(8).collect::<String>()
                );
                // Beside what the notice already says (an outage while away), never in its place.
                notice = Some(match notice.take() {
                    Some(said) => format!("{said} \u{b7} {changed}"),
                    None => changed,
                });
            }
            let rows = s.model.rows();
            cursor.fix(&rows);
            drop(rows);
            let size = term::size().unwrap_or(Size {
                width: 80,
                height: 24,
            });
            let view = View {
                shared: &s,
                cursor: &cursor,
                notice: notice.as_deref(),
                help,
                now_ms: ticks.now_ms(),
            };
            let lines = ui::lines(&view, size, look, keys);
            drop(s);
            out(&format!("{}{}", bell, ui::frame(&lines)));
        }
        // One wait for keys.
        let reads = match input.wait(&SystemClock, Duration::from_millis(200)) {
            Waited::Bytes(bytes) => decoder.push(&bytes, std::time::SystemTime::now()),
            Waited::Timeout => decoder.idle(),
            Waited::Closed => break Ok(()),
        };
        let mut attach = None;
        let mut quit = false;
        for read in reads {
            let s = lock(shared);
            let rows = s.model.rows();
            let cmd = ui::on_key(read.event, &mut cursor, &rows, s.connected);
            drop(rows);
            drop(s);
            // A notice stays until the next key.
            notice = None;
            match cmd {
                Cmd::None => {}
                Cmd::Help => help = !help,
                Cmd::Quit if help => help = false,
                Cmd::Quit => {
                    quit = true;
                    break;
                }
                Cmd::Refused(why) => {
                    notice = Some(why.to_string());
                    // As for an accepted one: what came after the key in this read is dropped, a sequence the
                    // decoder holds (a lone Esc) and anything still waiting in the terminal too.
                    decoder = Decoder::new(keys.clone());
                    term::flush();
                    break;
                }
                Cmd::Attach { address, observe } => {
                    // The keys after it in this read belong to the agent, never to the board: dropped. The core
                    // the row was on is kept, and checked again just before the takeover.
                    attach = Some((address, observe, lock(shared).core.clone()));
                    break;
                }
            }
        }
        if quit {
            break Ok(());
        }
        if let Some((address, observe, core)) = attach {
            decoder = Decoder::new(keys.clone());
            match attach_one(board, &address, observe, core, input) {
                Ok((back, said)) => {
                    input = back;
                    notice = said;
                }
                Err(e) => break Err(e),
            }
        }
    };
    out(LEAVE);
    result
}

/// One attach, the board's terminal handed over and taken back (decision 6).
fn attach_one(
    board: &Board,
    address: &str,
    observe: bool,
    core: Option<String>,
    input: Box<dyn input::Input>,
) -> Res<(Box<dyn input::Input>, Option<String>)> {
    let Board {
        shared,
        hc,
        attach_env,
        ctx,
        ticks,
        mode,
        ..
    } = *board;
    // Still the core the row was chosen on, still live, the row still listed: else nothing is attached. (`hc attach`
    // names a terminal by address only, so a core replaced between this check and its start is a residual.)
    {
        let s = lock(shared);
        if let Err(why) = attach_check(&s, address, core.as_deref()) {
            return Ok((input, Some(why.to_string())));
        }
    }
    let since = ticks.now_ms();
    lock(shared).watching_since = Some(since);
    // What was typed after the key, before the attach takes the terminal, is nobody's.
    term::flush();
    // Raw mode and mouse reports off, the board's signal handlers put back.
    drop(input);
    out(LEAVE);
    let mut args = vec![
        "attach".to_string(),
        address.to_string(),
        "--history".into(),
        HISTORY.into(),
    ];
    if observe {
        args.push("--observe".into());
    }
    // Interrupts stay ignored until the terminal is the board's again: one at the handback would end the board in
    // the attach's mode.
    let quiet = term::quiet();
    let code = spawn::attached_exact(hc, &args, attach_env);
    // Whatever was typed into the attach and not read (keys at ctrl+\) is nobody's either.
    term::flush();
    // The board's drawing mode, whatever the attach left (one killed in raw mode leaves raw mode), so the board's
    // setup saves the right mode to restore when it ends.
    mode.restore();
    drop(quiet);
    let input = input::open(&ctx.env);
    out(ENTER);
    let now = ticks.now_ms();
    let mut s = lock(shared);
    if seen_after(&code, core.as_deref(), s.core.as_deref()) {
        s.model.mark_seen(address);
    }
    let mut said = s
        .lost_secs(since, now)
        .map(|secs| format!("feed lost {secs} s while you were away"));
    s.watching_since = None;
    if !matches!(code, Ok(0)) && said.is_none() {
        said = Some(match code {
            Ok(n) => format!("the attach ended with {n}"),
            Err(_) => "the attach did not start".to_string(),
        });
    }
    Ok((input, said))
}

/// Whether a takeover of `address` chosen on `core` may start now.
fn attach_check(s: &Shared, address: &str, core: Option<&str>) -> Result<(), &'static str> {
    if !s.connected {
        return Err("the feed is down: wait until it is back");
    }
    if core.is_none() || s.core.as_deref() != core {
        return Err("the core changed: choose again");
    }
    if !s.model.rows().iter().any(|(_, t)| t.address == address) {
        return Err("that agent is gone");
    }
    Ok(())
}

/// Whether coming back from an attach counts as having seen the row: only when the attach ran, on the core the
/// row was on.
fn seen_after(code: &std::io::Result<i32>, before: Option<&str>, after: Option<&str>) -> bool {
    code.is_ok() && before.is_some() && before == after
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_takeover_starts_only_on_the_core_and_row_that_were_chosen() {
        let mut s = Shared {
            connected: true,
            core: Some("a".into()),
            ..Shared::default()
        };
        s.model.apply_line(
            r#"{"channel":null,"seq":0,"terminals":[{"address":"t1","state":"live","status":{"app":"claude","state":"working"},"turn":0,"labels":{}}]}"#,
            0,
        );
        assert_eq!(attach_check(&s, "t1", Some("a")), Ok(()));
        assert!(
            attach_check(&s, "t1", Some("b")).is_err(),
            "core b's t1 is another agent"
        );
        assert!(attach_check(&s, "t1", None).is_err());
        assert!(attach_check(&s, "t2", Some("a")).is_err(), "gone");
        s.connected = false;
        assert!(attach_check(&s, "t1", Some("a")).is_err(), "down");
    }

    #[test]
    fn a_row_is_seen_only_after_an_attach_that_ran_on_the_same_core() {
        let ran: std::io::Result<i32> = Ok(0);
        let killed: std::io::Result<i32> = Ok(137);
        let failed: std::io::Result<i32> = Err(std::io::ErrorKind::NotFound.into());
        assert!(seen_after(&ran, Some("a"), Some("a")));
        assert!(
            seen_after(&killed, Some("a"), Some("a")),
            "it ran, and the person was there"
        );
        assert!(!seen_after(&failed, Some("a"), Some("a")), "never shown");
        assert!(
            !seen_after(&ran, Some("a"), Some("b")),
            "another core's terminal now"
        );
        assert!(!seen_after(&ran, None, None));
    }

    #[test]
    fn the_core_id_comes_from_server_status() {
        let status = r#"{"core":{"id":"a5a828bb93dc98f8721875a7ab6fd707","name":"hawk"},"finished":0,"live":0,"pid":7,"uptime_ms":12,"version":"0.1.22"}"#;
        assert_eq!(
            core_id(status).as_deref(),
            Some("a5a828bb93dc98f8721875a7ab6fd707")
        );
        assert_eq!(core_id("{}"), None);
        assert_eq!(core_id("not json"), None);
    }

    #[test]
    fn feed_guard_takes_only_its_own_shape() {
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(guard_main(&s(&["feed-guard"])), None);
        assert_eq!(guard_main(&s(&["feed-guard", "hc", "events"])), None);
        assert_eq!(guard_main(&s(&["board"])), None);
    }
}
