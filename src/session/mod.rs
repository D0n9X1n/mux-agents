//! Sessions: one isolated hc core each, under a name (spec B decision 1, the plan's R1). This holds the registry:
//! `<state root>/sessions/<name>.json`, the name rules, the core name picked for a new session, and the lock keys.
//! Nothing here starts a process or calls hc.

pub mod hcenv;
pub mod mark;
pub mod open;
pub mod panes;
pub mod quote;
pub mod verb;
pub mod workspace;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::error::{Refusal, Res};
use crate::state::fs;

/// The user's own core: never created or deleted here.
pub const DEFAULT: &str = "default";

/// Windows device names: a file named so is the device, on any drive and with any extension.
const DEVICES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// A session name: `a-z`, `0-9` and `-`, 1 to 24 characters, not starting with `-` (a flag to the multiplexer),
/// not `default` (the user's own core) and not a Windows device name.
pub fn check_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() || name.len() > 24 {
        return Err("a session name is 1 to 24 characters");
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("a session name has only a-z, 0-9 and -");
    }
    if name.starts_with('-') {
        return Err("a session name does not start with -");
    }
    if name == DEFAULT {
        return Err("default is the user's own core");
    }
    if DEVICES.contains(&name) {
        return Err("that name is a Windows device");
    }
    Ok(())
}

/// The lock every registration and every core pick in the registry under `root` takes: keyed by that state root, as
/// the registry is, so two state roots never share one.
pub fn registry_lock(root: &Path) -> String {
    format!("sessions|{}", root.display())
}

/// The op lock of one session of the registry under `root`: finding or creating it, and every board write to it.
pub fn op_lock(root: &Path, name: &str) -> String {
    format!("session|{}|{name}", root.display())
}

/// One registered session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Session {
    pub name: String,
    /// The core's `HC_SESSION` (`sw-<8 hex>`); none for `default`.
    pub core: Option<String>,
    /// What `server status` reported when the session was made: the core is this one only while it still does.
    pub core_id: String,
    pub created_ms: u64,
    /// The multiplexer server's socket and pid, and the session's id on it.
    pub mux_socket: Option<String>,
    pub mux_pid: Option<u32>,
    pub mux_session: Option<String>,
    /// The board's own pane and its program's pid.
    pub ui_pane: Option<String>,
    pub ui_pid: Option<u32>,
    /// `default` only: the `HC_SOCKET` the user exported when it was first opened.
    pub hc_socket: Option<String>,
    /// The folder the session was made for (`open` with no name finds it by this), canonical and absolute.
    pub folder: Option<PathBuf>,
}

impl Session {
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "core": self.core,
            "coreId": self.core_id,
            "createdMs": self.created_ms,
            "muxSocket": self.mux_socket,
            "muxPid": self.mux_pid,
            "muxSession": self.mux_session,
            "uiPane": self.ui_pane,
            "uiPid": self.ui_pid,
            "hcSocket": self.hc_socket,
            "folder": self.folder.as_ref().map(|f| f.to_string_lossy().into_owned()),
        })
    }

    /// A record as written, or None when it is not one (a required field missing or of the wrong kind, a core name
    /// that is not `sw-<8 hex>`).
    pub fn from_json(v: &Value) -> Option<Session> {
        let text = |k: &str| match v.get(k) {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(s)) => Some(Some(s.clone())),
            Some(_) => None,
        };
        let pid = |k: &str| match v.get(k) {
            None | Some(Value::Null) => Some(None),
            Some(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()).map(Some),
        };
        let name = v.get("name")?.as_str()?.to_string();
        let core = text("core")?;
        if core.as_deref().is_some_and(|c| !is_core_name(c)) {
            return None;
        }
        // A named session has its own core and no socket of the user's; `default` has no core of ours.
        let hc_socket = text("hcSocket")?;
        let fits = if name == DEFAULT {
            core.is_none()
        } else {
            core.is_some() && hc_socket.is_none()
        };
        if !fits {
            return None;
        }
        let folder = match text("folder")? {
            None => None,
            Some(f) if is_folder(Path::new(&f)) => Some(PathBuf::from(f)),
            Some(_) => return None,
        };
        Some(Session {
            name,
            core,
            core_id: v.get("coreId")?.as_str()?.to_string(),
            created_ms: v.get("createdMs")?.as_u64()?,
            mux_socket: text("muxSocket")?,
            mux_pid: pid("muxPid")?,
            mux_session: text("muxSession")?,
            ui_pane: text("uiPane")?,
            ui_pid: pid("uiPid")?,
            hc_socket,
            folder,
        })
    }
}

/// A folder a record may hold: absolute, UTF-8, and written as its own components alone, so no `.`, `..`, doubled or
/// trailing separator; what `canonicalize` gives. It need not exist (a removed folder stays recorded: `missing`).
pub fn is_folder(folder: &Path) -> bool {
    use std::path::Component;
    folder.is_absolute()
        && folder.to_str().is_some()
        && folder.components().all(|c| {
            matches!(
                c,
                Component::Prefix(_) | Component::RootDir | Component::Normal(_)
            )
        })
        && folder.components().collect::<PathBuf>().as_os_str() == folder.as_os_str()
}

