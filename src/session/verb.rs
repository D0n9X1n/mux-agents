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
    /// The server's socket, as every call names it and as its panes see it.
    fn socket(&self) -> String;
    /// One bounded `hc server start --json` of `core` with only that core's environment: its output.
    fn start_core(&self, core: &str) -> Option<String>;
    /// Whether no hc state folder and no socket of `core` exists.
    fn core_free(&self, core: &str) -> bool;
    /// Writes `spec` as a private file at its token's path under the state root: that path.
    fn write_spec(&self, spec: &Spec) -> Res<PathBuf>;
    fn nonce(&self) -> Res<String>;
    /// A Windows server: CRLF line ends, Windows names.
    fn windows(&self) -> bool;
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
    let root = ctx.state_root.clone();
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
    let (name, notice, made) = match plan {
        Plan::Open(n) => (n, None, None),
        Plan::OpenElsewhere(n, f) => {
            let notice = workspace::elsewhere(&n, &f);
            (n, Some(notice), None)
        }
        Plan::Make(n) => {
            let session = registry::register_for(
                ctx,
                &n,
                Some(folder),
                now_ms(ctx),
                |core| host.core_free(core),
                |core, _| {
                    host.start_core(core)
                        .ok_or_else(|| "the new core did not start".to_string())
                },
            )?;
            (n, None, Some(session))
        }
    };
    crate::agents::lock(ctx, &registry::op_lock(&name), || {
        let session = match &made {
            Some(s) => s.clone(),
            None => {
                let Some(s) = registry::read(&root, &name)? else {
                    return refuse(1, "session", "that session is not registered");
                };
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
        let found = lookup(host, &name, &core)?;
        let same = session
            .mux_socket
            .as_deref()
            .is_none_or(|recorded| same_socket(recorded, &host.socket()));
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
    let Some(made) = open::create_first(name, core, &cwd, &state, &standby, &nonce) else {
        return refuse(1, "session", "the session cannot be made from these values");
    };
    let pane = host
        .mux(&made, true)
        .filter(|(c, _)| *c == 0)
        .and_then(|(_, out)| open::pane_of(&out, windows));
    let Some(pane) = pane else {
        return refuse(1, "session", "the multiplexer did not make the session");
    };
    let mut record = session.clone();
    record.mux_socket = Some(host.socket());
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
        socket: host.socket(),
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
    let took = host.mux(&swap, false).is_some_and(|(c, _)| c == 0)
        && open::took(&pane, &board, &nonce)
            .and_then(|check| host.mux(&check, false))
            .is_some_and(|(c, out)| c == 0 && open::swap_took(&out, windows));
    if !took {
        return refuse(1, "session", REPLACED);
    }
    record.ui_pane = Some(pane);
    registry::update(&ctx.state_root, &record)
}

/// `open -List`: every registered workspace (never `default`) with its folder, core and state, read only: the lookup
/// on `host`'s server and whether its folder is there. An answer that cannot be read shows the session as down.
pub fn list_with(ctx: &Ctx, host: &dyn Host) -> Res<Vec<serde_json::Value>> {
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
            self.calls.borrow_mut().push((line.clone(), start));
            let found = self
                .answers
                .borrow()
                .iter()
                .find(|(k, _, _)| line.contains(k.as_str()))
                .map(|(_, c, o)| (*c, o.clone()));
            Some(found.unwrap_or((0, Vec::new())))
        }
        fn server_up(&self) -> bool {
            self.socket_up.get()
        }
        fn socket(&self) -> String {
            "/run/u/tmux-501/default".into()
        }
        fn start_core(&self, core: &str) -> Option<String> {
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

    fn open(w: &World, host: &Fake, name: Option<&str>, folder: &str, inside: bool) -> Res<Reply> {
        open_with(&w.ctx, host, name, Path::new(folder), inside, EXE)
    }

    // A new folder: a session named after it, registered with the folder and a fresh core, made on the server with
    // the standby first, swapped by the guarded refresh to the board, which was checked to have taken; then attached.
    #[test]
    fn a_new_folder_makes_its_workspace_and_attaches() {
        let w = world();
        let host = Fake::default();
        made(&host);
        let r = open(&w, &host, None, "/x/web app", false).unwrap();
        assert_eq!((r.name.as_str(), r.created), ("web-app", true));
        let rec = crate::session::read(&w.ctx.state_root, "web-app")
            .unwrap()
            .unwrap();
        assert_eq!(rec.folder.as_deref(), Some(Path::new("/x/web app")));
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
        assert_eq!(
            w.fakes.locks(),
            [
                "+sessions",
                "-sessions",
                "+session-web-app",
                "-session-web-app"
            ]
        );
    }

    // The pane was replaced before the swap: the guarded refresh did nothing, the check after it is not `1`, and open
    // refuses without recording a board pane.
    #[test]
    fn a_first_pane_replaced_before_the_swap_refuses() {
        let w = world();
        let host = Fake::default();
        host.answer("new-session", 0, "%7\n");
        host.answer("display-message -p -t %7", 0, "0\n");
        let why = open(&w, &host, None, "/x/app", false).unwrap_err();
        assert!(why.message.contains("replaced"), "{why:?}");
        let rec = crate::session::read(&w.ctx.state_root, "app")
            .unwrap()
            .unwrap();
        assert_eq!(rec.ui_pane, None);
    }

    // The same folder again, its session up and ours: attached, nothing made, its core started (or found) and checked.
    #[test]
    fn the_same_folder_opens_the_same_workspace() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "/x/app", false).unwrap();
        let core = crate::session::read(&w.ctx.state_root, "app")
            .unwrap()
            .unwrap()
            .core
            .unwrap();
        let again = Fake::default();
        again.socket_up.set(true);
        again.answer("#{==:#{session_name},app}", 0, "11\n");
        again.answer("show-options -q -v -t =app:", 0, &format!("{core}\n"));
        let r = open(&w, &again, None, "/x/app", false).unwrap();
        assert_eq!((r.name.as_str(), r.created), ("app", false));
        assert!(!again.called("new-session"));
        assert_eq!(*again.started.borrow(), [core]);
        // Another folder with the same last part: its own workspace, suffixed.
        let other = Fake::default();
        made(&other);
        assert_eq!(
            open(&w, &other, None, "/y/app", false).unwrap().name,
            "app-2"
        );
    }

    // A session of that name the server holds but that is not ours: refused, nothing made.
    #[test]
    fn a_session_that_is_not_ours_is_refused() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "/x/app", false).unwrap();
        let foreign = Fake::default();
        foreign.socket_up.set(true);
        // Named exactly, the core matched only by a global mark: no local mark.
        foreign.answer("#{==:#{session_name},app}", 0, "11\n");
        foreign.answer("show-options -q -v -t =app:", 0, "");
        let why = open(&w, &foreign, None, "/x/app", false).unwrap_err();
        assert!(why.message.contains("not one of ours"), "{why:?}");
        assert!(!foreign.called("new-session"));
    }

    // After kill-server: the session is gone from the server, the core is the registered one: rebuilt, attached.
    #[test]
    fn a_registered_session_gone_from_the_server_is_rebuilt() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "/x/app", false).unwrap();
        let after = Fake::default();
        made(&after);
        let r = open(&w, &after, Some("app"), "/x/app", false).unwrap();
        assert!(r.created);
        assert!(after.called("new-session"));
    }

    // Inside a pane of the same server: the client switches; nothing attaches.
    #[test]
    fn inside_a_pane_the_client_switches() {
        let w = world();
        let host = Fake::default();
        made(&host);
        let r = open(&w, &host, None, "/x/app", true).unwrap();
        assert!(matches!(r.opened, Opened::Switched));
        assert!(host.called("switch-client -t =app"));
    }

    // An explicit name recorded for another folder opens as it is, with one notice naming that folder.
    #[test]
    fn an_explicit_name_of_another_folder_opens_with_a_notice() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "/x/app", false).unwrap();
        let again = Fake::default();
        made(&again);
        let r = open(&w, &again, Some("app"), "/y/other", false).unwrap();
        assert_eq!(
            r.notice.as_deref(),
            Some("session app is recorded for /x/app")
        );
        assert_eq!(r.name, "app");
    }

    // A registered core that now answers with another id: refused before any multiplexer call; nothing is stopped.
    #[test]
    fn a_core_that_changed_is_refused_before_the_multiplexer() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "/x/app", false).unwrap();
        let changed = Fake::default();
        changed.other_id.set(true);
        let why = open(&w, &changed, None, "/x/app", false).unwrap_err();
        assert!(why.message.contains("another core"), "{why:?}");
        assert!(changed.calls.borrow().is_empty());
    }

    // -List: every registered workspace with its folder and state, from the lookup alone; nothing is made or started.
    #[test]
    fn the_list_reads_every_workspace_and_starts_nothing() {
        let w = world();
        let host = Fake::default();
        made(&host);
        open(&w, &host, None, "/x/app", false).unwrap();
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
        assert_eq!(rows[0]["folder"], "/x/app");
        // The folder /x/app does not exist on this host: missing, whatever its session.
        assert_eq!(rows[0]["state"], "missing");
        assert!(list.started.borrow().is_empty());
        assert!(list.calls.borrow().iter().all(|(_, start)| !start));
    }
}
