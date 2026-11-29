//! Which hc core a team lives on, bound once per team so a team never spans two cores.
//!
//! hc picks its core from the environment: `HC_SOCKET` when it is set, else the socket of `HC_SESSION`, else the
//! default core (hc 0.1.22: a socket wins over a session; an empty value reads as unset). Every hc call mux-agent
//! makes inherits the caller's environment, while a pane it opens gets the multiplexer session's. So a member made
//! from a shell whose `HC_SESSION` / `HC_SOCKET` differ from the session's ran on one core while its view and the side
//! bar asked another: the view attached to nothing (or to the other core's terminal of the same address) and the bar
//! listed nothing. Now:
//!
//! - every pane mux-agent opens on Unix is given the caller's `HC_SESSION` and `HC_SOCKET` (`spawn::pane_env`);
//! - the first launch in a team binds the team to the caller's core (`bind`, under the team lock), in one file per
//!   team, `<server key>/cores/<sha256(session)[..16]>.json`;
//! - a person or unproven agent whose core is not the team's is refused 2 `core` before any hc call (`guard`). A
//!   proven member runs in its own hc terminal, which hc gives its core's environment, so it is on the team's core
//!   by construction and is not compared.
//!
//! A team an earlier build made (members, no binding) is never bound: its core is not known, and binding it to the
//! first caller's could lock out the person whose core it really is. It keeps the earlier behaviour.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::agents::team_state::Scope;
use crate::caller::Caller;
use crate::ctx::{Ctx, Env};
use crate::error::{Refusal, Res};
use crate::state::evidence::{self, Evidence};

const SCHEMA: u64 = 1;

/// What this thread's verb acts as and on, for the check under every lock it takes (`under`).
#[derive(Debug, Clone, Default)]
pub struct Acting {
    /// A person or an unproven agent: its core is compared with each team's binding. A proven member is not.
    pub person: bool,
    /// The team scopes the verb acts on: the caller's own, the team its view shows (an untagged chat's), and the team
    /// `up` re-enters. Their bindings are checked under every lock, whatever the lock's key names.
    pub scopes: Vec<Scope>,
}

std::thread_local! {
    // Set by every resolution (`guard`, `check`, `act_on`), cleared by `cli::run`, carried to a bar's worker threads
    // (`jobs::Seed`). One rule: whatever lock a verb writes under, the teams it acts on are checked again inside that
    // lock (`under`), so a team bound to another core after the verb resolved refuses before the write.
    static ACTING: std::cell::RefCell<Acting> = std::cell::RefCell::new(Acting::default());
}

/// Starts a verb: clears what an earlier one on this thread acted on.
pub fn reset() {
    ACTING.with(|a| *a.borrow_mut() = Acting::default());
}

/// What this thread's verb acts as and on, for a worker thread to carry (`jobs::Seed`).
pub fn acting() -> Acting {
    ACTING.with(|a| a.borrow().clone())
}

/// A worker thread takes its verb's `acting`.
pub fn resume(acting: Acting) {
    ACTING.with(|a| *a.borrow_mut() = acting);
}

/// Adds `scope` to the teams this verb acts on, as a person when `person`.
pub fn act_on(person: bool, scope: &Scope) {
    ACTING.with(|a| {
        let mut a = a.borrow_mut();
        a.person |= person;
        if !a.scopes.contains(scope) {
            a.scopes.push(scope.clone());
        }
    })
}

/// The team scope a lock's key names, when it names one with its session: the team lock (`spawn|<key>|<session>`,
/// `Scope::team_lock`) and a shown session's locks (`<kind>|<key>|<session>`, `scope::shown_lock`). Other keys (a
/// mailbox, a member, a generation, `up`'s admission) name no session; the verb's own scopes cover them.
fn named(lock_key: &str) -> Option<Scope> {
    let (kind, rest) = lock_key.split_once('|')?;
    if !matches!(kind, "spawn" | "sidebar") {
        return None;
    }
    let (key, session) = rest.split_once('|')?;
    (key.len() == 16 && session.starts_with('$')).then(|| Scope {
        key: key.to_string(),
        session: session.to_string(),
    })
}

