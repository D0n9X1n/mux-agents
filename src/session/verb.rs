//! `mux-agent open` (R10, spec B decisions 7 and 8): the workspace of a folder, or a session by name, opened on the
//! caller's multiplexer server, made when missing. Every hc and multiplexer call goes through a `Host`, so the rules
//! here are tested against a recording one.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::ctx::Ctx;
use crate::error::{Res, refuse};
use crate::session::open::{self, Found};
use crate::session::panes::Launch;
use crate::session::workspace::{self, Known, Plan};
use crate::session::{self as registry, Session, hcenv, mark::Spec};

/// What `open` needs from the world: the one multiplexer server it works on, the registered cores, the spec folder.
pub trait Host {
    /// `<mux> -u -S <socket> [-N] <args>`: `start` only for the call that may start the server (the session's create);
    /// every other call carries `-N`. The exit code and stdout, or None when it did not run.
    fn mux(&self, args: &[OsString], start: bool) -> Option<(i32, Vec<u8>)>;
    /// Whether the server's socket is there (a server that was killed removes it).
    fn server_up(&self) -> bool;
    /// The server's socket, as its panes see it: the path given, or for a default server named by label the path that
    /// server reports once it runs; None while it cannot be read.
    fn socket(&self) -> Option<String>;
    /// Whether a server answers at the recorded `socket`.
    fn server_up_at(&self, socket: &str) -> bool;
    /// One bounded `hc server start --json` of `core` with only that core's environment: its output.
    fn start_core(&self, core: &str) -> Option<String>;
    /// Whether no hc state folder and no socket of `core` exists.
    fn core_free(&self, core: &str) -> bool;
    /// Writes `spec` as a private file at its token's path under the state root: that path.
    fn write_spec(&self, spec: &Spec) -> Res<PathBuf>;
    fn nonce(&self) -> Res<String>;
    /// A Windows server: CRLF line ends, Windows names.
    fn windows(&self) -> bool;
    /// The multiplexer binary's version gate: run once, after the core check and before any multiplexer call.
    fn ready(&self) -> Res<()>;
}

/// How the caller gets to the session: attach (a client outside the server, given these arguments) or switched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    Attach(Vec<OsString>),
    Switched,
}

/// What `open` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub name: String,
    pub folder: Option<PathBuf>,
    pub core: String,
    pub created: bool,
    pub notice: Option<String>,
    pub opened: Opened,
}

