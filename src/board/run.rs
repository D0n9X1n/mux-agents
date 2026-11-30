//! The board on a real terminal: the supervisor's thread and the key loop; and `take`, the takeover across the exec
//! boundary (spec A decisions 2, 3, 6, as shrunk by the PM). The board never attaches in its own process: on Enter or
//! `p` it ends its feed, gives the terminal back, and becomes `mux-agent take` (Unix exec), which checks the core,
//! runs `hc attach`, puts the terminal back as it found it, and becomes `mux-agent board` again with what the board
//! carries (`Resume`). Windows has no exec: the board's own process ends everything first, runs the same take, then
//! starts a new board from nothing.

use std::ffi::OsString;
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
use crate::sidebar::keys::{Decoder, Event, Keymap};
use crate::spawn::{self, Got, Streamed};

/// How long one start, status or get call may take.
const CALL: Duration = Duration::from_secs(15);
/// Scrollback an attach shows first.
const HISTORY: &str = "2000";

type OsEnv = Vec<(OsString, OsString)>;

/// The default core through `hc` and its events through the guard.
pub struct HcSource {
    pub hc: PathBuf,
    pub exe: PathBuf,
    pub env: OsEnv,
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

    /// The terminal's mode at a start, put back at the end: `take` saves it before `hc attach` and puts it back after,
    /// so an attach killed in raw mode leaves nothing behind for the next board to save.
    pub struct Mode(Option<libc::termios>);

    pub fn mode() -> Mode {
        // SAFETY: a zeroed termios for tcgetattr to fill; read only when it succeeds.
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: stdin and a live termios.
        let ok = unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut t) } == 0;
        Mode(ok.then_some(t))
    }

    /// The mode the board draws in: on Unix the one it started in.
    pub fn drawing(start: &Mode) -> Option<Mode> {
        Some(Mode(start.0))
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
        ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, FlushConsoleInputBuffer,
        GetConsoleMode, GetConsoleScreenBufferInfo, GetStdHandle, STD_INPUT_HANDLE,
        STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetConsoleMode,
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

    /// The console's input and output modes when the board started, put back when the board ends or hands the terminal to a takeover.
    pub struct Mode([Option<CONSOLE_MODE>; 2]);

    pub fn mode() -> Mode {
        let read = |std| {
            let mut m: CONSOLE_MODE = 0;
            // SAFETY: the process's own handle and a live mode.
            (unsafe { GetConsoleMode(GetStdHandle(std), &mut m) } != 0).then_some(m)
        };
        Mode([read(STD_INPUT_HANDLE), read(STD_OUTPUT_HANDLE)])
    }

    /// The mode the board draws in, set now: output processed with virtual-terminal processing on (its frames are
    /// escape sequences, which need both), the input mode as it started. None when the console refuses it.
    pub fn drawing(start: &Mode) -> Option<Mode> {
        let [input, output] = start.0;
        let output = output? | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
        // SAFETY: the process's own output handle and a mode for it.
        if unsafe { SetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), output) } == 0 {
            return None;
        }
        Some(Mode([input, Some(output)]))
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

    // The handler while an attach runs: Ctrl-C and Ctrl-Break end the attach, never what started it.
    unsafe extern "system" fn swallow(event: u32) -> windows_sys::core::BOOL {
        (event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT).into()
    }

    /// Ctrl-C and Ctrl-Break swallowed by this process's own handler while an attach runs; the process's Ctrl-C flag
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
/// After `hc attach`, whatever its end: the terminal-emulator modes an attach killed before its own cleanup can leave
/// on (focus reports, bracketed paste, mouse reports, the kitty keyboard stack, modifyOtherKeys, the alternate
/// screen, a hidden cursor, colors). A terminal that knows none of them ignores them.
const RESET: &str = "\u{1b}[?1004l\u{1b}[?2004l\u{1b}[?1000l\u{1b}[?1002l\u{1b}[?1003l\u{1b}[?1006l\u{1b}[<99u\u{1b}[>4;0m\u{1b}[0m\u{1b}[?1049l\u{1b}[?25h";

fn out(text: &str) {
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(text.as_bytes());
    let _ = o.flush();
}

fn lock(shared: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|p| p.into_inner())
}

/// What a board carries to the next across a takeover: the row selected, the turns this board saw, the row the owner
/// is coming back from (seen at the next board's first snapshot), the core all of it was on, and a notice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resume {
    pub select: Option<String>,
    pub seen: Vec<(String, u64)>,
    pub back: Option<String>,
    pub core: Option<String>,
    pub notice: Option<String>,
    /// The registered session the board shows (`board <name>`), so the next board shows it too.
    pub session: Option<String>,
}