/// Inside every lock (`agents::lock`, `agents::try_lock`, `agents::admit`), before the locked work: each team this
/// verb acts on, and the team the lock's key names, has a trusted binding or none (every caller), and a person's core
/// is that binding's.
pub fn under(ctx: &Ctx, lock_key: &str) -> Res<()> {
    let mut acting = acting();
    if let Some(scope) = named(lock_key)
        && !acting.scopes.contains(&scope)
    {
        acting.scopes.push(scope);
    }
    for scope in &acting.scopes {
        if let Some(team) = bound(ctx, scope)?
            && acting.person
        {
            compare(&team, ctx)?;
        }
    }
    Ok(())
}

/// The caller's `HC_SESSION` and `HC_SOCKET`, an empty or unset one as none.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CoreKey {
    pub session: Option<String>,
    pub socket: Option<String>,
}

impl CoreKey {
    /// From the environment as hc reads it: on Unix only the exact upper-case names (`Env::get` also matches other
    /// cases, which hc never reads there); on Windows, where names ignore case, any case.
    pub fn of(env: &Env) -> CoreKey {
        let var = |k: &str| {
            let v = if cfg!(windows) {
                env.get(k)
            } else {
                env.iter().find(|(n, _)| *n == k).map(|(_, v)| v)
            };
            v.filter(|v| !v.is_empty()).map(str::to_owned)
        };
        CoreKey {
            session: var("HC_SESSION"),
            socket: var("HC_SOCKET"),
        }
    }

    /// `{"session": <text or null>, "socket": <text or null>}`.
    pub fn to_json(&self) -> Value {
        json!({"session": self.session, "socket": self.socket})
    }

    /// An object whose `session` and `socket` are each non-empty text or null. Anything else is no core.
    pub fn from_json(v: &Value) -> Option<CoreKey> {
        let o = v.as_object()?;
        let field = |k: &str| match o.get(k)? {
            Value::Null => Some(None),
            Value::String(s) if !s.is_empty() => Some(Some(s.clone())),
            _ => None,
        };
        Some(CoreKey {
            session: field("session")?,
            socket: field("socket")?,
        })
    }

    /// Whether hc reaches the same core from both, by its own precedence: by the socket when either names one, else
    /// by the session. A core started with `HC_SOCKET` gives its terminals that socket, while a person may name it by
    /// session and socket or by the socket alone; both reach it.
    pub fn same_core(&self, other: &CoreKey) -> bool {
        if self.socket.is_some() || other.socket.is_some() {
            self.socket == other.socket
        } else {
            self.session == other.session
        }
    }

    /// The shell line that makes a caller name this core exactly as the team does: PowerShell on Windows (the primary
    /// shell there), POSIX sh elsewhere.
    pub fn fix(&self) -> String {
        self.fix_for(cfg!(windows))
    }

    fn fix_for(&self, windows: bool) -> String {
        let one = |name: &str, v: &Option<String>| match (windows, v) {
            (false, Some(v)) => format!("export {name}={}", quoted(v)),
            (false, None) => format!("unset {name}"),
            (true, Some(v)) => format!("$env:{name} = '{}'", v.replace('\'', "''")),
            (true, None) => format!("Remove-Item Env:{name} -ErrorAction SilentlyContinue"),
        };
        format!(
            "run `{}; {}` and try again",
            one("HC_SESSION", &self.session),
            one("HC_SOCKET", &self.socket)
        )
    }

    /// `HC_SESSION=<v> HC_SOCKET=<v>`, `(unset)` for none.
    pub fn describe(&self) -> String {
        let v = |o: &Option<String>| o.clone().unwrap_or_else(|| "(unset)".into());
        format!(
            "HC_SESSION={} HC_SOCKET={}",
            v(&self.session),
            v(&self.socket)
        )
    }

    /// The `-e` values a Unix pane gets, so the hc it runs reaches this core whatever the session's environment
    /// names: an empty value for none, which hc reads as unset.
    pub fn pane_vars(&self) -> [String; 2] {
        let v = |o: &Option<String>| o.clone().unwrap_or_default();
        [
            format!("HC_SESSION={}", v(&self.session)),
            format!("HC_SOCKET={}", v(&self.socket)),
        ]
    }
}

