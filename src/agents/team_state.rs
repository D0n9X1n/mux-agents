//! The one writer of `record.json` and `desired.json` (state-0 S3), and of `view.json` (S4).
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::caller::Caller;
use crate::ctx::Ctx;
use crate::error::{Refusal, Res};
use crate::state::evidence;
use crate::state::fs::{write_json, write_json_durable};
use crate::util::utc_o;

/// A core id as the goals record keys it: lowercase (so one lock and one file on a case-insensitive volume), only
/// `a-z0-9-`, 1 to 64 characters, never a Windows device name.
pub fn canonical_core_id(core_id: &str) -> Result<String, &'static str> {
    let id = core_id.to_ascii_lowercase();
    let ok = !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    let device = matches!(id.as_str(), "con" | "prn" | "aux" | "nul")
        || (id.len() == 4
            && (id.starts_with("com") || id.starts_with("lpt"))
            && id.as_bytes()[3].is_ascii_digit());
    if !ok || device {
        return Err("not a core id");
    }
    Ok(id)
}

/// The largest goals record written: well under the state reader's 1 MB, so a written record always reads back.
pub const GOALS_MAX: usize = 512 * 1024;

/// The goals record of hc core `core_id` (R11), `<state root>/goals/<core id>.json`: under the record's lock, read
/// (`read_goals`), changed by `f`, and on success on disk before it returns. A change is written durably, only while
/// it stays within `GOALS_MAX`, after every folder on its path is flushed into its parent. A success that changes
/// nothing (the same goal again, a retry after a flush failed) flushes the record and those folders again, so success
/// always means on disk. The outer `Res` is the lock and the files; the inner `Result` is `f`'s own answer.
pub fn goals<T, E: From<&'static str>>(
    ctx: &Ctx,
    core_id: &str,
    f: impl FnOnce(&mut crate::goals::Goals) -> Result<T, E>,
) -> Res<Result<T, E>> {
    let core_id = canonical_core_id(core_id).map_err(Refusal::internal)?;
    let dir = ctx.state_root.join("goals");
    let path = dir.join(format!("{core_id}.json"));
    goals_lock(ctx, &dir, &core_id, || {
        let (mut goals, present) = read_goals(ctx, &dir, &path, &core_id)?;
        let before = goals.clone();
        let out = f(&mut goals);
        if out.is_err() {
            return Ok(out);
        }
        // A flush that fails after the record is in place: the change may stand. Said so, so the person lists before
        // retrying, never told that nothing happened.
        let unconfirmed = || {
            Refusal::internal(
                "the goals record may have been recorded but was not confirmed on disk; check with goal -List",
            )
        };
        if goals != before {
            let json = goals.to_json();
            if json.to_string().len() > GOALS_MAX {
                return Ok(Err(E::from(
                    "too many goals on this core: clear some first",
                )));
            }
            #[cfg(unix)]
            crate::state::private_unix::private_dirs(&ctx.state_root, &[&dir])?;
            #[cfg(windows)]
            crate::state::private_windows::private_dirs(&[&dir])?;
            // Every folder on the path, made just now or by an earlier call, is in its parent before the record.
            flush_goals_path(&dir, &ctx.state_root)?;
            write_json_durable(&path, &json).map_err(|_| unconfirmed())?;
        } else if present {
            crate::state::fs::sync_file(&path)
                .and_then(|()| flush_goals_path(&dir, &ctx.state_root))
                .map_err(|_| unconfirmed())?;
        }
        Ok(out)
    })
}

/// The goals record of hc core `core_id` as it is (`read_goals`), for `goal -List` and every other read: nothing is
/// written, flushed, created or locked, so a list never reports a flush failure and never makes a folder or a lock
/// file. It reads lock-free: every write replaces the record whole by a rename (`write_json_durable`), so a reader
/// sees the record before or after a change, never a part of one.
pub fn goals_read(ctx: &Ctx, core_id: &str) -> Res<crate::goals::Goals> {
    let core_id = canonical_core_id(core_id).map_err(Refusal::internal)?;
    let dir = ctx.state_root.join("goals");
    let path = dir.join(format!("{core_id}.json"));
    read_goals(ctx, &dir, &path, &core_id).map(|(g, _)| g)
}

/// Under the goals lock, records what the goal keeper gave the agent at `address`: the change it received, and the
/// idle period it was nudged for (each when given). A clear received ends the agent's entry (nothing is owed to it
/// any more), so a record whose goals are all cleared and given ends up empty. Written as every change is
/// (`goals`): durably, within the cap.
pub fn goals_delivered(
    ctx: &Ctx,
    core_id: &str,
    address: &str,
    received: Option<crate::goals::keeper_spec::Received>,
    nudged: Option<crate::goals::nudge::Period>,
) -> Res<()> {
    let changed = goals(ctx, core_id, |g| {
        let cleared = received.as_ref().is_some_and(|r| r.goal.is_none());
        if cleared {
            g.delivery.remove(address);
            return Ok::<_, &'static str>(());
        }
        let entry = g.delivery.entry(address.to_string()).or_default();
        if received.is_some() {
            entry.received = received;
        }
        if nudged.is_some() {
            entry.nudged = nudged;
        }
        Ok(())
    })?;
    changed.map_err(Refusal::internal)
}

/// The goals record of hc core `core_id`, read under the goals lock and given to `f`; nothing is written or flushed.
/// The goal keeper's check right before a send: no change lands between this read and `f`'s answer.
pub fn goals_checked<T>(
    ctx: &Ctx,
    core_id: &str,
    f: impl FnOnce(&crate::goals::Goals) -> T,
) -> Res<T> {
    let core_id = canonical_core_id(core_id).map_err(Refusal::internal)?;
    let dir = ctx.state_root.join("goals");
    let path = dir.join(format!("{core_id}.json"));
    goals_lock(ctx, &dir, &core_id, || {
        read_goals(ctx, &dir, &path, &core_id).map(|(g, _)| f(&g))
    })
}

/// The record's lock. Unix: the per-user lock of the core id. Windows: a lock file in the goals folder itself
/// (`state::lock::admission_in`: a private folder, LockFileEx through `File::try_lock`), so every logon session of
/// the account that reaches this record takes the same lock; a `Local\` mutex is one logon session's only.
fn goals_lock<T>(ctx: &Ctx, dir: &Path, core_id: &str, f: impl FnOnce() -> Res<T>) -> Res<T> {
    let key = format!("goals-{core_id}");
    #[cfg(unix)]
    {
        let _ = dir;
        super::lock(ctx, &key, f)
    }
    #[cfg(windows)]
    {
        // The same rule as every lock, in every build: a test build's file lock is under its accepted test root
        // (refused 1 `state` without one), the release build's beside the record.
        let at = crate::state::lock::lock_allowed(ctx, dir)?;
        let held =
            || crate::state::lock::admission_in(ctx, &at, &key, crate::state::lock::LOCK_WAIT, f);
        // The crate's own tests also record the hold, as `super::lock` does on Unix.
        #[cfg(test)]
        return crate::testing::locked(&key, held);
        #[cfg(not(test))]
        return held();
    }
}