impl Resume {
    /// As the board's hidden values: `-Select`, `-Seen t1=3,t4=1`, `-Back`, `-Core`, `-Notice`, `-Session`.
    pub fn to_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        let mut put = |name: &str, value: Option<String>| {
            if let Some(v) = value {
                args.push(format!("-{name}"));
                args.push(v);
            }
        };
        put("Select", self.select.clone());
        let seen: Vec<String> = self.seen.iter().map(|(a, t)| format!("{a}={t}")).collect();
        put("Seen", (!seen.is_empty()).then(|| seen.join(",")));
        put("Back", self.back.clone());
        put("Core", self.core.clone());
        put("Notice", self.notice.clone());
        put("Session", self.session.clone());
        args
    }

    pub fn from_request(request: &Request) -> Resume {
        let value = |name| request.value(name).map(str::to_string);
        let seen = request
            .value("Seen")
            .unwrap_or("")
            .split(',')
            .filter_map(|pair| {
                let (a, t) = pair.split_once('=')?;
                Some((a.to_string(), t.parse().ok()?))
            })
            .collect();
        Resume {
            select: value("Select"),
            seen,
            back: value("Back"),
            core: value("Core"),
            notice: value("Notice"),
            session: value("Session"),
        }
    }
}

/// How one board run ended.
enum Ended {
    Quit,
    /// Take over `address` (only watch it with `observe`); the board's feed is ended and the terminal given back.
    Take {
        address: String,
        observe: bool,
        resume: Resume,
    },
}

/// What one board run needs from the process.
struct Setup<'a> {
    ctx: &'a Ctx,
    hc: &'a Path,
    env: &'a OsEnv,
    look: Look,
    keys: &'a Keymap,
}

/// Whether the board's own pane `pane` is in session `s` and the server finds that session marked with its own core
/// (the lookup's rule, compared inside the server: `open::probe_pane` and the session-local mark). Never outside a pane.
fn in_session(ctx: &Ctx, pane: &str, s: &crate::session::Session) -> bool {
    let core = s.core.as_deref().unwrap_or_default();
    let (Some(probe), Some(mark)) = (
        crate::session::open::probe_pane(pane, &s.name, core),
        crate::session::open::mark_pane(pane),
    ) else {
        return false;
    };
    let run = |args: Vec<std::ffi::OsString>| {
        let args: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        crate::mux::native(ctx, &args, true)
            .ok()
            .filter(|o| o.code == 0)
            .map(|o| o.stdout.into_bytes())
    };
    crate::session::open::lookup(run(probe).as_deref(), run(mark).as_deref(), cfg!(windows))
        .is_ok_and(|(_, ours)| ours)
}

/// `mux-agent board [<name>]`: a core's agents (a session's, or the default core's), live, until `q` or Esc. Needs a terminal on stdin and stdout.
pub fn board(ctx: &Ctx, request: &Request) -> Res<Map<String, Value>> {
    use std::io::IsTerminal;
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal())
        || crate::paint::dumb(&ctx.env)
    {
        return refuse(2, "usage", "board needs a terminal");
    }
    // Found on PATH; its version checked with no HC_* at all.
    let hc = crate::hc::locate(ctx)?;
    let bare = hcenv::default_env_os(std::env::vars_os());
    if !spawn::captured_env(&hc, &["--version"], CALL, &bare)
        .is_ok_and(|out| out.code == 0 && crate::hc::version_ok(&out.stdout))
    {
        return refuse(1, "hc", crate::hc::INSTALL);
    }
    // The core the board shows (spec B decision 1): `board <name>` (or the session a takeover carried), else the
    // session this pane is in when the server finds it marked with its core, else `default`; every inherited HC_*
    // dropped and only that session's set. Its core is started once and must answer with its registered id.
    let mut resume = Resume::from_request(request);
    let name = request
        .positional
        .first()
        .cloned()
        .or_else(|| resume.session.clone());
    let registered = crate::session::list(&ctx.state_root)?;
    let pane = ctx.env.get("TMUX_PANE").unwrap_or("").to_string();
    let marked = |s: &crate::session::Session| in_session(ctx, &pane, s);
    let status = |env: &[(std::ffi::OsString, std::ffi::OsString)]| {
        let _ = spawn::captured_start(&hc, &["server", "start"], CALL, env);
        spawn::captured_env(&hc, &["server", "status", "--json"], CALL, env)
            .ok()
            .filter(|o| o.code == 0)
            .map(|o| o.stdout)
    };
    let (env, session) = match hcenv::resolve(
        name.as_deref(),
        &registered,
        &marked,
        status,
        std::env::vars_os(),
    ) {
        Ok(chosen) => chosen,
        Err(why) => return refuse(1, "session", &why),
    };
    resume.session = session;
    let setup = Setup {
        ctx,
        hc: &hc,
        env: &env,
        look: Look {
            color: crate::paint::color_on(&ctx.env, true),
            ascii: crate::paint::ascii(&ctx.env),
        },
        keys: &Keymap::default(),
    };
    // Unix: one board per process; a takeover becomes `take` (exec), which becomes a board again, so nothing of
    // this one goes on.
    #[cfg(unix)]
    {
        let (ended, data) = run_board(&setup, &resume)?;
        let Ended::Take {
            address,
            observe,
            resume: carried,
        } = ended
        else {
            return Ok(data);
        };
        let mut args = vec![
            "take".to_string(),
            address,
            if observe { "1" } else { "0" }.to_string(),
            carried.core.clone().unwrap_or_default(),
            "--".to_string(),
        ];
        args.extend(carried.to_args());
        let _ = spawn::replace(&ctx.exe, &args);
        Err(crate::error::Refusal::internal(
            "the takeover could not start",
        ))
    }
    // Windows has no exec: each board is ended completely, the takeover runs, and a new board starts from nothing.
    #[cfg(windows)]
    {
        let mut resume = resume;
        loop {
            let (ended, data) = run_board(&setup, &resume)?;
            let Ended::Take {
                address,
                observe,
                resume: carried,
            } = ended
            else {
                return Ok(data);
            };
            resume = take_once(&hc, &env, &address, observe, carried);
        }
    }
}