/// `sw-` and 8 lowercase hex: a core this registry made.
pub fn is_core_name(core: &str) -> bool {
    core.strip_prefix("sw-").is_some_and(|h| {
        h.len() == 8
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// The registry folder under a state root.
pub fn dir(root: &Path) -> PathBuf {
    root.join("sessions")
}

/// The record of `name` (a checked name or `default`).
pub fn path(root: &Path, name: &str) -> PathBuf {
    dir(root).join(format!("{name}.json"))
}

fn unreadable(name: &str) -> Refusal {
    Refusal::internal(&format!("the record of session {name} is not readable"))
}

/// The registry folder, checked private and never a link, made when `create`; refused otherwise.
fn private_registry(root: &Path, create: bool) -> Res<Option<PathBuf>> {
    let sessions = dir(root);
    match std::fs::symlink_metadata(&sessions) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => {
            return Err(Refusal::internal(
                "the session registry folder is not a folder",
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !create => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    #[cfg(unix)]
    crate::state::private_unix::private_dirs(root, &[&sessions])?;
    #[cfg(windows)]
    crate::state::private_windows::private_dirs(&[&sessions])?;
    Ok(Some(sessions))
}

/// A name the registry may hold a record of: a session's name, or `default`.
fn record_name(name: &str) -> Res<()> {
    if name == DEFAULT || check_name(name).is_ok() {
        return Ok(());
    }
    Err(Refusal::internal("not a session name"))
}

/// The record of `name`, if registered. A record that is not one, or names another session, is an error, never
/// read as absent; so is anything at its name that is not a regular file.
pub fn read(root: &Path, name: &str) -> Res<Option<Session>> {
    record_name(name)?;
    if private_registry(root, false)?.is_none() {
        return Ok(None);
    }
    // A regular file only: a link (dangling or not), a FIFO or a folder at the name is unreadable, never opened.
    let v = match crate::state::evidence::read(&path(root, name)) {
        crate::state::evidence::Evidence::Present(v) => v,
        crate::state::evidence::Evidence::Absent => return Ok(None),
        crate::state::evidence::Evidence::Unreadable => return Err(unreadable(name)),
    };
    match Session::from_json(&v) {
        Some(s) if s.name == name => Ok(Some(s)),
        _ => Err(unreadable(name)),
    }
}

/// `session` as its record, only when `read` would take it back as it is: the same rules and the state reader's size
/// cap (`fs::STATE_MAX`), refused with the same error, so nothing is written that a later read refuses.
fn record(session: &Session) -> Res<Value> {
    record_name(&session.name)?;
    let v = session.to_json();
    if Session::from_json(&v).as_ref() != Some(session)
        || v.to_string().len() as u64 > fs::STATE_MAX
    {
        return Err(unreadable(&session.name));
    }
    Ok(v)
}

/// Registers `session` only if its name is free: true when this call made the record. Of two racers exactly one
/// makes it. A record this call made is on disk when it returns: after the name is linked, the registry folder and
/// every folder above it are flushed (`sync_ancestor`: one this user cannot add to is skipped), on the absolute path.
/// So every folder on the way is in its parent whoever made it and whenever, and a claim that failed to flush leaves
/// nothing for a later claim to miss. Nothing is ever removed on a failure: another process may have made a folder.
pub fn claim(root: &Path, session: &Session) -> Res<bool> {
    let v = record(session)?;
    let Some(sessions) = private_registry(root, true)? else {
        return Err(Refusal::internal(
            "the session registry folder cannot be made",
        ));
    };
    let made = fs::claim_json(&path(root, &session.name), &v)?;
    if made {
        for folder in flush_chain(&sessions) {
            if folder == std::path::absolute(&sessions).unwrap_or_else(|_| sessions.clone()) {
                fs::sync_dir(&folder)?;
            } else {
                fs::sync_ancestor(&folder)?;
            }
        }
    }
    Ok(made)
}

/// `folder` and every folder above it, on the absolute path, from `folder` up: a relative path's top has an empty
/// parent, which is never in the list.
pub(crate) fn flush_chain(folder: &Path) -> Vec<PathBuf> {
    let absolute = std::path::absolute(folder).unwrap_or_else(|_| folder.to_path_buf());
    absolute
        .ancestors()
        .filter(|d| !d.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .collect()
}

/// Replaces the registered record of `session.name` (the caller holds the session's op lock); refused when that
/// name has no record, so an update never registers a session.
pub fn update(root: &Path, session: &Session) -> Res<()> {
    let v = record(session)?;
    if read(root, &session.name)?.is_none() {
        return Err(Refusal::internal("that session is not registered"));
    }
    fs::write_json_durable(&path(root, &session.name), &v)
}

/// Every registered session, by name. One record that is not readable is an error: a pick that skipped it could
/// reuse its core.
pub fn list(root: &Path) -> Res<Vec<Session>> {
    if private_registry(root, false)?.is_none() {
        return Ok(Vec::new());
    }
    let entries = match std::fs::read_dir(dir(root)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut names = Vec::new();
    for entry in entries {
        let file = entry?.file_name();
        let Some(file) = file.to_str() else { continue };
        // Only finished records: a claim's temporary file is `<name>.json.<hex>.tmp`.
        if let Some(name) = file.strip_suffix(".json")
            && (name == DEFAULT || check_name(name).is_ok())
        {
            names.push(name.to_string());
        }
    }
    names.sort();
    let mut out = Vec::new();
    for name in names {
        if let Some(s) = read(root, &name)? {
            out.push(s);
        }
    }
    Ok(out)
}

/// A core name for a new session: `sw-` and the first 8 hex of each candidate, the first that no registration
/// uses and `free` accepts (no hc state folder, no socket or pipe). None when every candidate is taken.
pub fn pick_core(
    registered: &[Session],
    candidates: impl IntoIterator<Item = String>,
    free: impl Fn(&str) -> bool,
) -> Option<String> {
    candidates
        .into_iter()
        .filter_map(|hex| hex.get(..8).map(|h| format!("sw-{h}")))
        .filter(|c| is_core_name(c))
        .find(|c| !registered.iter().any(|s| s.core.as_deref() == Some(c)) && free(c))
}

/// `new`'s registration (the plan's R1), under the registry lock: the name checked and free, a core name no
/// registration uses and `free` accepts, then `start` (which starts that core and returns its `server status`
/// output), checked here, under the lock, to be a fresh core no registration has; then the record claimed. A start
/// that fails, or a core that is not fresh, registers nothing; a core it started is never stopped here.
pub fn register(
    ctx: &crate::ctx::Ctx,
    name: &str,
    now_ms: u64,
    free: impl Fn(&str) -> bool,
    start: impl FnOnce(&str, &[Session]) -> Result<String, String>,
) -> Res<Session> {
    register_for(ctx, name, None, now_ms, free, start)
}

/// `register` of a workspace: the record claims `folder` with the core, in one claim, so a crash after it never leaves
/// a workspace `open` cannot find by its folder. A folder that is not canonical (`is_folder`) is refused before any
/// core starts.
pub fn register_for(
    ctx: &crate::ctx::Ctx,
    name: &str,
    folder: Option<&Path>,
    now_ms: u64,
    free: impl Fn(&str) -> bool,
    start: impl FnOnce(&str, &[Session]) -> Result<String, String>,
) -> Res<Session> {
    if let Err(why) = check_name(name) {
        return crate::error::refuse(2, "usage", why);
    }
    if folder.is_some_and(|f| !is_folder(f)) {
        return crate::error::refuse(
            2,
            "usage",
            "the workspace folder is not a canonical absolute path",
        );
    }
    let root = ctx.state_root.clone();
    crate::agents::lock(ctx, &registry_lock(&root), || {
        let registered = list(&root)?;
        register_locked(ctx, name, folder, now_ms, &registered, free, start)
    })
}

/// `register_for`'s body, for a caller that already holds the registry lock and read `registered` under it (`open`
/// plans and registers under one hold). The name and folder are checked again here.
pub fn register_locked(
    ctx: &crate::ctx::Ctx,
    name: &str,
    folder: Option<&Path>,
    now_ms: u64,
    registered: &[Session],
    free: impl Fn(&str) -> bool,
    start: impl FnOnce(&str, &[Session]) -> Result<String, String>,
) -> Res<Session> {
    if let Err(why) = check_name(name) {
        return crate::error::refuse(2, "usage", why);
    }
    if folder.is_some_and(|f| !is_folder(f)) {
        return crate::error::refuse(
            2,
            "usage",
            "the workspace folder is not a canonical absolute path",
        );
    }
    let root = ctx.state_root.clone();
    {
        if registered.iter().any(|s| s.name == name) {
            return crate::error::refuse(2, "session", "that session already exists");
        }
        let candidates =
            std::iter::repeat_with(|| crate::util::hex_id().unwrap_or_default()).take(16);
        let Some(core) = pick_core(registered, candidates, free) else {
            return crate::error::refuse(1, "session", "no free core name");
        };
        let status = match start(&core, registered) {
            Ok(status) => status,
            Err(why) => return crate::error::refuse(1, "session", &why),
        };
        let core_id = match hcenv::check_fresh(Some(&status), registered) {
            Ok(id) => id,
            Err(why) => return crate::error::refuse(1, "session", why),
        };
        let session = Session {
            name: name.to_string(),
            core: Some(core),
            core_id,
            created_ms: now_ms,
            folder: folder.map(Path::to_path_buf),
            ..Session::default()
        };
        if !claim(&root, &session)? {
            return crate::error::refuse(2, "session", "that session already exists");
        }
        Ok(session)
    }
}

#[cfg(test)]
mod tests;