fn now_ms(ctx: &Ctx) -> u64 {
    ctx.clock
        .now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Whether two socket paths name the same socket: equal, or equal once their folders are resolved (macOS `/tmp` is a
/// link, and rmux reports the resolved path).
fn same_socket(a: &str, b: &str) -> bool {
    let real = |s: &str| {
        let p = Path::new(s);
        let (dir, file) = (p.parent()?, p.file_name()?);
        std::fs::canonicalize(dir).ok().map(|d| d.join(file))
    };
    a == b || matches!((real(a), real(b)), (Some(x), Some(y)) if x == y)
}

/// `open [<name>]` in `folder` (canonical) on `host`'s server, from inside a pane of it (`inside`: switch) or not
/// (attach). The session is chosen by `workspace::plan`; a new one is registered with its folder and a fresh core.
/// Its core is started and checked before any multiplexer call; then, under its op lock, the server is asked whether
/// the session is there and ours, and it is made when missing.
pub fn open_with(
    ctx: &Ctx,
    host: &dyn Host,
    name: Option<&str>,
    folder: &Path,
    inside: bool,
    exe: &str,
) -> Res<Reply> {
    if !registry::is_folder(folder) {
        return refuse(2, "usage", "the folder is not a canonical absolute path");
    }
    // The folder reaches tmux as `-c`, which it reads as a format: refused here, before any core starts or anything is
    // registered.
    let Some(text) = folder.to_str() else {
        return refuse(2, "usage", "the folder is not UTF-8");
    };
    if let Err(why) = crate::session::quote::mux_value(text) {
        return refuse(2, "usage", why);
    }
    // Where the session's core will live must be known before any core starts.
    if let Err(why) = core_location(&ctx.env, host.windows()) {
        return refuse(1, "session", why);
    }
    // Every other value the create passes to the multiplexer, checked here too: none may refuse after a core started.
    precheck(ctx, exe, host.windows())?;
    let root = ctx.state_root.clone();
    // The plan and a new registration under one hold of the registry lock: a workspace another open registered just
    // before is seen, reused for the same folder, and never claimed twice.
    let (name, notice, made) = crate::agents::lock(ctx, &registry::registry_lock(&root), || {
        let registered = registry::list(&root)?;
        let known: Vec<Known<'_>> = registered
            .iter()
            .map(|s| Known {
                name: &s.name,
                folder: s.folder.as_deref(),
            })
            .collect();
        let plan = match workspace::plan(name, folder, &known) {
            Ok(plan) => plan,
            Err(why) => return refuse(2, "usage", why),
        };
        match plan {
            Plan::Open(n) => Ok((n, None, None)),
            Plan::OpenElsewhere(n, f) => {
                let notice = workspace::elsewhere(&n, &f);
                Ok((n, Some(notice), None))
            }
            Plan::Make(n) => {
                let session = registry::register_locked(
                    ctx,
                    &n,
                    Some(folder),
                    now_ms(ctx),
                    &registered,
                    |core| host.core_free(core),
                    |core, _| {
                        host.start_core(core)
                            .ok_or_else(|| "the new core did not start".to_string())
                    },
                )?;
                Ok((n, None, Some(session)))
            }
        }
    })?;
    crate::agents::lock(ctx, &registry::op_lock(&root, &name), || {
        // The record as it is now, read under the op lock: another opener may have made this session meanwhile.
        let Some(now) = registry::read(&root, &name)? else {
            return refuse(1, "session", "that session is not registered");
        };
        let session = match &made {
            // Made by this call: still this call's core, or another open registered the name again.
            Some(s) if now.core == s.core && now.core_id == s.core_id => now,
            Some(_) => {
                return refuse(
                    1,
                    "session",
                    "another open registered this session meanwhile",
                );
            }
            None => {
                let s = now;
                // The registered core, started if it is not running, must still be the one registered.
                let status = host.start_core(s.core.as_deref().unwrap_or_default());
                if let Err(why) = hcenv::check_core(&s, status.as_deref(), &registry::list(&root)?)
                {
                    return refuse(1, "session", &why);
                }
                s
            }
        };
        let core = session.core.clone().unwrap_or_default();
        // The core is checked; only now is the multiplexer touched.
        host.ready()?;
        let found = lookup(host, &name, &core)?;
        // The recorded server, or none recorded. A host whose socket cannot be read yet (a default server that is not
        // running) is the recorded one only when the recorded server is down too: one that still runs holds it.
        let same = match (session.mux_socket.as_deref(), host.socket()) {
            (None, _) => true,
            (Some(recorded), Some(here)) => same_socket(recorded, &here),
            (Some(recorded), None) => !host.server_up_at(recorded),
        };
        let created = match open::found(found, same) {
            Found::Refused(why) => return refuse(1, "session", why),
            Found::Ours => false,
            Found::Create => {
                create(ctx, host, &session, folder, exe)?;
                true
            }
        };
        let opened = if inside {
            match host.mux(&open::switch(&name), false) {
                Some((0, _)) => Opened::Switched,
                _ => return refuse(1, "session", "the switch to the session failed"),
            }
        } else {
            Opened::Attach(open::attach(&name))
        };
        Ok(Reply {
            name: name.clone(),
            folder: session.folder.clone(),
            core,
            created,
            notice: notice.clone(),
            opened,
        })
    })
}

/// The state root and the program, as the create passes them to the multiplexer: the root a canonical absolute UTF-8
/// folder that passes `quote::mux_value` (its `-e` value) and the launch allowlist (the board's spec path in its
/// launch), and the program one the allowlist takes. Refused, with why, before any core starts.
fn precheck(ctx: &Ctx, exe: &str, windows: bool) -> Res<()> {
    let root = &ctx.state_root;
    if !registry::is_folder(root) {
        return refuse(
            2,
            "usage",
            "the state root is not a canonical absolute path",
        );
    }
    let Some(text) = root.to_str() else {
        return refuse(2, "usage", "the state root is not UTF-8");
    };
    if let Err(why) = crate::session::quote::mux_value(text) {
        return refuse(2, "usage", why);
    }
    if !crate::session::quote::allowed(text, windows) {
        return refuse(
            2,
            "usage",
            "the state root has a character a launch cannot hold",
        );
    }
    Launch::new(&[exe, "standby"], windows).or_else(|why| refuse(2, "usage", &why))?;
    Ok(())
}

/// `(exists, ours)` of session `name` on `host`'s server: none when the server is down; else the probe and the local
/// mark, compared inside the server (`open::lookup`). An answer that is not readable refuses.
fn lookup(host: &dyn Host, name: &str, core: &str) -> Res<(bool, bool)> {
    if !host.server_up() {
        return Ok((false, false));
    }
    let Some(probe) = open::probe(name, core) else {
        return refuse(1, "session", "the session or its core is not one");
    };
    let probe = host
        .mux(&probe, false)
        .filter(|(c, _)| *c == 0)
        .map(|(_, o)| o);
    let mark = host
        .mux(&open::mark(name), false)
        .filter(|(c, _)| *c == 0)
        .map(|(_, o)| o);
    open::lookup(probe.as_deref(), mark.as_deref(), host.windows())
        .or_else(|why| refuse(1, "session", why))
}

/// How many times the swap's check is read, and how long apart: at most a few seconds in all.
pub const SWAP_READS: u64 = 20;
pub const SWAP_EVERY: std::time::Duration = std::time::Duration::from_millis(100);

const REPLACED: &str =
    "the session's first pane was replaced before the board started in it; nothing was overwritten";

/// The multiplexer session of `session`, made: its first pane the bounded standby, in one sequence with the mark,
/// `remain-on-exit off` and the pane's token; every HC_* scrubbed from the server and the session (the session then
/// sets its core); the board's spec written for that pane; then the guarded swap to the board, checked inside the
/// server. The record gets the server's socket once the session is made, and the board's pane once the swap took.
fn create(ctx: &Ctx, host: &dyn Host, session: &Session, folder: &Path, exe: &str) -> Res<()> {
    let windows = host.windows();
    let name = &session.name;
    let core = session.core.as_deref().unwrap_or_default();
    let nonce = host.nonce()?;
    let utf8 = |p: &Path| p.to_str().map(str::to_string);
    // The recorded folder while it is there, else the folder `open` runs in.
    let cwd = session
        .folder
        .as_deref()
        .filter(|f| f.is_dir())
        .unwrap_or(folder);
    let (Some(cwd), Some(state)) = (utf8(cwd), utf8(&ctx.state_root)) else {
        return refuse(1, "session", "a folder is not UTF-8");
    };
    let standby =
        Launch::new(&[exe, "standby"], windows).or_else(|why| refuse(1, "session", &why))?;
    let location = core_location(&ctx.env, windows).or_else(|why| refuse(1, "session", why))?;
    let made = open::create_first(name, core, &cwd, &state, &standby, &nonce, &location)
        .or_else(|why| refuse(2, "usage", why))?;
    let pane = host
        .mux(&made, true)
        .filter(|(c, _)| *c == 0)
        .and_then(|(_, out)| open::pane_of(&out, windows));
    let Some(pane) = pane else {
        return refuse(1, "session", "the multiplexer did not make the session");
    };
    let Some(socket) = host.socket() else {
        return refuse(1, "session", "the server's socket cannot be read");
    };
    let mut record = session.clone();
    record.mux_socket = Some(socket.clone());
    registry::update(&ctx.state_root, &record)?;
    let run = |args: &[OsString]| host.mux(args, false);
    for scope in [None, Some((name.as_str(), core))] {
        let scrub =
            open::scrub_scope(scope, windows, run).or_else(|why| refuse(1, "session", &why))?;
        if !scrub.is_empty() && !matches!(host.mux(&scrub, false), Some((0, _))) {
            return refuse(1, "session", "the HC_ variables could not be cleared");
        }
    }
    let spec = Spec {
        nonce: nonce.clone(),
        pane: pane.clone(),
        socket,
        core: Some(core.to_string()),
        hc_socket: None,
        argv: vec![exe.to_string(), "board".to_string(), name.clone()],
    };
    let spec_path = host.write_spec(&spec)?;
    let Some(spec_path) = utf8(&spec_path) else {
        return refuse(1, "session", "the spec path is not UTF-8");
    };
    let board = Launch::new(&[exe, "mark", &nonce, &spec_path], windows)
        .or_else(|why| refuse(1, "session", &why))?;
    let Ok(swap) = open::swap(&pane, &standby, &nonce, &board) else {
        return refuse(1, "session", "the swap to the board cannot be built");
    };
    let swap: Vec<OsString> = swap.into_iter().map(OsString::from).collect();
    let Some(check) = open::took(&pane, &board, &nonce) else {
        return refuse(1, "session", "the swap check cannot be built");
    };
    // The swap runs once. Its check is read again, `SWAP_EVERY` apart, until it reads `1` or `SWAP_READS` reads have
    // all said no: a respawn can show a moment after the command that made it returns.
    let mut took = false;
    if host.mux(&swap, false).is_some_and(|(c, _)| c == 0) {
        for read in 0..SWAP_READS {
            if read > 0 {
                ctx.clock.sleep(SWAP_EVERY);
            }
            if host
                .mux(&check, false)
                .is_some_and(|(c, out)| c == 0 && open::swap_took(&out, windows))
            {
                took = true;
                break;
            }
        }
    }
    if !took {
        return refuse(1, "session", REPLACED);
    }
    record.ui_pane = Some(pane);
    registry::update(&ctx.state_root, &record)
}

/// `open -List`: every registered workspace (never `default`) with its folder, core and state, read only: the lookup
/// on `host`'s server and whether its folder is there. An answer that cannot be read shows the session as down.
pub fn list_with(ctx: &Ctx, host: &dyn Host) -> Res<Vec<serde_json::Value>> {
    host.ready()?;
    let mut rows = Vec::new();
    for s in registry::list(&ctx.state_root)? {
        let Some(core) = s.core.as_deref() else {
            continue;
        };
        let up = lookup(host, &s.name, core).is_ok_and(|(_, ours)| ours);
        let exists = s.folder.as_deref().map(|f| f.is_dir());
        rows.push(workspace::row(
            &s.name,
            s.folder.as_deref(),
            Some(core),
            workspace::state(exists, up),
        ));
    }
    Ok(rows)
}

pub const USAGE: &str = "usage: mux-agent open [<name>] [-Cwd <folder>] [-Socket <path>] [-Text] | open -List [-Socket <path>] [-Text]";

/// What a multiplexer call's bound may end: its whole tree (every call that starts no server), or only the client (the
/// create, which may start the server: on Windows a kill-on-close job would end rmux's daemon with the call).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    OutlivesTheCall,
    EndsWithTheCall,
}

/// The reach of a call that may (`start`) or may not start the server.
pub fn reach(start: bool) -> Reach {
    if start {
        Reach::OutlivesTheCall
    } else {
        Reach::EndsWithTheCall
    }
}

/// The one server `open` works on: a socket path (a pane's own, or `-Socket`), or the platform multiplexer's default
/// server named by its label, so the multiplexer resolves and checks its own socket folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Server {
    Path(String),
    Label,
}

/// The server arguments of every call: `-u`, the server (`-S <path>` or `-L default`), then `-N` unless the call may
/// start the server.
pub fn server_args(server: &Server, start: bool) -> Vec<String> {
    let mut out = vec!["-u".to_string()];
    match server {
        Server::Path(p) => out.extend(["-S".to_string(), p.clone()]),
        Server::Label => out.extend(["-L".to_string(), "default".to_string()]),
    }
    if !start {
        out.push("-N".into());
    }
    out
}

/// How long one multiplexer call, and one hc call, may take; an hc start keeps a longer budget.
const CALL: std::time::Duration = std::time::Duration::from_secs(15);
const START: std::time::Duration = std::time::Duration::from_secs(30);

/// The real host: one multiplexer server through its own binary (`-u -S <socket>`), hc through the session's own
/// environment only.
struct Real<'a> {
    ctx: &'a Ctx,
    bin: PathBuf,
    kind: crate::mux::Kind,
    server: Server,
}