/// One board, set up from nothing and ended completely: its feed, its terminal, its keys.
fn run_board(setup: &Setup, resume: &Resume) -> Res<(Ended, Map<String, Value>)> {
    let Setup {
        ctx,
        hc,
        env,
        look,
        keys,
    } = *setup;
    let start = term::mode();
    let Some(drawing) = term::drawing(&start) else {
        return refuse(2, "usage", "board needs a terminal it can draw on");
    };
    let Some(mut input) = input::open_strict(&ctx.env) else {
        start.restore();
        return refuse(2, "usage", "board needs a terminal it can read");
    };
    // Back from a takeover: whatever was typed during the handback is nobody's.
    if resume.back.is_some() || resume.notice.is_some() {
        term::flush();
    }
    let source = HcSource {
        hc: hc.to_path_buf(),
        exe: ctx.exe.clone(),
        env: env.clone(),
    };
    let mut supervisor = Supervisor::new(Box::new(source));
    supervisor.carry(
        resume.core.clone(),
        resume.seen.clone(),
        resume.back.clone(),
    );
    let shared = supervisor.shared.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = stop.clone();
        std::thread::spawn(move || supervisor.run(&WallTicks::new(), &stop))
    };
    let ticks = WallTicks::new();
    out(ENTER);
    let mut decoder = Decoder::new(keys.clone());
    let mut cursor = Cursor::at(resume.select.clone());
    let mut help = false;
    let mut notice = resume.notice.clone();
    let ended = loop {
        // Draw.
        {
            let mut s = lock(&shared);
            let bell = ui::bells(s.model.take_alerts().len());
            if let Some((old, new)) = s.core_changed.take() {
                let changed = format!(
                    "the core changed: {} is now {}",
                    old.chars().take(8).collect::<String>(),
                    new.chars().take(8).collect::<String>()
                );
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
            out(&format!("{bell}{}", ui::frame(&lines)));
        }
        // One wait for keys.
        let reads = match input.wait(&SystemClock, Duration::from_millis(200)) {
            Waited::Bytes(bytes) => decoder.push(&bytes, std::time::SystemTime::now()),
            Waited::Timeout => decoder.idle(),
            Waited::Closed => break Ended::Quit,
        };
        let mut take = None;
        let mut quit = false;
        for read in reads {
            let (cmd, carried) = decide(&lock(&shared), read.event, &mut cursor);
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
                    // What came after the key in this read is dropped, a sequence the decoder holds (a lone Esc)
                    // and anything still waiting in the terminal too.
                    decoder = Decoder::new(keys.clone());
                    term::flush();
                    break;
                }
                Cmd::Attach { address, observe } => {
                    // The keys after it are the agent's or nobody's: the board reads no more.
                    // The next board shows the same session as this one.
                    take = carried.map(|mut next| {
                        next.session = resume.session.clone();
                        (address, observe, next)
                    });
                    break;
                }
            }
        }
        if quit {
            break Ended::Quit;
        }
        if let Some((address, observe, resume)) = take {
            break Ended::Take {
                address,
                observe,
                resume,
            };
        }
    };
    // Everything ends before anything else runs: the feed (guard and `hc events` gone, reader joined), the keys,
    // the screen, the mode.
    stop.store(true, Ordering::SeqCst);
    let _ = thread.join();
    drop(input);
    out(LEAVE);
    let _ = drawing;
    start.restore();
    term::flush();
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
    Ok((ended, data))
}