/// The record as stored, and whether a file is there. The state root and the goals folder are checked by a walk that
/// creates nothing (Unix: each owned by the user at 0700, no link; Windows: the root a folder with no junction or link
/// on its path, the goals folder private by its ACL, as every state writer checks the folders it owns). A root or
/// folder that is not there is no record; one that is there and fails is refused, so no record someone else may have
/// put there is ever listed. Only a definite "not found" of the file is no record: any other failure to look it up
/// refuses, with the path and the OS error. The file is read as a regular file only (a FIFO
/// or a link is refused unopened), at most `GOALS_MAX` bytes (a larger one is refused, so the cap holds on every read,
/// and so on every write, an identical retry included). It must hold each key once (`goals::duplicate_key`) and every
/// goal in it must pass the verb's own rules (`Goals::from_json`), else the whole record is refused.
fn read_goals(
    ctx: &Ctx,
    dir: &Path,
    path: &Path,
    core_id: &str,
) -> Res<(crate::goals::Goals, bool)> {
    let lookup = |at: &Path, e: std::io::Error| Refusal {
        code: 1,
        check: "state",
        message: format!(
            "the goals record cannot be looked up at {}: {e}",
            at.display()
        ),
        reason: None,
        leftover: None,
        details: Default::default(),
    };
    // A check-only walk: nothing is created, a missing root or goals folder is no record, and whatever is there gets
    // the write's own checks (a file where a folder should be is refused, never read as missing).
    #[cfg(unix)]
    let there = crate::state::private_unix::check_dirs(&ctx.state_root, &[dir])?;
    #[cfg(windows)]
    let there = crate::state::private_windows::check_root(&ctx.state_root)?
        && crate::state::private_windows::check_dir(dir)?;
    if !there {
        return Ok((crate::goals::Goals::new(core_id), false));
    }
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Err(Refusal::internal("the goals record is not readable")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((crate::goals::Goals::new(core_id), false));
        }
        Err(e) => return Err(lookup(path, e)),
    }
    let text = read_capped_record(path).map_err(|e| lookup(path, e))?;
    let Some(text) = text else {
        return Err(Refusal {
            code: 1,
            check: "state",
            message: format!(
                "the goals record {} is larger than {GOALS_MAX} bytes: remove goals from it, or the file, then set the goal again",
                path.display()
            ),
            reason: None,
            leftover: None,
            details: Default::default(),
        });
    };
    let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text);
    let v: Value = serde_json::from_slice(text)
        .map_err(|_| Refusal::internal("the goals record is not readable"))?;
    if crate::goals::duplicate_key(text) {
        return Err(refused_record(path));
    }
    crate::goals::Goals::from_json(&v)
        .filter(|g| g.core_id == core_id)
        .map(|g| (g, true))
        .ok_or_else(|| refused_record(path))
}

/// The record's bytes, or None when it is larger than `GOALS_MAX` (read at most one byte past it). On Windows the
/// file is opened sharing delete (std's default), so a read never blocks a write's replace.
fn read_capped_record(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(GOALS_MAX as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() <= GOALS_MAX).then_some(bytes))
}

/// The refusal of a record this version will not read (a goal the verb refuses, or another core's record): it names
/// the file and how to recover, so a person is never stuck with a record `goal` cannot change.
fn refused_record(path: &Path) -> Refusal {
    Refusal {
        code: 1,
        check: "state",
        message: format!(
            "the goals record {} holds a goal this version refuses: remove that goal from it, or the file, then set the goal again",
            path.display()
        ),
        reason: None,
        leftover: None,
        details: Default::default(),
    }
}

/// Flushes the goals folder, the state root, and every folder above it (`sync_ancestor`, skipped only where this user
/// cannot add an entry), so each folder a goal write made, now or in a call whose flush failed, is in its parent.
/// The paths are made absolute first: a relative root (`MUX_AGENTS_STATE` may be one on Windows) has the current folder
/// above it, which a lexical walk of the relative path never reaches.
fn flush_goals_path(dir: &Path, root: &Path) -> std::io::Result<()> {
    let (dir, root) = (std::path::absolute(dir)?, std::path::absolute(root)?);
    crate::state::fs::sync_dir(&dir)?;
    crate::state::fs::sync_dir(&root)?;
    for d in root
        .ancestors()
        .skip(1)
        .filter(|d| !d.as_os_str().is_empty())
    {
        crate::state::fs::sync_ancestor(d)?;
    }
    Ok(())
}

/// S1: a team is its anchor server key and session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub key: String,
    pub session: String,
}

impl Scope {
    /// The caller's state scope (reentry-6a E0): `scope::state`.
    pub fn of(caller: &Caller) -> Scope {
        super::scope::state(caller)
    }
    pub fn agents(&self, root: &Path) -> PathBuf {
        root.join(&self.key).join("agents")
    }
    /// S1: the spawn lock of the session, the key launch_hc already takes.
    pub fn team_lock(&self) -> String {
        format!("spawn|{}|{}", self.key, self.session)
    }
    pub fn member_lock(&self, id: &str) -> String {
        format!("member|{}|{id}", self.key)
    }
    /// S9: the gen lock, keyed by member id and generation.
    pub fn gen_lock(&self, id: &str, n: u64) -> String {
        gen_lock_key(&self.key, id, n)
    }
}

/// S9 (report-2b ambiguity 9): the gen lock of member `id`'s generation `n` in the team `key`. K4, K5 and outcome-2 name
/// this one lock.
pub fn gen_lock_key(key: &str, id: &str, n: u64) -> String {
    format!("gen|{key}|{id}.{n}")
}