/// The process environment without any `HC_*`.
fn no_hc() -> Vec<(OsString, OsString)> {
    std::env::vars_os()
        .filter(|(k, _)| !hcenv::is_hc(k))
        .collect()
}

impl Host for Real<'_> {
    fn mux(&self, args: &[OsString], start: bool) -> Option<(i32, Vec<u8>)> {
        let head = server_args(&self.server, start);
        let mut argv: Vec<&str> = head.iter().map(String::as_str).collect();
        for a in args {
            argv.push(a.to_str()?);
        }
        let out = match reach(start) {
            // The process environment as it is: the server started here takes it, and the scrub then clears HC_*.
            Reach::OutlivesTheCall => {
                let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
                crate::spawn::captured_start(&self.bin, &argv, CALL, &env)
            }
            Reach::EndsWithTheCall => crate::spawn::captured(&self.bin, &argv, CALL),
        };
        out.ok().map(|o| (o.code, o.stdout.into_bytes()))
    }

    fn server_up(&self) -> bool {
        matches!(
            self.mux(&["display-message".into(), "-p".into(), "1".into()], false),
            Some((0, _))
        )
    }

    fn socket(&self) -> Option<String> {
        match &self.server {
            Server::Path(p) => Some(p.clone()),
            Server::Label => {
                let (code, out) = self.mux(&open::socket_path(), false)?;
                let line = std::str::from_utf8(&out).ok()?.strip_suffix('\n')?;
                (code == 0 && !line.contains('\n'))
                    .then(|| canonical_socket(line).ok())
                    .flatten()
            }
        }
    }

    fn server_up_at(&self, socket: &str) -> bool {
        let at = Real {
            ctx: self.ctx,
            bin: self.bin.clone(),
            kind: self.kind,
            server: Server::Path(socket.to_string()),
        };
        at.server_up()
    }

    fn start_core(&self, core: &str) -> Option<String> {
        let hc = crate::hc::locate(self.ctx).ok()?;
        let session = Session {
            core: Some(core.to_string()),
            ..Session::default()
        };
        let env = hcenv::env_for(&session, std::env::vars_os());
        // One bounded start; whether it found the core running or started it, the status read after it decides.
        let _ = crate::spawn::captured_start(&hc, &["server", "start"], START, &env);
        crate::spawn::captured_env(&hc, &["server", "status", "--json"], CALL, &env)
            .ok()
            .filter(|o| o.code == 0)
            .map(|o| o.stdout)
    }

    fn core_free(&self, core: &str) -> bool {
        let env = crate::ctx::Env::from_os(no_hc());
        core_free_at(core, cfg!(windows), &env, &|p: &Path| {
            std::fs::symlink_metadata(p).is_ok()
        })
    }

    fn write_spec(&self, spec: &Spec) -> Res<PathBuf> {
        let root = &self.ctx.state_root;
        let Some(path) = crate::session::quote::spec_path(root, &spec.nonce) else {
            return refuse(1, "session", "the pane token is not one");
        };
        let specs = root.join("specs");
        #[cfg(unix)]
        crate::state::private_unix::private_dirs(root, &[&specs])?;
        #[cfg(windows)]
        crate::state::private_windows::private_dirs(&[&specs])?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        use std::io::Write;
        options
            .open(&path)
            .and_then(|mut f| f.write_all(spec.to_json().to_string().as_bytes()))?;
        Ok(path)
    }

    fn nonce(&self) -> Res<String> {
        Ok(crate::session::quote::nonce()?)
    }

    fn windows(&self) -> bool {
        cfg!(windows)
    }

    /// `<mux> -V` (which reaches no server), gated as every multiplexer use is.
    fn ready(&self) -> Res<()> {
        let version =
            crate::spawn::captured(&self.bin, &["-V"], std::time::Duration::from_secs(5)).ok();
        crate::mux::gate(self.kind, version.as_ref())
    }
}

/// `folder` as a canonical absolute path (Windows: without the `\\?\` canonicalize adds), or refused when it is not
/// there or not a folder.
fn canonical(folder: &Path) -> Res<PathBuf> {
    let Ok(real) = std::fs::canonicalize(folder) else {
        return refuse(2, "usage", "the folder does not exist");
    };
    if !real.is_dir() {
        return refuse(2, "usage", "-Cwd is not a folder");
    }
    #[cfg(windows)]
    if let Some(plain) = real.to_str().and_then(|r| r.strip_prefix(r"\\?\"))
        && !plain.starts_with(r"UNC\")
    {
        return Ok(PathBuf::from(plain));
    }
    Ok(real)
}

/// The multiplexer binary outside any pane: the platform's (tmux on macOS and Linux, rmux on Windows) on PATH. A
/// live-test build takes `MUX_AGENTS_OPEN_MUX`, so tmux 3.2a and rmux are tested outside a pane too.
fn outside_binary(ctx: &Ctx) -> Res<(PathBuf, crate::mux::Kind)> {
    #[cfg(feature = "live")]
    if let Some(bin) = ctx.env.get("MUX_AGENTS_OPEN_MUX").filter(|b| !b.is_empty())
        && let Some(kind) = crate::mux::image_kind(bin, crate::state::root::HOST)
    {
        return Ok((PathBuf::from(bin), kind));
    }
    crate::mux::binary(None, cfg!(windows), ctx.env.get("PATH"))
}

/// Why `open` outside a pane on Windows needs `-Socket`: the default rmux pipe name is not measured, so none is
/// guessed.
pub const NEEDS_SOCKET: &str =
    "outside a pane on Windows, open needs -Socket: the default rmux pipe name is not measured";

/// The default server outside a pane, as `open` uses it without `-Socket`: the platform multiplexer's own, by label;
/// on Windows (`windows`) refused with `NEEDS_SOCKET`.
pub fn default_server(_kind: crate::mux::Kind, windows: bool) -> Result<Server, &'static str> {
    if windows {
        return Err(NEEDS_SOCKET);
    }
    Ok(Server::Label)
}

/// `mux-agent open`: only a person. Inside a pane, the pane's own server (a `-Socket` naming another is refused);
/// outside, the platform multiplexer's server at `-Socket`, else its default server.
pub fn open(
    ctx: &Ctx,
    request: &crate::cli::Request,
) -> Res<serde_json::Map<String, serde_json::Value>> {
    use serde_json::{Map, Value};
    let list = request.switch("List");
    if list && (!request.positional.is_empty() || request.value("Cwd").is_some()) {
        return refuse(2, "usage", USAGE);
    }
    // Only a person, proven from the process table alone (no multiplexer call before the core check), in a pane or not.
    person(ctx)?;
    // In a pane (any of its variables set), its own server, or a refusal: never the default server.
    let set = |k: &str| ctx.env.get(k).is_some_and(|v| !v.is_empty());
    let in_pane = set("TMUX") || set("RMUX") || set("TMUX_PANE");
    let pane = ctx.env.get("TMUX_PANE").is_some_and(crate::agents::pane_id);
    let endpoint = crate::mux::endpoint(&ctx.env, crate::state::root::HOST).filter(|_| pane);
    let (bin, kind, server, inside) = match endpoint {
        None if in_pane => return refuse(1, "endpoint", UNREADABLE_PANE),
        Some(e) => {
            if let Some(given) = request.value("Socket")
                && !same_socket(given, &e.socket)
            {
                return refuse(2, "usage", "-Socket names another server than this pane's");
            }
            let image = ctx.os.row(e.server_pid).and_then(|r| r.path);
            let rmux = set("RMUX");
            let (bin, kind) = crate::mux::binary(image.as_deref(), rmux, ctx.env.get("PATH"))?;
            let socket = canonical_socket(&e.socket).or_else(|why| refuse(1, "endpoint", why))?;
            (bin, kind, Server::Path(socket), true)
        }
        None => {
            let (bin, kind) = outside_binary(ctx)?;
            let server = match request.value("Socket") {
                Some(s) => {
                    Server::Path(canonical_socket(s).or_else(|why| refuse(2, "usage", why))?)
                }
                None => {
                    default_server(kind, cfg!(windows)).or_else(|why| refuse(1, "endpoint", why))?
                }
            };
            (bin, kind, server, false)
        }
    };
    let host = Real {
        ctx,
        bin: bin.clone(),
        kind,
        server: server.clone(),
    };
    let mut reply = Map::new();
    if list {
        reply.insert("workspaces".into(), Value::Array(list_with(ctx, &host)?));
        return Ok(reply);
    }
    let cwd = request
        .value("Cwd")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.cwd.clone());
    let folder = canonical(&cwd)?;
    let exe = crate::agents::spawn::utf8(&ctx.exe)?;
    let name = request.positional.first().map(String::as_str);
    let done = open_with(ctx, &host, name, &folder, inside, exe)?;
    reply.insert("name".into(), done.name.clone().into());
    reply.insert(
        "folder".into(),
        done.folder
            .as_ref()
            .map(|f| f.to_string_lossy().into_owned())
            .into(),
    );
    reply.insert("core".into(), done.core.clone().into());
    reply.insert("created".into(), done.created.into());
    if let Some(notice) = &done.notice {
        reply.insert("notice".into(), notice.clone().into());
    }
    match done.opened {
        Opened::Switched => {
            reply.insert("opened".into(), "switched".into());
            Ok(reply)
        }
        Opened::Attach(args) => {
            if let Some(notice) = &done.notice {
                eprintln!("mux-agent: {notice}");
            }
            // The same server every other call named (`-S <path>` or `-L default`); attach starts none.
            let mut argv = server_args(&server, true);
            argv.extend(args.iter().map(|a| a.to_string_lossy().into_owned()));
            attach(&bin, &argv, reply)
        }
    }
}

/// Unix: becomes the attaching client (exec), so nothing is printed after; returns only when it did not start.
#[cfg(unix)]
fn attach(
    bin: &Path,
    argv: &[String],
    _reply: serde_json::Map<String, serde_json::Value>,
) -> Res<serde_json::Map<String, serde_json::Value>> {
    let _ = crate::spawn::replace_env(bin, argv, &no_hc());
    refuse(1, "session", "the attach did not start")
}

/// Windows has no exec: the client runs on this console until it detaches; then the reply.
#[cfg(windows)]
fn attach(
    bin: &Path,
    argv: &[String],
    mut reply: serde_json::Map<String, serde_json::Value>,
) -> Res<serde_json::Map<String, serde_json::Value>> {
    match crate::spawn::attached_exact(bin, argv, &no_hc()) {
        Ok(code) => {
            reply.insert("opened".into(), "attached".into());
            reply.insert("attachExit".into(), code.into());
            Ok(reply)
        }
        Err(_) => refuse(1, "session", "the attach did not start"),
    }
}

/// `open`'s `-Text`: the list as `workspace::text`, or what was opened and the notice.
pub fn open_text(reply: &serde_json::Map<String, serde_json::Value>, _color: bool) -> String {
    if let Some(rows) = reply.get("workspaces").and_then(|r| r.as_array()) {
        return workspace::text(rows);
    }
    let mut out = format!(
        "{} {}",
        reply["opened"].as_str().unwrap_or(""),
        reply["name"].as_str().unwrap_or("")
    );
    if let Some(notice) = reply.get("notice").and_then(|n| n.as_str()) {
        out.push('\n');
        out.push_str(notice);
    }
    out
}

/// `socket` with its longest existing folder resolved and the rest kept: the socket path a server reports to its
/// panes (rmux resolves its `-S` path; tmux keeps it as given, so a resolved one is what both then agree on). A
/// Windows endpoint is a `\\.\pipe\` name, kept as given. A relative path, or one with no existing folder, refuses.
pub fn canonical_socket(socket: &str) -> Result<String, &'static str> {
    if cfg!(windows) {
        return Ok(socket.to_string());
    }
    let path = Path::new(socket);
    if !path.is_absolute() {
        return Err("the socket is not an absolute path");
    }
    let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
    let mut at = path;
    while let Some(parent) = at.parent() {
        if let Some(name) = at.file_name() {
            rest.push(name);
        }
        if let Ok(real) = std::fs::canonicalize(parent) {
            let mut out = real;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out
                .to_str()
                .map(str::to_string)
                .ok_or("the socket path is not UTF-8");
        }
        at = parent;
    }
    Err("no folder of the socket exists")
}