/// One key on one state of the feed: the command, and for an attach what the takeover carries, the core id
/// included, read from that same state (never a core the feed reached after the key was authorized).
fn decide(s: &Shared, event: Event, cursor: &mut Cursor) -> (Cmd, Option<Resume>) {
    let rows = s.model.rows();
    let cmd = ui::on_key(event, cursor, &rows, s.connected);
    drop(rows);
    let carried = match &cmd {
        Cmd::Attach { address, .. } => Some(Resume {
            select: Some(address.clone()),
            seen: s.model.seen_list(),
            back: None,
            core: s.core.clone(),
            notice: None,
            session: None,
        }),
        _ => None,
    };
    (cmd, carried)
}

/// Whether `take` may attach `address`: the core still the one the row was chosen on, the terminal still live.
fn take_check(status: Option<&str>, get: Option<&str>, core: &str) -> Result<(), &'static str> {
    if core.is_empty() || status.and_then(core_id).as_deref() != Some(core) {
        return Err("the core changed: choose again");
    }
    let live = get
        .and_then(|g| serde_json::from_str::<Value>(g.trim()).ok())
        .is_some_and(|v| v["state"] == "live");
    if !live {
        return Err("that agent is gone");
    }
    Ok(())
}

/// The takeover itself, in a process with no board in it: the check, `hc attach`, the terminal put back as it was
/// found. What the next board carries.
fn take_once(hc: &Path, env: &OsEnv, address: &str, observe: bool, mut resume: Resume) -> Resume {
    // Interrupts reach the attach (raw, as keys), never this process, from before the checks until the terminal is
    // put back: a Ctrl-C while `hc get` is slow does not end the takeover.
    let _quiet = term::quiet();
    let ok = |out: std::io::Result<spawn::Out>| out.ok().filter(|o| o.code == 0).map(|o| o.stdout);
    let status = ok(spawn::captured_env(
        hc,
        &["server", "status", "--json"],
        CALL,
        env,
    ));
    let get = ok(spawn::captured_env(
        hc,
        &["get", address, "--json"],
        CALL,
        env,
    ));
    let core = resume.core.clone().unwrap_or_default();
    if let Err(why) = take_check(status.as_deref(), get.as_deref(), &core) {
        // Typed during the checks: nobody's. Dropped here, not by the next board, which may never start.
        term::flush();
        resume.notice = Some(why.to_string());
        return resume;
    }
    let mut args = vec![
        "attach".to_string(),
        address.to_string(),
        "--history".into(),
        HISTORY.into(),
    ];
    if observe {
        args.push("--observe".into());
    }
    let mode = term::mode();
    // Typed during the checks: nobody's, not the attach's.
    term::flush();
    let code = spawn::attached_exact(hc, &args, env);
    out(RESET);
    mode.restore();
    term::flush();
    match code {
        Ok(0) => resume.back = Some(address.to_string()),
        Ok(n) => {
            resume.back = Some(address.to_string());
            resume.notice = Some(format!("the attach ended with {n}"));
        }
        Err(_) => resume.notice = Some("the attach did not start".to_string()),
    }
    resume
}

/// `mux-agent take <address> <observe 0|1> <core> -- <board values>`: hidden; the takeover, then a board again
/// (Unix: exec). `None` for anything else.
#[cfg(unix)]
pub fn take_main(args: &[String]) -> Option<i32> {
    let [verb, address, observe, core, dash, rest @ ..] = args else {
        return None;
    };
    if verb != "take" || dash != "--" {
        return None;
    }
    let carried = parse_resume(rest);
    // The carried session's own core (its record), else the default core; every inherited HC_* dropped.
    let session = carried.session.as_deref().and_then(|name| {
        let env = crate::ctx::Env::from_os(std::env::vars_os());
        let root = crate::state::root::root(&env, crate::state::root::HOST).ok()?;
        crate::session::read(&root, name).ok().flatten()
    });
    let env = hcenv::env_of(session.as_ref(), std::env::vars_os());
    let path = env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.to_string_lossy().into_owned())
        .unwrap_or_default();
    let found = crate::hc::INSTALL_NAMES
        .iter()
        .find_map(|name| crate::mux::find_on_path(name, &path));
    let exe = std::env::current_exe().ok()?;
    let mut resume = carried;
    resume.core = Some(core.clone());
    let resume = match found {
        Some(hc) => take_once(&hc, &env, address, observe == "1", resume),
        None => Resume {
            notice: Some("hc is not on PATH".into()),
            ..resume
        },
    };
    let mut board = vec!["board".to_string()];
    board.extend(resume.to_args());
    let _ = spawn::replace(&exe, &board);
    eprintln!("mux-agent: the board could not start again");
    Some(1)
}