/// A replay hook open runs before its body (adopt-3e registers its journal, release-1d gens::complete).
pub type Hook = fn(&Tx<'_>) -> Res<()>;
/// Replay hooks, in order (state-0 S3): adoption first (adopt-3e A6), then group B's.
pub(crate) const HOOKS: &[Hook] = &[
    super::adopt::replay,
    super::release::complete,
    super::settle::fence,
];

#[cfg(test)]
thread_local! {
    static TEST_HOOK: std::cell::Cell<Option<Hook>> = const { std::cell::Cell::new(None) };
}
#[cfg(test)]
pub fn test_hook(hook: Option<Hook>) {
    TEST_HOOK.with(|h| h.set(hook));
}

/// adopt-3e A-1 (test only): a pause each writer takes at its entry, before its member lock and read, so a test
/// can commit an adoption between the caller's read and the write. Taken once, then cleared.
#[cfg(test)]
type Pause = fn(&Ctx, &Scope);
#[cfg(test)]
thread_local! {
    static PAUSE: std::cell::Cell<Option<Pause>> = const { std::cell::Cell::new(None) };
}
#[cfg(test)]
pub fn pause_writes(p: Option<Pause>) {
    PAUSE.with(|c| c.set(p));
}
fn paused(_ctx: &Ctx, _scope: &Scope) {
    #[cfg(test)]
    if let Some(p) = PAUSE.with(|c| c.take()) {
        p(_ctx, _scope);
    }
}

/// The team lock held, every hook run.
pub struct Tx<'a> {
    pub ctx: &'a Ctx,
    pub scope: Scope,
}