/// `v` for a POSIX shell: as it is when it has only safe characters, else in single quotes (a `'` inside closed,
/// escaped and reopened).
fn quoted(v: &str) -> String {
    if !v.is_empty()
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%".contains(c))
    {
        v.to_string()
    } else {
        format!("'{}'", v.replace('\'', "'\\''"))
    }
}

/// `<root>/<key>/cores/<sha256(session)[..16]>.json`, the team's one binding.
pub fn path(ctx: &Ctx, scope: &Scope) -> PathBuf {
    ctx.state_root.join(&scope.key).join("cores").join(format!(
        "{}.json",
        &crate::util::sha256_hex(&scope.session)[..16]
    ))
}

/// The team's bound core: none when it has no binding; 1 `evidence` when one is there but cannot be read, and 1
/// `internal` when it is malformed or another session's, so an untrusted binding never reads as none.
pub fn bound(ctx: &Ctx, scope: &Scope) -> Res<Option<CoreKey>> {
    let file = path(ctx, scope);
    // The server folder and `cores/`, each itself, never followed. Anything but a real folder is unreadable state,
    // not "no binding", with one exception: a server folder that is a link to nothing (its target is not there, not
    // merely out of reach) holds nothing at all (no record, no binding), so it binds nothing, as a missing folder does;
    // the verbs that need the folder refuse it. A target that cannot be reached (no permission, any other error) refuses.
    let cores = file.parent().map(Path::to_path_buf).unwrap_or_default();
    let server = cores.parent().map(Path::to_path_buf).unwrap_or_default();
    for (dir, is_server) in [(&server, true), (&cores, false)] {
        match std::fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(m)
                if is_server
                    && m.file_type().is_symlink()
                    && std::fs::metadata(dir)
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(None);
            }
            _ => return Err(evidence::unreadable()),
        }
    }
    let v = match evidence::read(&file) {
        Evidence::Absent => return Ok(None),
        Evidence::Unreadable => return Err(evidence::unreadable()),
        Evidence::Present(v) => v,
    };
    let session_ok = v.get("session").and_then(Value::as_str) == Some(scope.session.as_str());
    match (v.get("schema").and_then(Value::as_u64), session_ok) {
        (Some(SCHEMA), true) => v.get("hcCore").and_then(CoreKey::from_json),
        _ => None,
    }
    .map(Some)
    .ok_or_else(|| Refusal::internal("the team's hc core record is malformed"))
}

/// 2 `core` when the caller is a person or an unproven agent whose core is not its team's bound core. File reads
/// only, before any hc call. A proven member is on its team's core by construction (its terminal's environment is
/// its core's) and is not compared; a team with no binding is not checked.
pub fn guard(ctx: &Ctx, caller: &Caller, scope: &Scope) -> Res<()> {
    act_on(caller.member.is_none(), scope);
    let team = bound(ctx, scope)?; // an untrusted binding refuses every caller, a member too
    match team {
        Some(team) if caller.member.is_none() => compare(&team, ctx),
        _ => Ok(()),
    }
}

/// `guard` for a caller already known to be no proven member (`up`'s person, a bar's opener).
pub fn check(ctx: &Ctx, scope: &Scope) -> Res<()> {
    act_on(true, scope);
    match bound(ctx, scope)? {
        Some(team) => compare(&team, ctx),
        None => Ok(()),
    }
}

fn compare(team: &CoreKey, ctx: &Ctx) -> Res<()> {
    let mine = CoreKey::of(&ctx.env);
    if team.same_core(&mine) {
        Ok(())
    } else {
        Err(refusal(team, &mine))
    }
}

/// The core a pane opened for `scope` must reach: the team's bound core when it has one, else the caller's. A
/// proven member may name its core differently from the person who bound the team (hc gives its terminal the
/// core's own environment), so its panes get the binding's names, which every person of the team uses.
pub fn for_panes(ctx: &Ctx, scope: &Scope) -> Res<CoreKey> {
    Ok(bound(ctx, scope)?.unwrap_or_else(|| CoreKey::of(&ctx.env)))
}