/// The board values `take` was given, back as a `Resume`.
#[cfg(unix)]
fn parse_resume(rest: &[String]) -> Resume {
    let mut resume = Resume::default();
    let mut it = rest.iter();
    while let (Some(name), Some(value)) = (it.next(), it.next()) {
        match name.as_str() {
            "-Select" => resume.select = Some(value.clone()),
            "-Seen" => {
                resume.seen = value
                    .split(',')
                    .filter_map(|p| {
                        let (a, t) = p.split_once('=')?;
                        Some((a.to_string(), t.parse().ok()?))
                    })
                    .collect()
            }
            "-Back" => resume.back = Some(value.clone()),
            "-Core" => resume.core = Some(value.clone()),
            "-Notice" => resume.notice = Some(value.clone()),
            "-Session" => resume.session = Some(value.clone()),
            _ => {}
        }
    }
    resume
}

#[cfg(windows)]
pub fn take_main(_: &[String]) -> Option<i32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn take_attaches_only_on_the_chosen_core_and_a_live_terminal() {
        let a = r#"{"core":{"id":"a"}}"#;
        let b = r#"{"core":{"id":"b"}}"#;
        let live = r#"{"address":"t1","state":"live"}"#;
        let gone = r#"{"address":"t1","state":"finished"}"#;
        assert_eq!(take_check(Some(a), Some(live), "a"), Ok(()));
        assert_eq!(
            take_check(Some(b), Some(live), "a"),
            Err("the core changed: choose again")
        );
        assert_eq!(
            take_check(None, Some(live), "a"),
            Err("the core changed: choose again")
        );
        assert_eq!(
            take_check(Some(a), Some(live), ""),
            Err("the core changed: choose again")
        );
        assert_eq!(
            take_check(Some(a), Some(gone), "a"),
            Err("that agent is gone")
        );
        assert_eq!(take_check(Some(a), None, "a"), Err("that agent is gone"));
    }

    #[test]
    fn what_a_board_carries_survives_the_exec_boundary() {
        let resume = Resume {
            select: Some("t1".into()),
            seen: vec![("t1".into(), 3), ("t4".into(), 1)],
            back: Some("t1".into()),
            core: Some("abc".into()),
            notice: Some("the attach ended with 137".into()),
            session: Some("eng".into()),
        };
        let args = resume.to_args();
        assert_eq!(
            args,
            [
                "-Select",
                "t1",
                "-Seen",
                "t1=3,t4=1",
                "-Back",
                "t1",
                "-Core",
                "abc",
                "-Notice",
                "the attach ended with 137",
                "-Session",
                "eng"
            ]
        );
        #[cfg(unix)]
        assert_eq!(parse_resume(&args), resume);
        assert_eq!(Resume::default().to_args(), Vec::<String>::new());
    }

    // The key and what the takeover carries are read from one state: an attach on core b's row never carries
    // another core's id.
    #[test]
    fn an_attach_carries_the_core_its_row_was_chosen_on() {
        let mut s = Shared::default();
        let snapshot = r#"{"channel":null,"seq":0,"terminals":[{"address":"t1","name":"a","cwd":"/tmp","state":"live","status":{"app":"claude","state":"idle"},"turn":2,"labels":{}}]}"#;
        assert_eq!(
            s.model.apply_line(snapshot, 0),
            crate::board::model::Step::Applied
        );
        s.model.mark_seen("t1");
        s.connected = true;
        s.core = Some("core-b".into());
        let mut cursor = Cursor::at(None);
        let (cmd, resume) = decide(&s, Event::Enter, &mut cursor);
        assert_eq!(
            cmd,
            Cmd::Attach {
                address: "t1".into(),
                observe: false
            }
        );
        assert_eq!(
            resume,
            Some(Resume {
                select: Some("t1".into()),
                seen: vec![("t1".into(), 2)],
                back: None,
                core: Some("core-b".into()),
                notice: None,
                session: None,
            })
        );
        let (cmd, resume) = decide(&s, Event::Down, &mut cursor);
        assert_eq!((cmd, resume), (Cmd::None, None));
    }
}