/// The variables a session core's endpoint is derived from, as the opener has them, for the session to carry (an empty
/// value is unset): on Unix `XDG_RUNTIME_DIR` (`<it>/herdr-core/<core>.sock`) and `HOME` (the fallback
/// `<it>/.local/state/herdr-core/<core>/<core>.sock`); on Windows (`windows`) none, since the core's pipe is named by
/// `HC_SESSION` alone. Refused on Unix when neither is set: no core could be located.
pub fn core_location(
    env: &crate::ctx::Env,
    windows: bool,
) -> Result<Vec<(&'static str, Option<String>)>, &'static str> {
    if windows {
        return Ok(Vec::new());
    }
    let get = |k: &str| env.get(k).filter(|v| !v.is_empty()).map(str::to_string);
    let location = vec![
        ("XDG_RUNTIME_DIR", get("XDG_RUNTIME_DIR")),
        ("HOME", get("HOME")),
    ];
    if location.iter().all(|(_, v)| v.is_none()) {
        return Err(
            "neither XDG_RUNTIME_DIR nor HOME is set, so the session's core cannot be located",
        );
    }
    Ok(location)
}

/// Whether core name `core` is free where its core would live, by `there` (whether something exists at a path): on
/// Windows (`windows`) its session pipe `\\.\pipe\<core>`; on Unix its socket (`goals::keeper::socket_path`) and its state
/// folder (`$XDG_STATE_HOME`, else `$HOME/.local/state`, then `herdr-core/<core>`). Fail closed: on Unix, with neither a
/// socket nor a state folder to check, it is never free.
pub fn core_free_at(
    core: &str,
    windows: bool,
    env: &crate::ctx::Env,
    there: &dyn Fn(&Path) -> bool,
) -> bool {
    if windows {
        return !there(&PathBuf::from(format!(r"\\.\pipe\{core}")));
    }
    let set = |k: &str| env.get(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let socket = crate::goals::keeper::socket_path(env, Some(core));
    let state = set("XDG_STATE_HOME").or_else(|| set("HOME").map(|h| h.join(".local/state")));
    let (Some(socket), Some(state)) = (socket, state) else {
        return false;
    };
    !there(&socket) && !there(&state.join("herdr-core").join(core))
}

/// How many processes the person walk reads at most before it refuses.
pub const MAX_WALK: usize = 64;

/// Why `open` refuses in a pane whose server it cannot name.
pub const UNREADABLE_PANE: &str =
    "this pane's server endpoint (TMUX, RMUX or TMUX_PANE) cannot be read, so open names no server";

/// The caller is a person only when no process from it up to the child of pid 1 (or 0) is an agent's client, read
/// from the process table alone (in a pane or not): refused 2 `tagged` when one is. Fail closed: the caller's own row, or any parent before that, unreadable
/// (or not older than its child, a reused pid), or a chain longer than `MAX_WALK`, refuses 1 `caller`.
pub fn person(ctx: &Ctx) -> Res<()> {
    let Some(mut row) = ctx.os.row(ctx.pid).filter(|r| r.start.is_some()) else {
        return refuse(1, "caller", "the caller's process cannot be read");
    };
    for _ in 0..MAX_WALK {
        if ctx.os.client_of(&row).is_some() {
            return refuse(2, "tagged", "an agent cannot open a session");
        }
        if row.ppid <= 1 {
            return Ok(());
        }
        match ctx
            .os
            .row(row.ppid)
            .filter(|p| p.pid != row.pid && p.start.is_some() && p.start <= row.start)
        {
            Some(parent) => row = parent,
            None => return refuse(1, "caller", "a parent of the caller cannot be read"),
        }
    }
    refuse(
        1,
        "caller",
        "the caller's ancestry is longer than the walk reads",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const EXE: &str = "/x/mux-agent";

    /// A host that answers each multiplexer call by the first key its argv holds (else exit 0, no output), starts
    /// cores with fresh ids, and records every call and spec.
    #[derive(Default)]
    struct Fake {
        calls: RefCell<Vec<(String, bool)>>,
        answers: RefCell<Vec<(String, i32, Vec<u8>)>>,
        /// Answers used once each, before `answers`.
        once: RefCell<Vec<(String, i32, Vec<u8>)>>,
        /// The host's socket is not known until its server runs (a default server named by label).
        unknown_socket: std::cell::Cell<bool>,
        /// Whether the server at a recorded socket runs.
        recorded_up: std::cell::Cell<bool>,
        /// What ran, in order: `core` (a start), `ready` (the gate), `mux` (a call).
        order: RefCell<Vec<&'static str>>,
        started: RefCell<Vec<String>>,
        specs: RefCell<Vec<crate::session::mark::Spec>>,
        socket_up: std::cell::Cell<bool>,
        other_id: std::cell::Cell<bool>,
        windows: bool,
    }

    impl Fake {
        fn answer(&self, key: &str, code: i32, out: &str) {
            self.answers
                .borrow_mut()
                .push((key.into(), code, out.as_bytes().to_vec()));
        }
        fn answer_once(&self, key: &str, code: i32, out: &str) {
            self.once
                .borrow_mut()
                .push((key.into(), code, out.as_bytes().to_vec()));
        }
        fn verbs(&self) -> Vec<String> {
            self.calls
                .borrow()
                .iter()
                .map(|(c, _)| c.split(' ').next().unwrap_or("").to_string())
                .collect()
        }
        fn called(&self, key: &str) -> bool {
            self.calls.borrow().iter().any(|(c, _)| c.contains(key))
        }
    }

    impl Host for Fake {
        fn mux(&self, args: &[OsString], start: bool) -> Option<(i32, Vec<u8>)> {
            let line: Vec<String> = args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let line = line.join(" ");
            self.order.borrow_mut().push("mux");
            self.calls.borrow_mut().push((line.clone(), start));
            let found = {
                let mut once = self.once.borrow_mut();
                match once.iter().position(|(k, _, _)| line.contains(k.as_str())) {
                    Some(at) => {
                        let (_, c, o) = once.remove(at);
                        Some((c, o))
                    }
                    None => None,
                }
            }
            .or_else(|| {
                self.answers
                    .borrow()
                    .iter()
                    .find(|(k, _, _)| line.contains(k.as_str()))
                    .map(|(_, c, o)| (*c, o.clone()))
            });
            Some(found.unwrap_or((0, Vec::new())))
        }
        fn server_up(&self) -> bool {
            self.socket_up.get()
        }
        fn socket(&self) -> Option<String> {
            let made = self.called("new-session");
            (!self.unknown_socket.get() || made).then(|| "/run/u/tmux-501/default".into())
        }
        fn server_up_at(&self, _socket: &str) -> bool {
            self.recorded_up.get()
        }
        fn start_core(&self, core: &str) -> Option<String> {
            self.order.borrow_mut().push("core");
            self.started.borrow_mut().push(core.into());
            let id = if self.other_id.get() {
                "someone-else".to_string()
            } else {
                format!("id-{core}")
            };
            Some(format!(
                r#"{{"core":{{"id":"{id}"}},"uptime_ms":5,"live":0,"finished":0}}"#
            ))
        }
        fn core_free(&self, _core: &str) -> bool {
            true
        }
        fn write_spec(&self, spec: &crate::session::mark::Spec) -> Res<PathBuf> {
            self.specs.borrow_mut().push(spec.clone());
            Ok(PathBuf::from("/s/specs/x.json"))
        }
        fn nonce(&self) -> Res<String> {
            Ok(format!("swn-{}", "a".repeat(32)))
        }
        fn windows(&self) -> bool {
            self.windows
        }
        fn ready(&self) -> Res<()> {
            self.order.borrow_mut().push("ready");
            Ok(())
        }
    }

    struct World {
        _dir: crate::testing::TempDir,
        fakes: crate::testing::Fakes,
        ctx: Ctx,
    }

    fn world() -> World {
        let dir = crate::testing::TempDir::new();
        let fakes = crate::testing::Fakes::default();
        let mut ctx = fakes.ctx();
        ctx.state_root = dir.path().join("state");
        ctx.env = crate::ctx::Env::from_pairs([("HOME", "/h"), ("XDG_RUNTIME_DIR", "/r")]);
        crate::testing::private_tree(dir.path(), &ctx.state_root);
        World {
            _dir: dir,
            fakes,
            ctx,
        }
    }

    fn made(host: &Fake) {
        host.answer("new-session", 0, "%7\n");
        host.answer("display-message -p -t %7", 0, "1\n");
    }

    impl World {
        /// `rel` inside this world's temp folder: a canonical absolute path on every OS (it need not exist).
        fn at(&self, rel: &str) -> PathBuf {
            rel.split('/')
                .fold(self._dir.path().to_path_buf(), |p, part| p.join(part))
        }
    }

    fn open(w: &World, host: &Fake, name: Option<&str>, folder: &str, inside: bool) -> Res<Reply> {
        open_with(&w.ctx, host, name, &w.at(folder), inside, EXE)
    }

    // A new folder: a session named after it, registered with the folder and a fresh core, made on the server with
    // the standby first, swapped by the guarded refresh to the board, which was checked to have taken; then attached.
    #[test]
    fn a_new_folder_makes_its_workspace_and_attaches() {
        let w = world();
        let host = Fake::default();
        made(&host);
        let r = open(&w, &host, None, "x/web app", false).unwrap();
        assert_eq!((r.name.as_str(), r.created), ("web-app", true));
        let rec = crate::session::read(&w.ctx.state_root, "web-app")
            .unwrap()
            .unwrap();
        assert_eq!(rec.folder, Some(w.at("x/web app")));
        assert_eq!(rec.ui_pane.as_deref(), Some("%7"));
        assert_eq!(rec.mux_socket.as_deref(), Some("/run/u/tmux-501/default"));
        let core = rec.core.clone().unwrap();
        assert_eq!(*host.started.borrow(), std::slice::from_ref(&core));
        let specs = host.specs.borrow();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].pane, "%7");
        assert_eq!(specs[0].core.as_deref(), Some(core.as_str()));
        assert_eq!(specs[0].socket, "/run/u/tmux-501/default");
        assert_eq!(specs[0].argv, [EXE, "board", "web-app"]);
        // The create may start the server; nothing else may.
        let calls = host.calls.borrow();
        assert!(
            calls
                .iter()
                .all(|(c, start)| *start == c.starts_with("new-session")),
            "{calls:?}"
        );
        drop(calls);
        let verbs = host.verbs();
        let at = |v: &str| verbs.iter().position(|x| x == v).unwrap();
        assert!(at("new-session") < at("if-shell"), "{verbs:?}");
        assert!(host.called("standby"));
        assert!(
            matches!(&r.opened, Opened::Attach(a) if a == &crate::session::open::attach("web-app"))
        );
        let (reg, op) = (
            crate::session::registry_lock(&w.ctx.state_root),
            crate::session::op_lock(&w.ctx.state_root, "web-app"),
        );
        assert_eq!(
            w.fakes.locks(),
            [
                format!("+{reg}"),
                format!("-{reg}"),
                format!("+{op}"),
                format!("-{op}")
            ]
        );
        assert_eq!(
            op,
            format!("session|{}|web-app", w.ctx.state_root.display())
        );
    }

    // A folder whose name tmux would read as a format (or a separator, or with a control byte) is refused before any
    // core starts or anything is registered, naming why.
    #[test]
    fn a_folder_that_cannot_reach_the_multiplexer_safely_refuses_first() {
        for bad in ["x/#{pid}", "x/#(echo x)", "x/a;b"] {
            let w = world();
            let host = Fake::default();
            made(&host);
            let why = open(&w, &host, None, bad, false).unwrap_err();
            assert_eq!(why.check, "usage", "{bad}: {why:?}");
            assert!(why.message.contains("rename it"), "{why:?}");
            assert!(host.started.borrow().is_empty(), "{bad}: a core started");
            assert!(
                host.calls.borrow().is_empty(),
                "{bad}: the multiplexer was called"
            );
            assert!(crate::session::list(&w.ctx.state_root).unwrap().is_empty());
        }
    }

    /// `open` of a new folder with `w`'s state root and program `exe`: refused, with no core started, no multiplexer
    /// call and nothing registered (each value the create passes to the multiplexer is checked before any core starts).
    fn refused_before_any_core(w: &World, exe: &str) {
        let host = Fake::default();
        made(&host);
        let got = open_with(&w.ctx, &host, None, &w.at("x/app"), false, exe);
        assert!(host.started.borrow().is_empty(), "a core started: {got:?}");
        assert!(
            host.calls.borrow().is_empty(),
            "the multiplexer was called: {got:?}"
        );
        assert!(
            crate::session::list(&w.ctx.state_root)
                .unwrap_or_default()
                .is_empty(),
            "registered: {got:?}"
        );
        assert!(got.is_err(), "{got:?}");
    }

    /// A world whose state root is `rel` inside its temp folder, made private.
    fn world_rooted(rel: &str) -> World {
        let mut w = world();
        w.ctx.state_root = w.at(rel);
        crate::testing::private_tree(w._dir.path(), &w.ctx.state_root);
        w
    }

    // The state root reaches the multiplexer only as its `-e MUX_AGENTS_STATE` value, never in a launch: a root with
    // characters no launch may hold (a `~` short name, parentheses, a space, non-ASCII; on Windows the canonical
    // `\\?\` prefix) opens, and neither the swap nor its check names it.
    #[test]
    fn a_state_root_outside_the_launch_allowlist_opens_and_stays_out_of_the_launch() {
        let w = world_rooted("RUNNER~1 (x) \u{e9}");
        #[cfg(windows)]
        assert!(
            w.ctx.state_root.to_str().unwrap().starts_with(r"\\?\"),
            "{:?}",
            w.ctx.state_root
        );
        let host = Fake::default();
        made(&host);
        let r = open_with(&w.ctx, &host, None, &w.at("x/app"), false, EXE).unwrap();
        assert!(r.created);
        let root = w.ctx.state_root.to_str().unwrap();
        let calls = host.calls.borrow();
        let launched: Vec<&String> = calls
            .iter()
            .map(|(c, _)| c)
            .filter(|c| c.starts_with("if-shell") || c.starts_with("display-message -p -t %7"))
            .collect();
        assert!(!launched.is_empty(), "{calls:?}");
        assert!(launched.iter().all(|c| !c.contains(root)), "{launched:?}");
    }

    // A state root with '#' (a tmux format in its `-e` value) refuses before any core starts.
    #[test]
    fn a_state_root_with_a_hash_refuses_before_any_core_starts() {
        refused_before_any_core(&world_rooted("st#x"), EXE);
    }

    // A state root with ';' (a command separator) refuses before any core starts.
    #[test]
    fn a_state_root_with_a_semicolon_refuses_before_any_core_starts() {
        refused_before_any_core(&world_rooted("st;x"), EXE);
    }

    // A state root with a control byte (U+0001, SOH) refuses before any core starts.
    #[test]
    fn a_state_root_with_a_control_byte_refuses_before_any_core_starts() {
        refused_before_any_core(&world_rooted("st\u{1}x"), EXE);
    }

    // A program path outside the launch allowlist (parentheses) refuses before any core starts.
    #[test]
    fn a_program_outside_the_launch_allowlist_refuses_before_any_core_starts() {
        refused_before_any_core(&world(), "/x/mux(agent)");
    }

    // A relative state root refuses before any core starts.
    #[test]
    fn a_relative_state_root_refuses_before_any_core_starts() {
        let mut w = world();
        w.ctx.state_root = PathBuf::from("relative/state");
        refused_before_any_core(&w, EXE);
    }

    // Item 5: the core is checked before the multiplexer is touched: the binary's version gate (`ready`) and every
    // call come after the registered core answered with its id.
    #[test]
    fn the_core_is_checked_before_anything_reaches_the_multiplexer() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "x/app", false).unwrap();
        let again = Fake::default();
        made(&again);
        open(&w, &again, Some("app"), "x/app", false).unwrap();
        for h in [&host, &again] {
            let order = h.order.borrow();
            let at = order
                .iter()
                .position(|o| *o == "ready")
                .expect("the gate ran");
            assert_eq!(
                order.iter().filter(|o| **o == "ready").count(),
                1,
                "{order:?}"
            );
            assert!(
                !order[..at].is_empty() && order[..at].iter().all(|o| *o == "core"),
                "{order:?}"
            );
        }
        // -List: the gate, then its reads.
        let list = Fake::default();
        list_with(&w.ctx, &list).unwrap();
        assert_eq!(list.order.borrow().first(), Some(&"ready"));
    }

    // A session recorded on a server whose path this host cannot read yet (its default server is not running): rebuilt
    // here only when the recorded server is down too; a recorded server still running holds it, and open refuses.
    #[test]
    fn a_session_whose_recorded_server_still_runs_is_never_rebuilt_elsewhere() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "x/app", false).unwrap();
        let label = Fake::default();
        made(&label);
        label.unknown_socket.set(true);
        label.recorded_up.set(true);
        let why = open(&w, &label, Some("app"), "x/app", false).unwrap_err();
        assert!(
            why.message.contains("another multiplexer server"),
            "{why:?}"
        );
        assert!(!label.called("new-session"));
        let down = Fake::default();
        made(&down);
        down.unknown_socket.set(true);
        let r = open(&w, &down, Some("app"), "x/app", false).unwrap();
        assert!(r.created);
    }

    // Item 6: the core's location (where its endpoint is derived from) is the opener's own: on Unix XDG_RUNTIME_DIR and
    // HOME as the opener has them, set or not; on Windows none (the pipe is named by HC_SESSION alone). With neither
    // set on Unix, no core can be located: refused.
    #[test]
    fn the_core_location_is_the_openers_own() {
        let env = |p: &[(&str, &str)]| crate::ctx::Env::from_pairs(p.iter().copied());
        assert_eq!(
            core_location(&env(&[("XDG_RUNTIME_DIR", "/r"), ("HOME", "/h")]), false),
            Ok(vec![
                ("XDG_RUNTIME_DIR", Some("/r".into())),
                ("HOME", Some("/h".into()))
            ])
        );
        assert_eq!(
            core_location(&env(&[("HOME", "/h"), ("XDG_RUNTIME_DIR", "")]), false),
            Ok(vec![("XDG_RUNTIME_DIR", None), ("HOME", Some("/h".into()))])
        );
        assert!(core_location(&env(&[]), false).is_err());
        assert_eq!(core_location(&env(&[]), true), Ok(vec![]));
        // Through open: each opener's own runtime folder reaches its session.
        for run in ["/r/one", "/r/two"] {
            let mut w = world();
            w.ctx.env = env(&[("XDG_RUNTIME_DIR", run), ("HOME", "/h")]);
            let host = Fake::default();
            made(&host);
            open(&w, &host, None, "x/app", false).unwrap();
            assert!(
                host.called(&format!("-e XDG_RUNTIME_DIR={run} ")),
                "{:?}",
                host.calls.borrow()
            );
        }
    }

    // Item 8: the one call that may start the server (the create) runs outside any kill-on-close job, so a server it
    // starts (rmux's daemon on Windows) outlives the call; every other call is bounded with its whole tree.
    #[test]
    fn only_the_create_runs_outside_the_call_job() {
        assert_eq!(reach(true), Reach::OutlivesTheCall);
        assert_eq!(reach(false), Reach::EndsWithTheCall);
    }

    // Item 9: a core name is free only when nothing of it exists where its core would live: on Windows its session pipe
    // `\\.\pipe\<core>`; on Unix its socket and its state folder. With no way to say where it would live, it is never
    // taken as free.
    #[test]
    fn a_core_is_free_only_where_its_location_can_be_checked() {
        let env = |p: &[(&str, &str)]| crate::ctx::Env::from_pairs(p.iter().copied());
        let core = "sw-0123abcd";
        let seen = RefCell::new(Vec::<PathBuf>::new());
        let nothing = |p: &Path| {
            seen.borrow_mut().push(p.to_path_buf());
            false
        };
        assert!(core_free_at(core, true, &env(&[]), &nothing));
        assert_eq!(*seen.borrow(), [PathBuf::from(r"\\.\pipe\sw-0123abcd")]);
        let pipe = |p: &Path| p == Path::new(r"\\.\pipe\sw-0123abcd");
        assert!(!core_free_at(core, true, &env(&[]), &pipe));
        let unix = env(&[("XDG_RUNTIME_DIR", "/r"), ("HOME", "/h")]);
        assert!(core_free_at(core, false, &unix, &|_| false));
        let sock = |p: &Path| p == Path::new("/r/herdr-core/sw-0123abcd.sock");
        assert!(!core_free_at(core, false, &unix, &sock));
        let state = |p: &Path| p == Path::new("/h/.local/state/herdr-core/sw-0123abcd");
        assert!(!core_free_at(core, false, &unix, &state));
        assert!(
            !core_free_at(core, false, &env(&[]), &|_| false),
            "no location: never free"
        );
    }

    // With no core location on Unix, open refuses before any core starts or anything is registered.
    #[test]
    fn no_core_location_refuses_before_anything_starts() {
        let mut w = world();
        w.ctx.env = crate::ctx::Env::default();
        let host = Fake::default();
        made(&host);
        let why = open(&w, &host, None, "x/app", false).unwrap_err();
        assert!(why.message.contains("cannot be located"), "{why:?}");
        assert!(host.started.borrow().is_empty());
        assert!(crate::session::list(&w.ctx.state_root).unwrap().is_empty());
    }

    /// A competitor's record of `name` for `folder`, claimed the moment the registry lock is taken: what a second first
    /// open that won the lock just before this one leaves.
    fn competitor_at_registry_lock(w: &World, name: &'static str, folder: PathBuf) {
        let root = w.ctx.state_root.clone();
        let key = format!("+{}", crate::session::registry_lock(&root));
        w.fakes.lock_probe(move |event| {
            if event == key {
                let s = Session {
                    name: name.into(),
                    core: Some("sw-0000000a".into()),
                    core_id: "id-sw-0000000a".into(),
                    created_ms: 1,
                    folder: Some(folder.clone()),
                    ..Session::default()
                };
                let _ = crate::session::claim(&root, &s);
            }
            String::new()
        });
    }

    // Item 15: the plan is made under the registry lock, so it sees a workspace another open registered just before:
    // the same folder reuses it, another folder of the same name takes the next free name. Never a refused claim.
    #[test]
    fn two_first_opens_plan_under_the_registry_lock() {
        let w = world();
        competitor_at_registry_lock(&w, "app", w.at("x/app"));
        let host = Fake::default();
        made(&host);
        let r = open(&w, &host, None, "x/app", false).unwrap();
        assert_eq!(r.name, "app");
        assert_eq!(crate::session::list(&w.ctx.state_root).unwrap().len(), 1);
        let w = world();
        competitor_at_registry_lock(&w, "app", w.at("y/app"));
        let host = Fake::default();
        made(&host);
        assert_eq!(open(&w, &host, None, "x/app", false).unwrap().name, "app-2");
    }

    // Item 16: the creator reads the record again under the op lock: another opener that made the session on another
    // server in between holds it, and this one refuses instead of making a second.
    #[test]
    fn the_record_is_read_again_under_the_op_lock() {
        let w = world();
        let root = w.ctx.state_root.clone();
        let key = format!("+{}", crate::session::op_lock(&root, "app"));
        w.fakes.lock_probe(move |event| {
            if event == key
                && let Ok(Some(mut s)) = crate::session::read(&root, "app")
            {
                s.mux_socket = Some("/elsewhere/s".into());
                crate::session::update(&root, &s).unwrap();
            }
            String::new()
        });
        let host = Fake::default();
        made(&host);
        let why = open(&w, &host, None, "x/app", false).unwrap_err();
        assert!(
            why.message.contains("another multiplexer server"),
            "{why:?}"
        );
        assert!(!host.called("new-session"));
    }

    // The pane was replaced before the swap: the guarded refresh did nothing, the check after it is not `1`, and open
    // refuses without recording a board pane.
    #[test]
    fn a_first_pane_replaced_before_the_swap_refuses() {
        let w = world();
        let host = Fake::default();
        host.answer("new-session", 0, "%7\n");
        host.answer("display-message -p -t %7", 0, "0\n");
        let why = open(&w, &host, None, "x/app", false).unwrap_err();
        assert!(why.message.contains("replaced"), "{why:?}");
        let rec = crate::session::read(&w.ctx.state_root, "app")
            .unwrap()
            .unwrap();
        assert_eq!(rec.ui_pane, None);
    }

    // A swap that shows a moment later still took: the check is read again, a bounded number of times on the clock,
    // until it reads `1`; a pane that was replaced never does, and is refused after the last read.
    #[test]
    fn the_swap_check_is_read_again_until_it_holds() {
        let w = world();
        let host = Fake::default();
        host.answer("new-session", 0, "%7\n");
        host.answer_once("display-message -p -t %7", 0, "0\n");
        host.answer_once("display-message -p -t %7", 0, "0\n");
        host.answer("display-message -p -t %7", 0, "1\n");
        let r = open(&w, &host, None, "x/app", false).unwrap();
        assert!(r.created);
        assert_eq!(w.fakes.slept().len(), 2, "slept between reads only");
        let w = world();
        let host = Fake::default();
        host.answer("new-session", 0, "%7\n");
        host.answer("display-message -p -t %7", 0, "0\n");
        assert!(open(&w, &host, None, "x/app", false).is_err());
        assert_eq!(w.fakes.slept().len() as u64, SWAP_READS - 1);
        assert!(SWAP_READS * SWAP_EVERY.as_millis() as u64 <= 5_000);
    }

    // The same folder again, its session up and ours: attached, nothing made, its core started (or found) and checked.
    #[test]
    fn the_same_folder_opens_the_same_workspace() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "x/app", false).unwrap();
        let core = crate::session::read(&w.ctx.state_root, "app")
            .unwrap()
            .unwrap()
            .core
            .unwrap();
        let again = Fake::default();
        again.socket_up.set(true);
        again.answer("#{==:#{session_name},app}", 0, "11\n");
        again.answer("show-options -q -v -t =app:", 0, &format!("{core}\n"));
        let r = open(&w, &again, None, "x/app", false).unwrap();
        assert_eq!((r.name.as_str(), r.created), ("app", false));
        assert!(!again.called("new-session"));
        assert_eq!(*again.started.borrow(), [core]);
        // Another folder with the same last part: its own workspace, suffixed.
        let other = Fake::default();
        made(&other);
        assert_eq!(
            open(&w, &other, None, "y/app", false).unwrap().name,
            "app-2"
        );
    }

    // A session of that name the server holds but that is not ours: refused, nothing made.
    #[test]
    fn a_session_that_is_not_ours_is_refused() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "x/app", false).unwrap();
        let foreign = Fake::default();
        foreign.socket_up.set(true);
        // Named exactly, the core matched only by a global mark: no local mark.
        foreign.answer("#{==:#{session_name},app}", 0, "11\n");
        foreign.answer("show-options -q -v -t =app:", 0, "");
        let why = open(&w, &foreign, None, "x/app", false).unwrap_err();
        assert!(why.message.contains("not one of ours"), "{why:?}");
        assert!(!foreign.called("new-session"));
    }

    // After kill-server: the session is gone from the server, the core is the registered one: rebuilt, attached.
    #[test]
    fn a_registered_session_gone_from_the_server_is_rebuilt() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "x/app", false).unwrap();
        let after = Fake::default();
        made(&after);
        let r = open(&w, &after, Some("app"), "x/app", false).unwrap();
        assert!(r.created);
        assert!(after.called("new-session"));
    }

    // Inside a pane of the same server: the client switches; nothing attaches.
    #[test]
    fn inside_a_pane_the_client_switches() {
        let w = world();
        let host = Fake::default();
        made(&host);
        let r = open(&w, &host, None, "x/app", true).unwrap();
        assert!(matches!(r.opened, Opened::Switched));
        assert!(host.called("switch-client -E -t =app"));
    }

    // An explicit name recorded for another folder opens as it is, with one notice naming that folder.
    #[test]
    fn an_explicit_name_of_another_folder_opens_with_a_notice() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "x/app", false).unwrap();
        let again = Fake::default();
        made(&again);
        let r = open(&w, &again, Some("app"), "y/other", false).unwrap();
        assert_eq!(
            r.notice.as_deref(),
            Some(format!("session app is recorded for {}", w.at("x/app").display()).as_str())
        );
        assert_eq!(r.name, "app");
    }

    // A registered core that now answers with another id: refused before any multiplexer call; nothing is stopped.
    #[test]
    fn a_core_that_changed_is_refused_before_the_multiplexer() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "x/app", false).unwrap();
        let changed = Fake::default();
        changed.other_id.set(true);
        let why = open(&w, &changed, None, "x/app", false).unwrap_err();
        assert!(why.message.contains("another core"), "{why:?}");
        assert!(changed.calls.borrow().is_empty());
    }

    // Item 2: outside a pane, `open` without -Socket names the platform multiplexer's own default server by its label
    // (`-L default`), so the multiplexer resolves and checks its socket folder itself; `-Socket` is `-S <path>`. `open`
    // builds no socket path of its own. Every call but the create carries `-N`.
    #[test]
    fn the_default_server_is_named_by_its_label() {
        assert_eq!(
            server_args(&Server::Label, false),
            ["-u", "-L", "default", "-N"]
        );
        assert_eq!(server_args(&Server::Label, true), ["-u", "-L", "default"]);
        assert_eq!(
            server_args(&Server::Path("/p/s".into()), false),
            ["-u", "-S", "/p/s", "-N"]
        );
    }

    // Without -Socket outside a pane: the default server on Unix; on Windows a refusal that says why, never a guessed
    // pipe name.
    #[test]
    fn outside_a_pane_windows_needs_a_socket() {
        use crate::mux::Kind;
        assert_eq!(default_server(Kind::Tmux, false), Ok(Server::Label));
        assert_eq!(
            default_server(Kind::Rmux, true),
            Err(
                "outside a pane on Windows, open needs -Socket: the default rmux pipe name is not measured"
            )
        );
    }

    // Outside a pane, a caller below an agent's client is that agent: refused. A caller with none above it is a person.
    // A caller whose own row cannot be read is refused: nothing is assumed.
    #[test]
    fn outside_a_pane_only_a_person_opens() {
        let fakes = crate::testing::Fakes::default();
        let ctx = fakes.ctx();
        fakes.process(crate::testing::row(1, 0, 1));
        fakes.process(crate::testing::row(150, 1, 10));
        fakes.process(crate::testing::row(170, 150, 20));
        fakes.process(crate::testing::row(4242, 170, 30));
        assert_eq!(person(&ctx).map_err(|r| r.check), Ok(()));
        fakes.client(150, crate::parse::Client::Claude);
        assert_eq!(person(&ctx).map_err(|r| r.check), Err("tagged"));
        fakes.forget(4242);
        assert_eq!(person(&ctx).map_err(|r| r.check), Err("caller"));
    }

    // The socket passed outside a pane is canonical: its longest existing folder resolved, the rest kept. tmux reports a
    // `-S` path as given and rmux resolves it (measured), so both then match what `mark` reads in the pane.
    #[cfg(unix)]
    #[test]
    fn the_socket_outside_a_pane_is_made_canonical() {
        let d = crate::testing::TempDir::new();
        let real = d.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, d.path().join("lnk")).unwrap();
        let given = d.path().join("lnk/tmux-501/default");
        assert_eq!(
            canonical_socket(given.to_str().unwrap()).unwrap(),
            real.join("tmux-501/default").to_string_lossy()
        );
        // A relative socket is refused, never kept as given.
        assert!(canonical_socket("relative/s").is_err());
    }

    // The socket the real host names, records and writes into a spec is canonical whichever way it was given (a pane's
    // TMUX keeps a `-S` link as given on tmux), so `mark`'s canonical compare always holds for the same server.
    #[cfg(unix)]
    #[test]
    fn the_real_host_names_its_socket_canonically() {
        let d = crate::testing::TempDir::new();
        let real = d.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, d.path().join("lnk")).unwrap();
        let fakes = crate::testing::Fakes::default();
        let ctx = fakes.ctx();
        let host = Real {
            ctx: &ctx,
            bin: PathBuf::from("/x/tmux"),
            kind: crate::mux::Kind::Tmux,
            server: Server::Path(
                canonical_socket(d.path().join("lnk/s").to_str().unwrap()).unwrap(),
            ),
        };
        assert_eq!(
            host.socket(),
            Some(real.join("s").to_string_lossy().into_owned())
        );
    }

    // The folder `open` records is what `canonical` returns on every OS (on Windows, canonicalize's `\\?\C:\...` with the
    // verbatim prefix dropped). It passes the record's check and round-trips through the registry, and so does a
    // path exactly as canonicalize returns it (the tests' temp folders keep the verbatim form on Windows).
    #[test]
    fn a_canonical_folder_passes_the_check_and_round_trips() {
        let w = world();
        let raw = std::fs::canonicalize(w._dir.path()).unwrap();
        let folder = canonical(w._dir.path()).unwrap();
        #[cfg(windows)]
        assert!(!folder.to_string_lossy().starts_with(r"\\?\"), "{folder:?}");
        for (n, f) in [raw, folder].into_iter().enumerate() {
            assert!(registry::is_folder(&f), "{f:?}");
            let name = format!("rt-{n}");
            let s = Session {
                name: name.clone(),
                core: Some(format!("sw-0123abc{n}")),
                core_id: format!("id-{n}"),
                created_ms: 1,
                folder: Some(f.clone()),
                ..Session::default()
            };
            assert!(registry::claim(&w.ctx.state_root, &s).unwrap(), "{f:?}");
            assert_eq!(
                registry::read(&w.ctx.state_root, &name).unwrap(),
                Some(s),
                "{f:?}"
            );
        }
    }

    // -Cwd must name a folder: a file, or nothing, refuses before anything starts.
    #[test]
    fn a_cwd_that_is_not_a_folder_refuses() {
        let d = crate::testing::TempDir::new();
        let file = d.path().join("f");
        std::fs::write(&file, "").unwrap();
        assert_eq!(canonical(&file).unwrap_err().check, "usage");
        assert!(canonical(&d.path().join("none")).is_err());
        assert!(canonical(d.path()).is_ok());
    }

    // The walk ends in proof only at a process whose parent is pid 1 (or 0): an unreadable parent before that, or a
    // chain longer than the cap, refuses; it is never taken as "no agent".
    #[test]
    fn the_ancestor_walk_fails_closed() {
        let fakes = crate::testing::Fakes::default();
        let ctx = fakes.ctx();
        // 4242 > 170 > 150, and 150's parent 99 is not readable.
        fakes.process(crate::testing::row(150, 99, 10));
        fakes.process(crate::testing::row(170, 150, 20));
        fakes.process(crate::testing::row(4242, 170, 30));
        assert_eq!(person(&ctx).map_err(|r| r.check), Err("caller"));
        // With 99 readable and a child of pid 1: proven.
        fakes.process(crate::testing::row(99, 1, 5));
        assert_eq!(person(&ctx).map_err(|r| r.check), Ok(()));
        // A chain past the cap: refused.
        let deep = crate::testing::Fakes::default();
        let ctx = deep.ctx();
        let top = MAX_WALK as u32 + 3;
        for pid in 2..=top {
            let ppid = if pid == top { 1 } else { pid + 1 };
            deep.process(crate::testing::row(pid, ppid, 1_000_000 - i64::from(pid)));
        }
        let mut c = ctx;
        c.pid = 2;
        assert_eq!(person(&c).map_err(|r| r.check), Err("caller"));
    }

    // -List: every registered workspace with its folder and state, from the lookup alone; nothing is made or started.
    #[test]
    fn the_list_reads_every_workspace_and_starts_nothing() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "x/app", false).unwrap();
        let core = crate::session::read(&w.ctx.state_root, "app")
            .unwrap()
            .unwrap()
            .core
            .unwrap();
        let list = Fake::default();
        list.socket_up.set(true);
        list.answer("#{==:#{session_name},app}", 0, "11\n");
        list.answer("show-options -q -v -t =app:", 0, &format!("{core}\n"));
        let rows = list_with(&w.ctx, &list).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["name"], "app");
        assert_eq!(rows[0]["folder"], w.at("x/app").to_str().unwrap());
        // The folder /x/app does not exist on this host: missing, whatever its session.
        assert_eq!(rows[0]["state"], "missing");
        assert!(list.started.borrow().is_empty());
        assert!(list.calls.borrow().iter().all(|(_, start)| !start));
    }
}