/// Whether `scope` has no member record of its own session: no lifecycle or pre-lifecycle record names it. A
/// member folder with no record yet (a launch in progress, in any session) is not one; a record that cannot be
/// read counts, since it may be this session's.
pub fn unrecorded(ctx: &Ctx, scope: &Scope) -> bool {
    use crate::agents::gens::Member;
    let Ok(members) = crate::agents::gens::members(&scope.agents(&ctx.state_root)) else {
        return false;
    };
    members.into_iter().all(|(_, _, m)| {
        let record = match &m {
            Member::Absent => return true,
            Member::Unreadable(_) => return false,
            Member::Pre(r) => r,
            Member::Life(g) => g.record(),
        };
        record
            .get("session")
            .and_then(Value::as_str)
            .is_some_and(|s| s != scope.session)
    })
}

/// Under the team lock, before a launch: binds a team that has no binding and no member record to the caller's core,
/// so of two callers on two cores racing into an empty team exactly one binds it and the other is refused; then
/// `guard`. A team with member records and no binding (an earlier build's) stays unbound.
pub fn bind(ctx: &Ctx, caller: &Caller, scope: &Scope, empty: bool) -> Res<()> {
    let file = path(ctx, scope);
    let had = bound(ctx, scope)?.is_some();
    if !had && empty {
        // Each missing level is made private, as the state folders are (`private_folder`).
        if let Some(dir) = file.parent() {
            crate::agents::spawn::private_folder(ctx, dir)?;
        }
        let body = json!({"schema": SCHEMA, "session": scope.session,
            "hcCore": CoreKey::of(&ctx.env).to_json()});
        // A racer that linked first wins; the guard below then compares against its core.
        crate::state::fs::claim_json(&file, &body)?;
    }
    if had || empty {
        flush(ctx, scope)?;
    }
    guard(ctx, caller, scope)
}

/// Before every launch of a bound team (`core_launch::forward`: a new member, a restore, a recovery, a retry), not
/// only the one that made the binding: the binding's folder and the server folder are flushed, so an earlier flush
/// that failed is retried before any member record the binding guards. A team with no binding has nothing to flush.
pub fn flush(ctx: &Ctx, scope: &Scope) -> Res<()> {
    let file = path(ctx, scope);
    if bound(ctx, scope)?.is_none() {
        return Ok(());
    }
    if let Some(dir) = file.parent() {
        crate::state::fs::sync_dir(dir)?;
        if let Some(key) = dir.parent() {
            crate::state::fs::sync_dir(key)?;
        }
    }
    Ok(())
}