/// Takes the team lock, runs every replay hook, then f.
pub fn open<T>(ctx: &Ctx, scope: &Scope, f: impl FnOnce(&Tx<'_>) -> Res<T>) -> Res<T> {
    open_except(ctx, scope, false, f)
}

/// restore-6c Task 7: `open`, with adoption's replay (`HOOKS[0]`) left to `f` when `skip_adopt`, so `up` reports it.
pub(crate) fn open_except<T>(
    ctx: &Ctx,
    scope: &Scope,
    skip_adopt: bool,
    f: impl FnOnce(&Tx<'_>) -> Res<T>,
) -> Res<T> {
    let from = usize::from(skip_adopt);
    super::lock(ctx, &scope.team_lock(), || hooked(ctx, scope, from, f))
}

/// open for a caller that already holds the team lock (launch_hc_locked, resume).
pub fn held<T>(ctx: &Ctx, scope: &Scope, f: impl FnOnce(&Tx<'_>) -> Res<T>) -> Res<T> {
    hooked(ctx, scope, 0, f)
}

fn hooked<T>(ctx: &Ctx, scope: &Scope, from: usize, f: impl FnOnce(&Tx<'_>) -> Res<T>) -> Res<T> {
    let tx = Tx {
        ctx,
        scope: scope.clone(),
    };
    for hook in &HOOKS[from..] {
        hook(&tx)?;
    }
    #[cfg(test)]
    if let Some(hook) = TEST_HOOK.with(|h| h.get()) {
        hook(&tx)?;
    }
    f(&tx)
}

/// Call 18b: what a record write requires of the record it reads under the member lock. Every condition is listed
/// here, so one table tests them all (call 19).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guard<'a> {
    /// No record.
    Create,
    /// A lifecycle record; `None`: no `pending` key; `Some(n)`: `pending.gen == n`.
    PendingGen { n: Option<u64> },
    /// A lifecycle record whose `pending` names generation `n` with hc name `hc_name` (this launch).
    Pending { n: u64, hc_name: &'a str },
    /// A lifecycle record whose `completing.gen == n` (group B clears `completing`).
    CompletingGen { n: u64 },
    /// adopt-3e AD-R1: any lifecycle record of the id (the topology writer).
    Life,
}

impl Guard<'_> {
    /// Whether the record read (None: absent) qualifies for member `id`. `abort` asks this of its own read too: one
    /// definition of ownership. Call 35: every guard but `Create` (which admits no record) needs the record's `id`
    /// to be `id`.
    pub fn admits(self, id: &str, record: Option<&Value>) -> bool {
        let Some(r) = record else {
            return self == Guard::Create;
        };
        if !super::gens::lifecycle(r) {
            return false;
        }
        // a3c call 47: a match only when both ids (and, for `Pending`, both hc names) are valid and equal.
        use super::ident;
        if !ident::same(
            ident::member_id,
            r.get("id").and_then(Value::as_str),
            Some(id),
        ) {
            return false;
        }
        let gen_of = |k: &str| r.get(k).and_then(|v| v.get("gen")).and_then(Value::as_u64);
        match self {
            Guard::Create => false,
            // A present key, `null` included, is a pending.
            Guard::PendingGen { n: None } => r.get("pending").is_none(),
            Guard::PendingGen { n: Some(n) } => gen_of("pending") == Some(n),
            Guard::Pending { n, hc_name } => {
                gen_of("pending") == Some(n)
                    && ident::same(
                        ident::hc_name,
                        r["pending"]["hcName"].as_str(),
                        Some(hc_name),
                    )
            }
            Guard::CompletingGen { n } => gen_of("completing") == Some(n),
            // adopt-3e AD-R1: the lifecycle and id checks above are the whole guard.
            Guard::Life => true,
        }
    }
}

/// R-W3: a record write or one of its flushes failed.
pub const NOT_WRITTEN: &str = "the member record could not be written";

fn not_written() -> Refusal {
    Refusal {
        code: 1,
        check: "state",
        message: NOT_WRITTEN.into(),
        reason: None,
        leftover: None,
        details: Default::default(),
    }
}

impl Tx<'_> {
    /// Call 18b, R-W2: the one lifecycle record writer. Under the member lock: one read through the walk
    /// (`gens::record`; a link at `<id>`, torn bytes: `evidence`), `guard.admits` of that read, `patch`, one
    /// `write_json_durable` (content, then the member folder); a created record also flushes `agents`.
    /// `Ok(None)`: the guard refused, nothing written and the patch never called. A patch error is returned and
    /// nothing is written; a refused or failed create makes no folder.
    pub fn record_write(
        &self,
        id: &str,
        guard: Guard<'_>,
        patch: impl FnOnce(&mut Map<String, Value>) -> Res<()>,
    ) -> Res<Option<Value>> {
        paused(self.ctx, &self.scope);
        let folder = self.folder(id);
        super::lock(self.ctx, &self.scope.member_lock(id), || {
            let read = super::gens::record(&folder).known()?;
            if !guard.admits(id, read.as_ref()) {
                return Ok(None);
            }
            let created = read.is_none();
            // `admits` takes only a lifecycle record (an object) or, for `Create`, none.
            let mut fields = match read {
                Some(Value::Object(m)) => m,
                _ => Map::new(),
            };
            patch(&mut fields)?;
            if created {
                fields.insert("lifecycle".into(), json!(1));
                fields.insert("id".into(), json!(id));
                super::spawn::private_folder(self.ctx, &folder).map_err(|_| not_written())?;
            }
            let record = Value::Object(fields);
            write_json_durable(&folder.join("record.json"), &record).map_err(|_| not_written())?;
            if created {
                let agents = self.scope.agents(&self.ctx.state_root);
                crate::state::fs::sync_dir(&agents).map_err(|_| not_written())?;
            }
            Ok(Some(record))
        })
    }

    /// launch-1 G1.5 and release-1d R4: one `record_write` guarded by `PendingGen { n: Some(n) }`. Sets
    /// `generation`, `hcAddress`, `team` and `launch.json`'s `hcName`, `launcherArgv`, `sessionId`; adds
    /// `completing` when given; drops `pending`. `Ok(Some(record))`: the record written. `Ok(None)`: pending is
    /// not n (the guard), nothing written. `internal`: the identity is incomplete. `evidence`: the record is
    /// Unreadable, including through a linked member folder. Neither error writes anything.
    pub fn promote(
        &self,
        id: &str,
        n: u64,
        launch: &Value,
        address: &str,
        team: &str,
        completing: Option<Value>,
    ) -> Res<Option<Value>> {
        let (Some(name), Some(argv), Some(sid)) = (
            launch.get("hcName").filter(|v| v.is_string()),
            launch.get("launcherArgv").filter(|v| v.is_array()),
            launch.get("sessionId").filter(|v| v.is_string()),
        ) else {
            return Err(Refusal::internal("incomplete launch identity"));
        };
        self.record_write(id, Guard::PendingGen { n: Some(n) }, |f| {
            for (k, v) in [
                ("generation", json!(n.to_string())),
                ("hcAddress", json!(address)),
                ("team", json!(team)),
                ("hcName", name.clone()),
                ("launcherArgv", argv.clone()),
                ("sessionId", sid.clone()),
            ] {
                f.insert(k.into(), v);
            }
            if let Some(c) = completing {
                f.insert("completing".into(), c);
            }
            f.remove("pending");
            Ok(())
        })
    }

    pub fn folder(&self, id: &str) -> PathBuf {
        self.scope.agents(&self.ctx.state_root).join(id)
    }

    /// The record as it is now; Unreadable refuses evidence.
    pub fn record(&self, id: &str) -> Res<Option<Value>> {
        evidence::read(&self.folder(id).join("record.json")).known()
    }

    /// Create-only, before any hc run: lifecycle 1, flushed with its folder entry.
    pub fn create(&self, id: &str, mut record: Value) -> Res<Value> {
        let folder = self.folder(id);
        super::spawn::private_folder(self.ctx, &folder)?;
        match evidence::read(&folder.join("record.json")) {
            evidence::Evidence::Absent => {}
            evidence::Evidence::Present(_) => {
                return Err(Refusal::internal("the member already has a record"));
            }
            evidence::Evidence::Unreadable => return Err(evidence::unreadable()),
        }
        record["lifecycle"] = json!(1);
        record["id"] = json!(id);
        write_json_durable(&folder.join("record.json"), &record)?;
        crate::state::fs::sync_dir(&self.scope.agents(&self.ctx.state_root))?;
        Ok(record)
    }

    /// Member lock, reread, set only the named fields and drop the named ones, write durably.
    pub fn patch(&self, id: &str, set: &[(&str, Value)], drop: &[&str]) -> Res<Value> {
        let folder = self.folder(id);
        super::lock(self.ctx, &self.scope.member_lock(id), || {
            let mut record = evidence::read(&folder.join("record.json"))
                .known()?
                .ok_or_else(|| Refusal::internal("the member has no record"))?;
            let fields = record
                .as_object_mut()
                .ok_or_else(|| Refusal::internal("the member record is not an object"))?;
            for (k, v) in set {
                fields.insert((*k).to_string(), v.clone());
            }
            for k in drop {
                fields.remove(*k);
            }
            write_json_durable(&folder.join("record.json"), &record)?;
            Ok(record)
        })
    }

    /// desired.json holds desired and at (state-0 S2). Reread under the member lock through the walk from the state
    /// root (A3a R5, b-calls 13): a link or a non-folder on the way, or an unreadable file, refuses and nothing is
    /// written. A failed write is `state`, `NOT_WRITTEN` (A3b R-W3).
    pub fn desired(&self, id: &str, running: bool) -> Res<()> {
        let word = if running { "running" } else { "stopped" };
        let body = json!({"desired": word, "at": utc_o(self.ctx.clock.now())});
        super::lock(self.ctx, &self.scope.member_lock(id), || {
            // Reread under the lock through the walk: a link or an unreadable file is refused, never replaced. The
            // path is named inline in each statement, so the S3 lint (tests/repo.rs) sees desired.json written here.
            super::gens::walk(&self.folder(id), &["desired.json"]).known()?;
            write_json_durable(&self.folder(id).join("desired.json"), &body)
                .map_err(|_| not_written())
        })
    }
}

/// The presentation fields view.json carries (views-6f V1).
pub const VIEW_FIELDS: [&str; 3] = ["pane", "window", "startCommand"];

/// views-6f ambiguity 2, v6f call 13: view.json's presentation key and recorded attach program, carried on the
/// presented record under names record.json never uses (record.json's own `session` is the team's).
pub const VIEW_KEY: [(&str, &str); 3] = [
    ("serverKey", "viewServerKey"),
    ("session", "viewSession"),
    ("attachProgram", "viewAttachProgram"),
];

/// S4: the member lock, then `view_held`; replaces the view, never another field. A view names its generation (V1,
/// ambiguity 7).
pub fn view(ctx: &Ctx, scope: &Scope, id: &str, v: &Value) -> Res<()> {
    paused(ctx, scope);
    if !v.get("gen").is_some_and(Value::is_u64) {
        return Err(Refusal::internal("a view names its generation"));
    }
    super::lock(ctx, &scope.member_lock(id), || view_held(ctx, scope, id, v))
}

/// PM call 20: the generation a member's identity stands for (`Status.subject`: pending when held, else active),
/// with the address and hc name its view must carry. Held: `pending.hcAddress`, `pending.hcName` (what
/// `Identity::held` reads, A3a 18a). Active: the record's `hcAddress` and `gens/<n>/launch.json`'s `hcName`, never
/// the record's (V1); launch.json Unreadable refuses `evidence`, Absent names none.
pub(crate) struct Subject {
    n: u64,
    address: Option<Value>,
    name: Option<String>,
}

pub(crate) fn subject_gen(g: &super::gens::Gen, s: &super::gens::Status) -> Res<Option<Subject>> {
    let Some(n) = s.subject else { return Ok(None) };
    let text = |v: Option<&Value>| {
        v.and_then(|v| v.get("hcName"))
            .and_then(Value::as_str)
            .map(String::from)
    };
    if s.held {
        let p = g.record().get("pending");
        let address = p.and_then(|p| p.get("hcAddress")).cloned();
        return Ok(Some(Subject {
            n,
            address,
            name: text(p),
        }));
    }
    let launch = g.read(n, "launch").known()?;
    let address = g.record().get("hcAddress").cloned();
    Ok(Some(Subject {
        n,
        address,
        name: text(launch.as_ref()),
    }))
}

impl Subject {
    /// The hc name the subject generation's view carries: the pending block's when held, else the active
    /// `launch.json`'s, never the record's (views-6f, v6f call 6).
    pub(crate) fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// V1, W1, the one predicate: `v` is this generation's view. A call 47: only a real identity owns: the address a
    /// non-empty string and the hcName an hc name (`core_identity::is_hc_name`), on both sides; an empty, null or
    /// missing value never matches another one.
    pub(crate) fn owns(&self, v: &Value) -> bool {
        v.get("gen").and_then(Value::as_u64) == Some(self.n)
            && self
                .address
                .as_ref()
                .and_then(Value::as_str)
                .filter(|a| !a.is_empty())
                .is_some_and(|a| v.get("hcAddress").and_then(Value::as_str) == Some(a))
            && self
                .name
                .as_deref()
                .filter(|h| super::core_identity::is_hc_name(h))
                .is_some_and(|h| v.get("hcName").and_then(Value::as_str) == Some(h))
    }
}

/// V1 (R1, R2, R4; PM call 20): a lifecycle record never presents its own pane, window or startCommand; view.json's
/// do, only when the subject generation owns it. No subject presents nothing. view.json is read before launch.json
/// (A3a: no view, no launch read); a torn launch.json refuses even beside a stale view.
pub fn presented(g: &super::gens::Gen, s: &super::gens::Status) -> Res<Value> {
    let mut record = g.record().clone();
    if let Some(r) = record.as_object_mut() {
        for k in VIEW_FIELDS {
            r.remove(k);
        }
        for (_, k) in VIEW_KEY {
            r.remove(k);
        }
    }
    if s.subject.is_none() {
        return Ok(record);
    }
    let Some(v) = super::gens::walk(g.folder(), &["view.json"]).known()? else {
        return Ok(record);
    };
    // v6f call 16: a view.json of the wrong JSON type is as unreadable as a torn one; only an absent one is "no view".
    if !v.is_object() {
        return Err(crate::state::evidence::unreadable());
    }
    if subject_gen(g, s)?.is_some_and(|sub| sub.owns(&v)) {
        for k in VIEW_FIELDS {
            if let Some(x) = v.get(k) {
                record[k] = x.clone();
            }
        }
        for (from, to) in VIEW_KEY {
            if let Some(x) = v.get(from) {
                record[to] = x.clone();
            }
        }
    }
    Ok(record)
}

/// S4 for a caller that holds the member lock (`view::create`, `view::adopt`, `view`): reads the member once (R1: one
/// `member_of`, one `status`) and writes only the subject generation's view (W1, PM call 20). A lifecycle member's
/// goes to view.json; a pre-lifecycle member's three view fields go into its record.json (ambiguity 1). Anything
/// else refuses 2 `target` and writes nothing; an unreadable member refuses `evidence`.
pub fn view_held(ctx: &Ctx, scope: &Scope, id: &str, v: &Value) -> Res<()> {
    use super::gens::{Member, member_of};
    let folder = scope.agents(&ctx.state_root).join(id);
    let member = member_of(&folder);
    #[cfg(test)]
    AFTER_READ.with(|h| {
        if let Some(h) = h.borrow_mut().as_mut() {
            h()
        }
    });
    match member {
        Member::Life(g) => match subject_gen(&g, &g.status()?)? {
            Some(sub) if sub.owns(v) => write_json(&folder.join("view.json"), v),
            _ => stale(),
        },
        Member::Pre(mut r) => {
            // `gen` is a reserved keyword in Rust 2024.
            let own = r
                .get("generation")
                .and_then(Value::as_str)
                .and_then(super::gens::plain_gen);
            // A call 47: the record's own address, a non-empty string, equal to the descriptor's (never None == None).
            let address = r
                .get("hcAddress")
                .and_then(Value::as_str)
                .filter(|a| !a.is_empty());
            if own.is_none()
                || v.get("gen").and_then(Value::as_u64) != own
                || address.is_none()
                || v.get("hcAddress").and_then(Value::as_str) != address
            {
                return stale();
            }
            for k in VIEW_FIELDS {
                r[k] = v.get(k).cloned().unwrap_or(Value::Null);
            }
            // Durable, as every record rewrite (v11).
            write_json_durable(&folder.join("record.json"), &r)
        }
        Member::Unreadable(e) => Err(e),
        Member::Absent => stale(), // PM call 15: no member, no view
    }
}

#[cfg(test)]
thread_local! {
    static AFTER_READ: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
}

/// Test seam (state-0 A-1): runs on this thread right after `view_held`'s one member read.
#[cfg(test)]
pub fn after_read(hook: Option<Box<dyn FnMut()>>) {
    AFTER_READ.with(|h| *h.borrow_mut() = hook);
}

fn stale<T>() -> Res<T> {
    crate::error::refuse(
        2,
        "target",
        "the view is not the member's subject generation",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::fixture::{ID, World};
    use std::cell::Cell;

    // A relative state root (MUX_AGENTS_STATE may be one on Windows): the goals flush walks its absolute path, so the
    // current folder, which holds the root's first component, is flushed into its parent too. Unit tests run in the
    // package folder, where `src/agents` is.
    #[test]
    fn a_relative_state_root_flushes_the_folder_holding_it() {
        let here = std::env::current_dir().unwrap();
        let (got, syncs) = crate::state::fs::record_syncs(|| {
            flush_goals_path(Path::new("src/agents"), Path::new("src"))
        });
        got.unwrap();
        assert!(
            syncs.contains(&here),
            "{} was not flushed: {syncs:?}",
            here.display()
        );
    }

    pub(super) fn world() -> (World, Scope) {
        let w = World::human("");
        w.state();
        let s = Scope::of(&w.caller());
        (w, s)
    }
    pub(super) fn record(w: &World) -> Value {
        crate::state::fs::read_json(&w.folder(ID).join("record.json"))
            .unwrap()
            .unwrap()
    }

    /// The view fields `presented` shows for record `r` beside `view` (None for a field it does not show).
    fn shown(w: &World, v: &Value) -> Res<[Option<Value>; 3]> {
        let f = w.folder(ID);
        crate::state::fs::write_json(&f.join("view.json"), v).unwrap();
        let r = super::view_tests::try_present(w)?;
        Ok(VIEW_FIELDS.map(|k| r.get(k).cloned()))
    }

    // V1 (a280e7 CRITICAL 1; audits A8-A11): gen, hcAddress and launch.json's hcName must be the active generation's;
    // a rejected view shows none of pane, window, startCommand, and never the record's own.
    #[test]
    fn only_the_active_generations_view_presents() {
        use crate::{agents::gens, state::evidence::publish};
        let (w, s) = world();
        let base = json!({"generation": "1", "hcAddress": "t1", "hcName": "m0123abcd", "pane": "%2",
            "window": "@2", "startCommand": "old"});
        open(&w.ctx, &s, |tx| tx.create(ID, base).map(|_| ())).unwrap();
        let f = w.folder(ID);
        publish(
            &gens::path(&f, 1, "launch"),
            &json!({"hcName": "m1111aaaa"}),
        )
        .unwrap();
        let good = json!({"pane": "%9", "window": "@5", "startCommand": "hc attach t1", "gen": 1,
            "hcAddress": "t1", "hcName": "m1111aaaa"});
        let none: [Option<Value>; 3] = [None, None, None];
        assert_eq!(
            shown(&w, &good).unwrap(),
            [
                Some(json!("%9")),
                Some(json!("@5")),
                Some(json!("hc attach t1"))
            ]
        );
        for (k, bad) in [
            ("gen", json!(0)),
            ("hcAddress", json!("t0")),
            ("hcName", json!("m0123abcd")),
        ] {
            let mut v = good.clone();
            v[k] = bad;
            assert_eq!(
                shown(&w, &v).unwrap(),
                none,
                "{k}: not the active generation's (hcName is launch.json's)"
            );
        }
        let mut v = good.clone();
        v.as_object_mut().unwrap().remove("gen");
        assert_eq!(shown(&w, &v).unwrap(), none, "a view without gen");
        std::fs::write(gens::path(&f, 1, "launch"), b"{\"hc").unwrap();
        assert_eq!(
            shown(&w, &good).map_err(|e| (e.code, e.check)).err(),
            Some((1, "evidence")),
            "torn launch.json"
        );
        std::fs::remove_file(gens::path(&f, 1, "launch")).unwrap();
        std::fs::create_dir(gens::path(&f, 1, "launch")).unwrap();
        assert_eq!(
            shown(&w, &good).map_err(|e| (e.code, e.check)).err(),
            Some((1, "evidence")),
            "launch.json a folder"
        );
        std::fs::remove_dir(gens::path(&f, 1, "launch")).unwrap();
        assert_eq!(
            shown(&w, &good).unwrap(),
            none,
            "no launch.json: no hcName to match"
        );
        std::fs::write(f.join("view.json"), b"{\"pa").unwrap();
        assert_eq!(
            super::view_tests::try_present(&w)
                .map_err(|e| (e.code, e.check))
                .err(),
            Some((1, "evidence")),
            "torn view"
        );
        let mut pending = record(&w);
        pending.as_object_mut().unwrap().remove("generation");
        pending["pending"] = json!({"gen": 1});
        crate::state::fs::write_json(&f.join("record.json"), &pending).unwrap();
        publish(
            &gens::path(&f, 1, "launch"),
            &json!({"hcName": "m1111aaaa"}),
        )
        .unwrap();
        assert_eq!(
            shown(&w, &good).unwrap(),
            none,
            "no active generation presents nothing"
        );
    }

    // Ambiguity 7: no writer makes a descriptor V1 rejects.
    #[test]
    fn a_view_without_gen_is_refused() {
        let (w, s) = world();
        let v0 = super::view_tests::at_gen(&w, &s, 0);
        for v in [json!({"pane": "P1"}), json!({"pane": "P1", "gen": "1"})] {
            let e = view(&w.ctx, &s, ID, &v).unwrap_err();
            assert_eq!((e.code, e.check), (1, "internal"), "{v}");
            assert_eq!(
                e.message, "unexpected error (a view names its generation)",
                "{v}"
            );
            assert!(!w.folder(ID).join("view.json").exists(), "{v}");
        }
        view(&w.ctx, &s, ID, &v0).unwrap();
    }

    #[test]
    fn create_marks_lifecycle_and_is_create_only() {
        let (w, s) = world();
        open(&w.ctx, &s, |tx| tx.create(ID, json!({"name": "worker"}))).unwrap();
        assert_eq!(record(&w)["lifecycle"], json!(1));
        assert_eq!(record(&w)["id"], json!(ID));
        let again = open(&w.ctx, &s, |tx| tx.create(ID, json!({"name": "other"})));
        assert!(again.is_err());
        assert_eq!(record(&w)["name"], "worker");
    }

    #[test]
    fn open_runs_hooks_under_the_team_lock_before_the_body() {
        fn hook(tx: &Tx<'_>) -> Res<()> {
            write_json(&tx.ctx.state_root.join("hook"), &json!(1))
        }
        let (w, s) = world();
        test_hook(Some(hook));
        let saw = open(&w.ctx, &s, |tx| Ok(tx.ctx.state_root.join("hook").exists()));
        test_hook(None);
        assert!(saw.unwrap());
        assert_eq!(w.fakes.locks()[0], format!("+{}", s.team_lock()));
    }

    // A patch, then a view write: both survive; the view never touches record.json.
    #[test]
    fn a_view_write_and_a_patch_both_survive() {
        let (w, s) = world();
        let v = super::view_tests::at_gen(&w, &s, 0);
        let folder = w.folder(ID);
        let seen = record(&w);
        let parent = json!("bbbbbbbbbbbb");
        open(&w.ctx, &s, |tx| {
            tx.patch(ID, &[("parentAgent", parent.clone())], &[])
                .map(|_| ())
        })
        .unwrap();
        let before = std::fs::read(folder.join("record.json")).unwrap();
        view(&w.ctx, &s, ID, &v).unwrap();
        assert_eq!(std::fs::read(folder.join("record.json")).unwrap(), before);
        let r = super::view_tests::present(&w);
        assert_eq!((&r["parentAgent"], &r["pane"]), (&parent, &json!("%9")));
        assert!(seen.get("pane").is_none());
    }

    // An erring write runs no dependent effect; the file is whole, old or new.
    #[test]
    fn an_erring_patch_runs_nothing_after_it() {
        let (w, s) = world();
        open(&w.ctx, &s, |tx| tx.create(ID, json!({"generation": "0"}))).unwrap();
        let ran = Cell::new(false);
        crate::state::fs::fail_durable_flush(Some(0));
        let got = open(&w.ctx, &s, |tx| {
            tx.patch(ID, &[("generation", json!("1"))], &[])?;
            ran.set(true);
            Ok(())
        });
        crate::state::fs::fail_durable_flush(None);
        assert!(got.is_err() && !ran.get());
        let r = evidence::read(&w.folder(ID).join("record.json"));
        assert!(matches!(r, evidence::Evidence::Present(_)));
    }

    #[test]
    fn patch_and_desired_take_the_member_lock_inside_the_team_lock() {
        let (w, s) = world();
        open(&w.ctx, &s, |tx| {
            tx.create(ID, json!({}))?;
            tx.patch(ID, &[("pending", json!({"gen": 1}))], &[])?;
            tx.patch(ID, &[], &["pending"])?;
            tx.desired(ID, false)
        })
        .unwrap();
        let locks = w.fakes.locks();
        assert_eq!(locks.first().unwrap(), &format!("+{}", s.team_lock()));
        assert!(locks.contains(&format!("+{}", s.member_lock(ID))));
        assert!(record(&w).get("pending").is_none());
        let d = crate::state::fs::read_json(&w.folder(ID).join("desired.json"));
        assert_eq!(d.unwrap().unwrap()["desired"], "stopped");
    }

    // S1, S9: the exact keys; the team lock is the spawn lock launch_hc takes.
    #[test]
    fn lock_keys_are_exact() {
        let s = Scope {
            key: "0123456789abcdef".into(),
            session: "$3".into(),
        };
        assert_eq!(s.team_lock(), "spawn|0123456789abcdef|$3");
        assert_eq!(s.member_lock(ID), "member|0123456789abcdef|aaaaaaaaaaaa");
        assert_eq!(s.gen_lock(ID, 2), "gen|0123456789abcdef|aaaaaaaaaaaa.2");
        assert_eq!(
            gen_lock_key("0123456789abcdef", ID, 2),
            "gen|0123456789abcdef|aaaaaaaaaaaa.2"
        );
        let (w, s) = world();
        let c = w.caller();
        assert_eq!(
            s.team_lock(),
            crate::agents::lock_key("spawn", &c, &c.session)
        );
    }

    // S3: replay hooks run while the team lock is held.
    #[test]
    fn hooks_run_inside_the_team_lock() {
        fn hook(tx: &Tx<'_>) -> Res<()> {
            super::super::lock(tx.ctx, "hook", || Ok(()))
        }
        let (w, s) = world();
        w.fakes.clear_log();
        crate::agents::core_fixture::online(&w);
        test_hook(Some(hook));
        let got = open(&w.ctx, &s, |_| Ok(()));
        test_hook(None);
        got.unwrap();
        assert!(
            w.fakes.hc_calls().is_empty(),
            "a hook with nothing to do called hc"
        );
        let t = s.team_lock();
        let want = [
            format!("+{t}"),
            "+hook".into(),
            "-hook".into(),
            format!("-{t}"),
        ];
        assert_eq!(w.fakes.locks(), want);
    }

    // S3: a refusing replay hook runs no body and patches nothing; its refusal is the answer.
    #[test]
    fn a_refusing_hook_runs_no_body_and_patches_nothing() {
        fn hook(_: &Tx<'_>) -> Res<()> {
            Err(evidence::unreadable())
        }
        let (w, s) = world();
        open(&w.ctx, &s, |tx| tx.create(ID, json!({"generation": "0"}))).unwrap();
        let at = w.folder(ID).join("record.json");
        let before = std::fs::read(&at).unwrap();
        let ran = Cell::new(false);
        test_hook(Some(hook));
        let got = open(&w.ctx, &s, |tx| {
            ran.set(true);
            tx.patch(ID, &[("generation", json!("1"))], &[]).map(|_| ())
        });
        test_hook(None);
        assert_eq!(got.map_err(|e| e.check), Err("evidence"));
        assert!(!ran.get(), "the body ran");
        assert_eq!(std::fs::read(&at).unwrap(), before);
    }

    fn member_locked(w: &World, s: &Scope, f: impl FnOnce(&Tx<'_>) -> Res<()>) -> Vec<String> {
        w.fakes.clear_log();
        open(&w.ctx, s, f).unwrap();
        w.fakes.locks()
    }

    // S3: patch and desired each take the member lock, inside the team lock.
    #[test]
    fn patch_and_desired_each_take_the_member_lock() {
        let (w, s) = world();
        open(&w.ctx, &s, |tx| tx.create(ID, json!({})).map(|_| ())).unwrap();
        let (t, m) = (s.team_lock(), s.member_lock(ID));
        let want = [
            format!("+{t}"),
            format!("+{m}"),
            format!("-{m}"),
            format!("-{t}"),
        ];
        let p = member_locked(&w, &s, |tx| {
            tx.patch(ID, &[("x", json!(1))], &[]).map(|_| ())
        });
        assert_eq!(p, want, "patch");
        let d = member_locked(&w, &s, |tx| tx.desired(ID, true));
        assert_eq!(d, want, "desired");
    }

    // S4 (a280e7 IMPORTANT 5): `view` takes the member lock once; `view_held` none (its caller holds it); the
    // reattach's key (`focus_identity`) is that same lock.
    #[test]
    fn view_takes_the_member_lock_only() {
        let (w, s) = world();
        let v = super::view_tests::at_gen(&w, &s, 0);
        w.fakes.clear_log();
        view(&w.ctx, &s, ID, &v).unwrap();
        let m = s.member_lock(ID);
        assert_eq!(w.fakes.locks(), [format!("+{m}"), format!("-{m}")]);
        w.fakes.clear_log();
        view_held(&w.ctx, &s, ID, &v).unwrap();
        assert!(w.fakes.locks().is_empty(), "view_held takes no lock");
        assert_eq!(
            crate::agents::lock_key("member", &w.caller(), ID),
            m,
            "focus_identity's key"
        );
    }

    // S3: create and desired are durable; a failed flush runs nothing after them.
    #[test]
    fn create_and_desired_are_durable() {
        let (w, s) = world();
        let ran = Cell::new(false);
        crate::state::fs::fail_durable_flush(Some(0));
        let got = open(&w.ctx, &s, |tx| {
            tx.create(ID, json!({}))?;
            ran.set(true);
            Ok(())
        });
        crate::state::fs::fail_durable_flush(None);
        assert!(got.is_err() && !ran.get(), "create");
        let (w, s) = world();
        open(&w.ctx, &s, |tx| tx.create(ID, json!({})).map(|_| ())).unwrap();
        crate::state::fs::fail_durable_flush(Some(0));
        let got = open(&w.ctx, &s, |tx| {
            tx.desired(ID, true)?;
            ran.set(true);
            Ok(())
        });
        crate::state::fs::fail_durable_flush(None);
        assert!(got.is_err() && !ran.get(), "desired");
    }

    // S3: desired rereads desired.json under the member lock; an unreadable one is refused, never replaced.
    #[test]
    fn desired_refuses_an_unreadable_file() {
        let (w, s) = world();
        open(&w.ctx, &s, |tx| tx.create(ID, json!({})).map(|_| ())).unwrap();
        let at = w.folder(ID).join("desired.json");
        std::fs::write(&at, b"{").unwrap();
        let got = open(&w.ctx, &s, |tx| tx.desired(ID, false));
        assert_eq!(got.map_err(|e| e.check), Err("evidence"));
        assert_eq!(std::fs::read(&at).unwrap(), b"{");
    }

    // cascade-3d C1, A3a R5, b-calls 13: desired.json is reread through the walk from the state root. A linked
    // member folder (Unix symlink; Windows directory symlink or junction) refuses `evidence` and the link's target
    // gains no desired.json. A failed flush is `state`, `NOT_WRITTEN`.
    #[test]
    fn desired_walks_from_the_state_root() {
        let w = World::human("");
        let s = Scope::of(&w.caller());
        let target = w._dir.path().join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(w.folder(ID).parent().unwrap()).unwrap();
        crate::testing::link_dir(&target, &w.folder(ID));
        let got = open(&w.ctx, &s, |tx| tx.desired(ID, false)).unwrap_err();
        assert_eq!(got.check, "evidence", "a linked member folder");
        assert!(
            !target.join("desired.json").exists(),
            "nothing written through the link"
        );
        std::fs::remove_dir(w.folder(ID))
            .or_else(|_| std::fs::remove_file(w.folder(ID)))
            .unwrap();
        std::fs::create_dir_all(w.folder(ID)).unwrap();
        crate::state::fs::fail_sync_dir(Some(&w.folder(ID)));
        let got = open(&w.ctx, &s, |tx| tx.desired(ID, false)).unwrap_err();
        crate::state::fs::fail_sync_dir(None);
        assert_eq!(
            (got.check, got.message.as_str()),
            ("state", NOT_WRITTEN),
            "a failed flush"
        );
    }
    // G1.5, B-R2: one patch sets generation, hcAddress, team and launch.json's identity, drops pending, adds
    // completing when given; only while pending names n (exactly once; otherwise `Ok(None)`, nothing written); an
    // incomplete identity writes nothing; the answer is the record written.
    #[test]
    fn promote_sets_the_identity_once_while_pending_names_n() {
        use crate::agents::life_fixture::hc_name;
        let (w, s) = world();
        let launch = json!({"hcName": hc_name(2), "launcherArgv": ["/x"], "sessionId": "sid-2"});
        let r0 = json!({"sessionId": "old", "pending": {"gen": 2}});
        open(&w.ctx, &s, |tx| tx.create(ID, r0).map(|_| ())).unwrap();
        let wrong = open(&w.ctx, &s, |tx| {
            tx.promote(ID, 1, &launch, "t2", "k:$3", None)
        });
        assert_eq!(wrong.map_err(|e| e.check), Ok(None), "pending is not 1");
        assert_eq!(record(&w)["sessionId"], "old", "a refused promotion wrote");
        let c = json!({"gen": 2, "intent": "ended"});
        let wrote = open(&w.ctx, &s, |tx| {
            tx.promote(ID, 2, &launch, "t2", "k:$3", Some(c.clone()))
        })
        .unwrap();
        let r = record(&w);
        assert_eq!(wrote.as_ref(), Some(&r), "the answer is the record written");
        assert_eq!(
            (&r["generation"], &r["hcAddress"], &r["team"]),
            (&json!("2"), &json!("t2"), &json!("k:$3"))
        );
        assert_eq!(
            (&r["hcName"], &r["sessionId"], &r["completing"]),
            (&json!(hc_name(2)), &json!("sid-2"), &c)
        );
        assert_eq!(r["launcherArgv"], json!(["/x"]));
        assert!(r.get("pending").is_none());
        let again = open(&w.ctx, &s, |tx| {
            tx.promote(ID, 2, &launch, "t2", "k:$3", None)
        });
        assert_eq!(again.map_err(|e| e.check), Ok(None), "exactly once");
        open(&w.ctx, &s, |tx| {
            tx.patch(ID, &[("pending", json!({"gen": 3}))], &[])
                .map(|_| ())
        })
        .unwrap();
        let before = std::fs::read(w.folder(ID).join("record.json")).unwrap();
        let bad = json!({"hcName": hc_name(3)});
        let got = open(&w.ctx, &s, |tx| tx.promote(ID, 3, &bad, "t3", "k:$3", None));
        assert_eq!(
            got.map_err(|e| e.check),
            Err("internal"),
            "incomplete identity"
        );
        assert_eq!(
            std::fs::read(w.folder(ID).join("record.json")).unwrap(),
            before
        );
    }

    // b-calls 13 (F9): `<agents>/<id>` is a link (`crate::testing::link_dir`: Unix symlink; Windows directory
    // symlink or junction; every OS) to a folder whose record has pending 2. promote refuses `evidence`; the target
    // record is byte-identical. The target sits outside `agents`, so the open hooks list only the link (Unreadable,
    // skipped).
    #[test]
    fn promote_never_writes_through_a_linked_member_folder() {
        use crate::agents::life_fixture::hc_name;
        let (w, s) = world();
        let launch = json!({"hcName": hc_name(2), "launcherArgv": ["/x"], "sessionId": "sid-2"});
        open(&w.ctx, &s, |tx| {
            tx.create(ID, json!({"pending": {"gen": 2}})).map(|_| ())
        })
        .unwrap();
        let real = w.folder(ID);
        let elsewhere = w.ctx.state_root.parent().unwrap().join("elsewhere");
        std::fs::rename(&real, &elsewhere).unwrap();
        crate::testing::link_dir(&elsewhere, &real);
        let before = std::fs::read(elsewhere.join("record.json")).unwrap();
        let got = open(&w.ctx, &s, |tx| {
            tx.promote(ID, 2, &launch, "t2", "k:$3", None)
        });
        assert_eq!(
            got.map_err(|e| e.check),
            Err("evidence"),
            "a linked member folder"
        );
        assert_eq!(
            std::fs::read(elsewhere.join("record.json")).unwrap(),
            before,
            "written through the link"
        );
    }
}

#[cfg(test)]
mod view_tests;

#[cfg(test)]
mod record_write_tests;

#[cfg(test)]
mod life_guard_tests;