/// 2 `core`: the caller reaches another hc core than the one its team is bound to.
pub fn refusal(team: &CoreKey, caller: &CoreKey) -> Refusal {
    Refusal {
        code: 2,
        check: "core",
        message: format!(
            "this team runs on the hc core of {}, but this shell names {}; hc picks a core by HC_SOCKET when it is set, else by HC_SESSION, so a session alone and a socket alone are two cores here: {}",
            team.describe(),
            caller.describe(),
            team.fix()
        ),
        reason: None,
        leftover: None,
        details: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::fixture::World;

    fn key(session: Option<&str>, socket: Option<&str>) -> CoreKey {
        CoreKey {
            session: session.map(str::to_owned),
            socket: socket.map(str::to_owned),
        }
    }

    #[test]
    fn an_empty_or_unset_variable_is_none() {
        for env in [
            Env::from_pairs::<&str, &str>([]),
            Env::from_pairs([("HC_SESSION", ""), ("HC_SOCKET", "")]),
        ] {
            assert_eq!(CoreKey::of(&env), CoreKey::default());
        }
        let env = Env::from_pairs([("HC_SESSION", "sw-1"), ("HC_SOCKET", "/s/h.sock")]);
        assert_eq!(CoreKey::of(&env), key(Some("sw-1"), Some("/s/h.sock")));
    }

    #[cfg(unix)]
    #[test]
    fn unix_reads_only_the_upper_case_names() {
        let env = Env::from_pairs([("hc_session", "a"), ("Hc_Socket", "/s")]);
        assert_eq!(CoreKey::of(&env), CoreKey::default());
    }

    #[cfg(windows)]
    #[test]
    fn windows_reads_any_case() {
        let env = Env::from_pairs([("hc_session", "a"), ("Hc_Socket", "/s")]);
        assert_eq!(CoreKey::of(&env), key(Some("a"), Some("/s")));
    }

    #[test]
    fn json_round_trips_and_refuses_anything_else() {
        for k in [
            CoreKey::default(),
            key(Some("a"), None),
            key(None, Some("/s")),
            key(Some("a"), Some("/s")),
        ] {
            assert_eq!(CoreKey::from_json(&k.to_json()), Some(k));
        }
        for bad in [
            json!(null),
            json!("a"),
            json!({}),
            json!({"session": null}),
            json!({"session": 1, "socket": null}),
            json!({"session": "", "socket": null}),
        ] {
            assert_eq!(CoreKey::from_json(&bad), None, "{bad}");
        }
    }

    #[test]
    fn a_socket_decides_the_core_else_the_session() {
        let pairs = [
            (key(None, None), key(None, None), true),
            (key(Some("a"), None), key(Some("a"), None), true),
            (key(Some("a"), None), key(Some("b"), None), false),
            (key(Some("a"), None), key(None, None), false),
            (key(Some("a"), Some("/s")), key(Some("b"), Some("/s")), true),
            (key(None, Some("/s")), key(Some("a"), Some("/s")), true),
            (
                key(Some("a"), Some("/s")),
                key(Some("a"), Some("/t")),
                false,
            ),
            (key(Some("a"), Some("/s")), key(Some("a"), None), false),
        ];
        for (a, b, same) in pairs {
            assert_eq!(a.same_core(&b), same, "{a:?} {b:?}");
            assert_eq!(b.same_core(&a), same, "{b:?} {a:?}");
        }
    }

    #[test]
    fn panes_get_both_variables_empty_for_none() {
        assert_eq!(
            CoreKey::default().pane_vars(),
            ["HC_SESSION=".to_string(), "HC_SOCKET=".to_string()]
        );
        assert_eq!(
            key(Some("sw-1"), Some("/s/h.sock")).pane_vars(),
            [
                "HC_SESSION=sw-1".to_string(),
                "HC_SOCKET=/s/h.sock".to_string()
            ]
        );
    }

    #[test]
    fn a_session_alone_and_a_socket_alone_refuse_with_the_line_to_run() {
        let team = key(None, Some("/s/sw default.sock"));
        let mine = key(Some("sw-1a2b"), None);
        assert!(!team.same_core(&mine));
        let r = refusal(&team, &mine);
        assert!(
            r.message
                .contains("HC_SESSION=(unset) HC_SOCKET=/s/sw default.sock"),
            "{}",
            r.message
        );
        assert!(
            r.message
                .contains("names HC_SESSION=sw-1a2b HC_SOCKET=(unset)"),
            "{}",
            r.message
        );
        // The refusal ends with this host's line: PowerShell on Windows, POSIX sh elsewhere.
        assert!(r.message.ends_with(&team.fix()), "{}", r.message);
        assert_eq!(
            team.fix_for(false),
            "run `unset HC_SESSION; export HC_SOCKET='/s/sw default.sock'` and try again"
        );
    }

    #[test]
    fn the_windows_line_is_powershell() {
        let k = key(None, Some(r"\\.\pipe\sw-1"));
        assert_eq!(
            k.fix_for(true),
            r"run `Remove-Item Env:HC_SESSION -ErrorAction SilentlyContinue; $env:HC_SOCKET = '\\.\pipe\sw-1'` and try again"
        );
        assert_eq!(
            key(Some("it's"), None).fix_for(true),
            "run `$env:HC_SESSION = 'it''s'; Remove-Item Env:HC_SOCKET -ErrorAction SilentlyContinue` and try again"
        );
        assert_eq!(
            key(Some("a"), None).fix_for(false),
            "run `export HC_SESSION=a; unset HC_SOCKET` and try again"
        );
    }

    #[test]
    fn the_refusal_names_both_cores() {
        let r = refusal(&key(Some("sw-1"), None), &key(None, None));
        assert_eq!((r.code, r.check), (2, "core"));
        assert!(
            r.message.contains("HC_SESSION=sw-1 HC_SOCKET=(unset)"),
            "{}",
            r.message
        );
        assert!(
            r.message
                .contains("names HC_SESSION=(unset) HC_SOCKET=(unset)"),
            "{}",
            r.message
        );
    }

    fn on(w: &mut World, pairs: &[(&str, &str)]) {
        let mut env: Vec<(String, String)> = w
            .ctx
            .env
            .iter()
            .filter(|(k, _)| !k.starts_with("HC_"))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        env.extend(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        w.ctx.env = Env::from_pairs(env);
    }

    #[test]
    fn the_first_launch_binds_and_another_core_is_refused() {
        let mut w = World::human("");
        let caller = w.caller();
        let scope = Scope::of(&caller);
        assert_eq!(bound(&w.ctx, &scope).unwrap(), None);
        on(&mut w, &[("HC_SESSION", "b")]);
        bind(&w.ctx, &caller, &scope, true).unwrap();
        assert_eq!(bound(&w.ctx, &scope).unwrap(), Some(key(Some("b"), None)));
        guard(&w.ctx, &caller, &scope).unwrap();
        // Another core: refused, and binding again never moves the team.
        on(&mut w, &[("HC_SESSION", "a")]);
        assert_eq!(guard(&w.ctx, &caller, &scope).unwrap_err().check, "core");
        assert_eq!(
            bind(&w.ctx, &caller, &scope, true).unwrap_err().check,
            "core"
        );
        assert_eq!(bound(&w.ctx, &scope).unwrap(), Some(key(Some("b"), None)));
        // The default core is a core too.
        on(&mut w, &[]);
        assert_eq!(guard(&w.ctx, &caller, &scope).unwrap_err().check, "core");
    }

    #[test]
    fn a_proven_member_is_never_compared() {
        let mut w = World::human("");
        let mut caller = w.caller();
        let scope = Scope::of(&caller);
        on(&mut w, &[("HC_SESSION", "b")]);
        bind(&w.ctx, &caller, &scope, true).unwrap();
        on(&mut w, &[("HC_SESSION", "a")]);
        caller.member = Some("aaaaaaaaaaaa".into());
        guard(&w.ctx, &caller, &scope).unwrap();
        bind(&w.ctx, &caller, &scope, true).unwrap();
    }

    #[test]
    fn a_team_with_records_and_no_binding_stays_unbound() {
        let mut w = World::human("");
        let caller = w.caller();
        let scope = Scope::of(&caller);
        on(&mut w, &[("HC_SESSION", "a")]);
        bind(&w.ctx, &caller, &scope, false).unwrap();
        assert_eq!(bound(&w.ctx, &scope).unwrap(), None);
        on(&mut w, &[("HC_SESSION", "b")]);
        guard(&w.ctx, &caller, &scope).unwrap();
    }

    #[test]
    fn an_untrusted_binding_refuses_and_never_reads_as_none() {
        let w = World::human("");
        let caller = w.caller();
        let scope = Scope::of(&caller);
        let file = path(&w.ctx, &scope);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        for bad in [
            json!({"schema": 1, "session": "$9", "hcCore": {"session": null, "socket": null}}),
            json!({"schema": 2, "session": scope.session, "hcCore": {"session": null, "socket": null}}),
            json!({"schema": 1, "session": scope.session, "hcCore": "a"}),
        ] {
            std::fs::write(&file, bad.to_string()).unwrap();
            assert_eq!(
                guard(&w.ctx, &caller, &scope).unwrap_err().check,
                "internal",
                "{bad}"
            );
        }
        std::fs::write(&file, b"{not json").unwrap();
        assert!(guard(&w.ctx, &caller, &scope).is_err());
        // A proven member is not compared, but an untrusted binding refuses it too.
        let mut member = caller.clone();
        member.member = Some("aaaaaaaaaaaa".into());
        assert!(guard(&w.ctx, &member, &scope).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_cores_folder_that_is_a_link_refuses() {
        let w = World::human("");
        let caller = w.caller();
        let scope = Scope::of(&caller);
        let dir = path(&w.ctx, &scope).parent().unwrap().to_path_buf();
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(w.ctx.state_root.join("nowhere"), &dir).unwrap();
        assert!(bound(&w.ctx, &scope).is_err());
        assert!(guard(&w.ctx, &caller, &scope).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_server_folder_that_is_a_link_refuses_unless_it_leads_nowhere() {
        let w = World::human("");
        let caller = w.caller();
        let scope = Scope::of(&caller);
        let server = w.ctx.state_root.join(&scope.key);
        let _ = std::fs::remove_dir_all(&server);
        std::fs::create_dir_all(&w.ctx.state_root).unwrap();
        // A link leading nowhere holds no binding.
        std::os::unix::fs::symlink(w.ctx.state_root.join("nowhere"), &server).unwrap();
        assert_eq!(bound(&w.ctx, &scope).unwrap(), None);
        // A link to a real folder, holding a binding there, is never read through.
        let elsewhere = w.ctx.state_root.join("elsewhere");
        std::fs::create_dir_all(elsewhere.join("cores")).unwrap();
        std::fs::remove_file(&server).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &server).unwrap();
        assert!(bound(&w.ctx, &scope).is_err());
        // A link whose target cannot be reached (a folder on the way it may not search) is not "nowhere": it refuses.
        std::fs::remove_file(&server).unwrap();
        let shut = w.ctx.state_root.join("shut");
        std::fs::create_dir_all(shut.join("team")).unwrap();
        std::os::unix::fs::symlink(shut.join("team"), &server).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
        let reached = std::fs::metadata(&server);
        let got = bound(&w.ctx, &scope);
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root can search any folder; there the link reaches its real folder, which also refuses.
        if let Err(e) = reached {
            assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
        }
        assert!(got.is_err(), "{got:?}");
    }

    #[test]
    fn every_lock_compares_a_person_on_the_teams_it_acts_on() {
        let mut w = World::human("");
        let caller = w.caller();
        let scope = Scope::of(&caller);
        on(&mut w, &[("HC_SESSION", "b")]);
        bind(&w.ctx, &caller, &scope, true).unwrap();
        on(&mut w, &[("HC_SESSION", "a")]);
        reset();
        act_on(true, &scope);
        let team = crate::agents::lock(&w.ctx, &scope.team_lock(), || Ok(()));
        assert_eq!(team.unwrap_err().check, "core");
        let tried = crate::agents::try_lock(&w.ctx, &scope.team_lock(), || Ok(()));
        assert_eq!(tried.unwrap_err().check, "core");
        // A lock whose key names no session (a member's) still checks the teams the verb acts on.
        let member = crate::agents::lock(&w.ctx, &scope.member_lock("aaaaaaaaaaaa"), || Ok(()));
        assert_eq!(member.unwrap_err().check, "core");
        // A proven member's verb is not compared.
        reset();
        act_on(false, &scope);
        crate::agents::lock(&w.ctx, &scope.team_lock(), || Ok(())).unwrap();
        crate::agents::lock(&w.ctx, &scope.member_lock("aaaaaaaaaaaa"), || Ok(())).unwrap();
        reset();
    }

    #[test]
    fn a_failed_flush_of_the_binding_is_retried_by_the_next_launch() {
        let mut w = World::human("");
        let caller = w.caller();
        let scope = Scope::of(&caller);
        on(&mut w, &[("HC_SESSION", "b")]);
        let cores = path(&w.ctx, &scope).parent().unwrap().to_path_buf();
        crate::state::fs::fail_sync_dir(Some(&cores));
        assert!(bind(&w.ctx, &caller, &scope, true).is_err());
        // The binding is visible, but the next launch flushes it again before it goes on.
        assert!(bound(&w.ctx, &scope).unwrap().is_some());
        assert!(bind(&w.ctx, &caller, &scope, false).is_err());
        crate::state::fs::fail_sync_dir(None);
        bind(&w.ctx, &caller, &scope, false).unwrap();
    }

    #[test]
    fn every_launch_flushes_a_bound_team_and_an_unbound_one_has_nothing_to_flush() {
        let mut w = World::human("");
        let caller = w.caller();
        let scope = Scope::of(&caller);
        let cores = path(&w.ctx, &scope).parent().unwrap().to_path_buf();
        crate::state::fs::fail_sync_dir(Some(&cores));
        flush(&w.ctx, &scope).unwrap();
        crate::state::fs::fail_sync_dir(None);
        on(&mut w, &[("HC_SESSION", "b")]);
        bind(&w.ctx, &caller, &scope, true).unwrap();
        crate::state::fs::fail_sync_dir(Some(&cores));
        assert!(flush(&w.ctx, &scope).is_err());
        crate::state::fs::fail_sync_dir(None);
        flush(&w.ctx, &scope).unwrap();
    }

    #[test]
    fn under_the_lock_a_person_is_compared_and_a_member_is_not() {
        let mut w = World::human("");
        let caller = w.caller();
        let scope = Scope::of(&caller);
        on(&mut w, &[("HC_SESSION", "b")]);
        bind(&w.ctx, &caller, &scope, true).unwrap();
        on(&mut w, &[("HC_SESSION", "a")]);
        reset();
        act_on(true, &scope);
        assert_eq!(under(&w.ctx, "member|x|y").unwrap_err().check, "core");
        reset();
        act_on(false, &scope);
        under(&w.ctx, "member|x|y").unwrap();
        // A team lock names its own scope even when the verb acts on none.
        reset();
        under(&w.ctx, &scope.team_lock()).unwrap();
        reset();
    }

    // A side bar's worker thread checks what its verb acts on, as the verb's own thread does: what a resolution set
    // travels in the bar's `Seed`.
    #[test]
    fn a_bar_worker_thread_checks_the_teams_its_verb_acts_on() {
        let mut w = World::human("");
        let caller = w.caller();
        let scope = Scope::of(&caller);
        on(&mut w, &[("HC_SESSION", "b")]);
        bind(&w.ctx, &caller, &scope, true).unwrap();
        on(&mut w, &[("HC_SESSION", "a")]);
        reset();
        act_on(true, &scope);
        let seed = crate::sidebar::jobs::Seed::of(&w.ctx);
        reset();
        let key = scope.member_lock("aaaaaaaaaaaa");
        let got = std::thread::spawn(move || {
            let ctx = seed.host();
            under(&ctx, &key).map_err(|e| e.check)
        })
        .join()
        .unwrap();
        assert_eq!(got, Err("core"));
    }

    #[test]
    fn panes_get_the_bound_core_else_the_callers() {
        let mut w = World::human("");
        let caller = w.caller();
        let scope = Scope::of(&caller);
        on(&mut w, &[("HC_SOCKET", "/c/h.sock")]);
        assert_eq!(
            for_panes(&w.ctx, &scope).unwrap(),
            key(None, Some("/c/h.sock"))
        );
        bind(&w.ctx, &caller, &scope, true).unwrap();
        // A member whose terminal names the same core another way gets the binding's names for its panes.
        on(&mut w, &[("HC_SESSION", "c"), ("HC_SOCKET", "/c/h.sock")]);
        assert_eq!(
            for_panes(&w.ctx, &scope).unwrap(),
            key(None, Some("/c/h.sock"))
        );
    }

    #[test]
    fn unrecorded_ignores_other_sessions_and_folders_without_a_record() {
        let w = World::human("");
        let caller = w.caller();
        let scope = Scope::of(&caller);
        assert!(unrecorded(&w.ctx, &scope));
        let agents = scope.agents(&w.ctx.state_root);
        // A launch in progress in any session: a member folder with no record yet.
        std::fs::create_dir_all(agents.join("bbbbbbbbbbbb")).unwrap();
        assert!(unrecorded(&w.ctx, &scope));
        // Another session's record.
        let other = agents.join("cccccccccccc");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(
            other.join("record.json"),
            json!({"lifecycle": 1, "id": "cccccccccccc", "session": "$999"}).to_string(),
        )
        .unwrap();
        assert!(unrecorded(&w.ctx, &scope));
        // This session's record.
        let mine = agents.join("dddddddddddd");
        std::fs::create_dir_all(&mine).unwrap();
        std::fs::write(
            mine.join("record.json"),
            json!({"lifecycle": 1, "id": "dddddddddddd", "session": scope.session}).to_string(),
        )
        .unwrap();
        assert!(!unrecorded(&w.ctx, &scope));
    }
}
