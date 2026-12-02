//! list, focus, status (MuxAgents.ps1:1271-1285, 1335-1352) and report.
pub use super::attachment::{attach as attach_core, clean as clean_core};

use serde_json::{Map, Value, json};

use super::board::board;
use super::mail::doing_line;
use super::registry;
use super::{FILES_ONLY, lock, lock_key, state_dir, usage};
use crate::caller::{Caller, Kind, resolve};
use crate::cli::Request;
use crate::ctx::Ctx;
use crate::error::{Res, refuse};
use crate::mux::native;
use crate::state::fs::{BODY_MAX, read_json, read_text, write_json};

/// The board as the caller's pane sees it: unread from its own mailbox (a running agent's id, else `pane-<n>`).
pub fn list(ctx: &Ctx, request: &Request) -> Res<Map<String, Value>> {
    let caller = resolve(ctx)?;
    let mut reply = board(ctx, &caller, request.switch("All"), false)?;
    // `-Text` has no clock: an open ping's time becomes its age here, by this call's clock.
    if request.text {
        super::ping::label(&mut reply, ctx.clock.now());
    }
    Ok(reply)
}

/// `list -Text`: the rows as `json::to_text` prints them, without the `color` column. With `color`, a live agent's
/// name is painted in its identity hue (as the side bar paints it) and an ended one's dim; the name is cleaned first.
pub fn list_text(reply: &Map<String, Value>, color: bool) -> String {
    use crate::paint::{Style, hue, identity, paint};
    let mut shown = reply.clone();
    if let Some(Value::Array(rows)) = shown.get_mut("agents") {
        for row in rows.iter_mut().filter_map(Value::as_object_mut) {
            let recorded = row.shift_remove("color");
            if !color {
                continue;
            }
            let name = crate::paint::clean(&super::text(row.get("name")));
            let style = if row.get("state").and_then(Value::as_str) == Some("running") {
                Style {
                    color: hue(identity(recorded.as_ref().and_then(Value::as_str), &name)),
                    ..Style::default()
                }
            } else {
                Style {
                    dim: true,
                    ..Style::default()
                }
            };
            row.insert("name".into(), paint(&name, style, true).into());
        }
    }
    crate::json::to_text(&shown)
}

/// The agent focus selected: its member id, name, pane and window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Focused {
    pub id: String,
    pub name: String,
    pub pane: String,
    pub window: String,
    /// V2: other live panes of the caller's session attaching the same address (counted, never closed).
    pub duplicates: usize,
}

/// The `focus` reply: name, pane, window; `duplicates` only when above 0 (views-6f ambiguity 6).
pub(crate) fn focus_reply(f: Focused) -> Map<String, Value> {
    let mut reply = Map::new();
    reply.insert("name".into(), f.name.into());
    reply.insert("pane".into(), f.pane.into());
    reply.insert("window".into(), f.window.into());
    if f.duplicates > 0 {
        reply.insert("duplicates".into(), f.duplicates.into());
    }
    reply
}

/// The `focus` verb: `focus_hc` on the agent its positional names, with no drawn pane to check; or, with `-Next` /
/// `-Prev`, on the live agent after (before) the one the session shows, in the board's ranked order (herdr's
/// agent.next / agent.prev), wrapping; from a pane that is no agent's, the first (last).
pub fn focus(ctx: &Ctx, request: &Request) -> Res<Map<String, Value>> {
    let (next, prev) = (request.switch("Next"), request.switch("Prev"));
    let named = !request.positional.is_empty();
    if usize::from(next) + usize::from(prev) + usize::from(named) != 1 {
        return Err(usage("focus"));
    }
    let caller = resolve(ctx)?;
    crate::cli::member_views(ctx, &caller)?;
    let name = if named {
        first(request).to_string()
    } else {
        step(ctx, &caller, next)?
    };
    let core = crate::hc::connect(ctx)?;
    let focused = focus_hc(ctx, &core, &caller, &name, None)?;
    let (window, pane) = (focused.window.clone(), focused.pane.clone());
    let mut reply = focus_reply(focused);
    // The view is focused and the member lock released: the bar of its window is best effort and never fails focus.
    crate::sidebar::keep(ctx, &caller, &window, &mut reply);
    // A view reopened beside the caller: the main chat gets its half back from a bar that opened after it.
    if window == caller.window && !caller.pane.is_empty() {
        super::split::keep_main_half(ctx, &caller, &pane);
    }
    Ok(reply)
}

/// The live agent next to (`forward`) or before the one on the pane the session shows, in the board's order.
fn step(ctx: &Ctx, caller: &Caller, forward: bool) -> Res<String> {
    let board = board(ctx, caller, false, false)?;
    let live: Vec<(String, String)> = board
        .get("agents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter(|row| row.get("life").and_then(Value::as_str) == Some("running"))
        .map(|row| (super::text(row.get("name")), super::text(row.get("pane"))))
        .collect();
    if live.is_empty() {
        return refuse(2, "target", "no live agent to switch to");
    }
    let shown = crate::sidebar::shown_pane(ctx, caller).flatten();
    let at = shown.and_then(|pane| live.iter().position(|(_, p)| *p == pane));
    let n = live.len();
    let to = match (at, forward) {
        (Some(at), true) => (at + 1) % n,
        (Some(at), false) => (at + n - 1) % n,
        (None, true) => 0,
        (None, false) => n - 1,
    };
    Ok(live[to].0.clone())
}

/// The positional the verb table requires.
pub(crate) fn first(request: &Request) -> &str {
    request.positional.first().map_or("", String::as_str)
}

/// An agent's one-line status in status.json, written under its agent lock. Only an agent pane with its own
/// record in this session reports status, and only from a file.
/// The running agent the caller is, for `status` and `report`: a member proven through its own hc terminal by its id
/// (refused once it ended or has an end notice), else a running agent's own pane as one snapshot shows it, never its
/// tag; none for a human.
pub(crate) fn own_agent(ctx: &Ctx, caller: &Caller) -> Res<Option<registry::Me>> {
    if let Some(me) = super::membership::proven_self(ctx, caller) {
        return me.map(Some);
    }
    Ok(match caller.kind {
        Kind::Agent => match registry::Snapshot::take(ctx, caller)?.own(caller) {
            registry::Own::Agent(p) => Some(registry::Me {
                name: p.name,
                key: p.id,
                record: Some(p.record),
            }),
            _ => None,
        },
        Kind::Human => None,
    })
}

pub fn status(ctx: &Ctx, request: &Request) -> Res<Map<String, Value>> {
    let body_file = request.value("BodyFile");
    if request.value("Body").is_some() == body_file.is_some() {
        return Err(usage("status"));
    }
    let caller = resolve(ctx)?;
    // Only a running agent's own pane, as one snapshot shows it: never its tag.
    let me = own_agent(ctx, &caller)?;
    let Some(me) = me else {
        return refuse(2, "target", "only an agent reports status");
    };
    let tag = me.key.as_str();
    let Some(body_file) = body_file else {
        return refuse(2, "usage", FILES_ONLY);
    };
    let text = doing_line(&read_text(&ctx.cwd.join(body_file), BODY_MAX)?);
    if text.is_empty() {
        return refuse(2, "usage", "the status is empty");
    }
    let file = state_dir(ctx, &caller)?
        .join("agents")
        .join(tag)
        .join("status.json");
    let at = crate::util::utc_o(ctx.clock.now());
    lock(ctx, &lock_key("agent", &caller, tag), || {
        write_json(&file, &json!({"text": text, "at": at}))?;
        // A status is work: the agent no longer waits.
        if let Some(folder) = file.parent() {
            super::message::prune_leases(ctx, folder);
        }
        Ok(())
    })?;
    let mut reply = Map::new();
    reply.insert("name".into(), Value::from(me.name.clone()));
    reply.insert("text".into(), text.into());
    Ok(reply)
}

/// What an agent's own client may report (herdr's OSC 7501 words; `done` is the reader's, never reported).
// `done` is reported by a member whose task is finished, before it listens (4b-ii W5).
const REPORTED: [&str; 4] = ["working", "blocked", "idle", "done"];
const KINDS: [&str; 2] = ["permission", "question"];

/// `report <working|blocked|idle|done> [-Kind <permission|question>]`: the agent's own state, as its client's hooks see it,
/// in activity.json under its agent lock. Enum words only, never free text. `since` moves only when the state or its
/// kind changes; an unreadable file counts as none.
pub fn report(ctx: &Ctx, request: &Request) -> Res<Map<String, Value>> {
    let state = first(request);
    let kind = request.value("Kind");
    let words = REPORTED.contains(&state) && kind.is_none_or(|k| KINDS.contains(&k));
    if !words || (kind.is_some() && state != "blocked") {
        return Err(usage("report"));
    }
    let caller = resolve(ctx)?;
    let me = own_agent(ctx, &caller)?;
    let Some(me) = me else {
        return refuse(2, "target", "only an agent reports its activity");
    };
    let file = state_dir(ctx, &caller)?
        .join("agents")
        .join(&me.key)
        .join("activity.json");
    let now = crate::util::utc_o(ctx.clock.now());
    let kind = kind.map_or(Value::Null, Value::from);
    let since = lock(ctx, &lock_key("agent", &caller, &me.key), || {
        let old = read_json(&file).ok().flatten();
        let same = old.as_ref().is_some_and(|old| {
            old.get("state").and_then(Value::as_str) == Some(state)
                && old.get("kind") == Some(&kind)
        });
        // Kept only when it is still a time; anything else is repaired to now.
        let since = old
            .as_ref()
            .and_then(|old| old.get("since"))
            .filter(|since| same && since.as_str().and_then(crate::util::parse_utc).is_some())
            .cloned()
            .unwrap_or_else(|| now.clone().into());
        write_json(
            &file,
            &json!({"state": state, "kind": kind, "since": since}),
        )?;
        // Only stale leases go: a live one of the current owner stays on call (W6).
        if let Some(folder) = file.parent() {
            super::message::prune_leases(ctx, folder);
        }
        Ok(since)
    })?;
    let mut reply = Map::new();
    reply.insert("name".into(), Value::from(me.name.clone()));
    reply.insert("state".into(), state.into());
    reply.insert("kind".into(), kind);
    reply.insert("since".into(), since);
    Ok(reply)
}

fn select_view(
    ctx: &Ctx,
    id: &str,
    name: &str,
    pane: &str,
    window: &str,
    launch: &registry::Launch,
) -> Res<Focused> {
    let select = registry::bound(
        pane,
        launch.live(),
        format!("select-window -t {pane} ; select-pane -t {pane}"),
    );
    let select: Vec<&str> = select.iter().map(String::as_str).collect();
    // Only the read-back decides: a select that failed, or a read that failed as a call, is no proof of focus.
    let _ = native(ctx, &select, true);
    let probe = format!(
        "#{{pane_id}}|#{{window_active}}|#{{pane_active}}|{}",
        launch.live()
    );
    let focused =
        native(ctx, &["display-message", "-p", "-t", pane, &probe], true).is_ok_and(|r| {
            r.code == 0 && r.stdout.trim_end_matches(['\r', '\n']) == format!("{pane}|1|1|1")
        });
    if !focused {
        return refuse(2, "target", "the agent's pane is no longer its launch");
    }
    Ok(Focused {
        id: id.into(),
        name: name.into(),
        pane: pane.into(),
        window: window.into(),
        duplicates: 0,
    })
}
/// What the bar's open found for member `id` (B6).
#[derive(Debug)]
pub enum Member {
    Focused(Focused),
    NoView,
    Gone,
}

pub fn focus_hc(
    ctx: &Ctx,
    core: &crate::hc::Core<'_>,
    caller: &Caller,
    name: &str,
    expected: Option<&str>,
) -> Res<Focused> {
    let id = super::member_target::named_with_core(ctx, caller, name, Some(core))?;
    match focus_identity(ctx, Some(core), caller, &id, expected)? {
        Some(focused) => Ok(focused),
        None => refuse(2, "target", "the agent has no validated view"),
    }
}

/// The bar's open (B6): member `id` by id, never by name. A validated view is selected through the multiplexer alone
/// (view.rs `select_view`), so no hc is needed; a member with none is reopened (an attach: nothing restarts or types) only
/// with `core`, else `NoView`; an id no committed member has any more is `Gone`.
pub fn focus_member(
    ctx: &Ctx,
    core: Option<&crate::hc::Core<'_>>,
    caller: &Caller,
    id: &str,
    expected: Option<&str>,
) -> Res<Member> {
    let identity = match super::member_target::by_id(ctx, caller, id) {
        Ok(identity) => identity,
        Err(e) if e.check == "target" => return Ok(Member::Gone),
        Err(e) => return Err(e),
    };
    Ok(
        match focus_identity(ctx, core, caller, &identity, expected)? {
            Some(f) => Member::Focused(f),
            None => Member::NoView,
        },
    )
}

fn focus_identity(
    ctx: &Ctx,
    core: Option<&crate::hc::Core<'_>>,
    caller: &Caller,
    id: &super::core_identity::Identity,
    expected: Option<&str>,
) -> Res<Option<Focused>> {
    lock(ctx, &lock_key("member", caller, &id.id), || {
        // The placement is read only when a pane is made, as main read it only to restore a view.
        let split = || {
            let placement = super::placement::read_placement(ctx, caller)
                .ok()
                .flatten()
                .unwrap_or(super::placement::DEFAULT);
            (placement != "tab").then(|| placement.to_string())
        };
        let Some(l) = view_locked(ctx, core, caller, id, expected, split)? else {
            return Ok(None);
        };
        let p = &l.pane;
        select_view(ctx, &id.id, &p.name, &p.pane, &p.window, &p.launch).map(|f| {
            Some(Focused {
                duplicates: l.duplicates,
                ..f
            })
        })
    })
}

/// v6f call 5, 6f-R2: the one way a view of `id` is found or made, by a holder of `member|<key>|<id>`. A valid
/// descriptor or a pane attaching the subject address is the view (adopted once); only otherwise, with `core`, one
/// pane is created at `split()` and its descriptor written. `expected` (the bar's drawn pane) refuses before anything
/// is made.
pub(crate) fn view_locked(
    ctx: &Ctx,
    core: Option<&crate::hc::Core<'_>>,
    caller: &Caller,
    id: &super::core_identity::Identity,
    expected: Option<&str>,
    split: impl FnOnce() -> Option<String>,
) -> Res<Option<super::core_identity::Located>> {
    let record = super::member_target::current(ctx, caller, id)?;
    // A damaged subject core says nothing of which core the member runs on: no view is found or made by a guess.
    if crate::hc_core::damaged(&record) {
        return Err(crate::state::evidence::unreadable());
    }
    let rows = registry::rows(ctx, caller)?;
    let key = super::core_identity::Key::of(caller);
    // Pre-lifecycle keeps main's rule: its descriptor or nothing.
    // A pane attaching the address that `search` does not adopt (another core's terminal at the same address, or
    // another member's view) is still a pane a person sees: a view made beside it reports it as a duplicate, counted
    // as `search` counts candidates. With none, the count is 0, as before.
    let attaching = id.candidates(&rows);
    let found = if super::gens::lifecycle(&record) {
        // Another member's view (its own valid descriptor) is never taken by command: rmux moves `@agent-id` tags off
        // panes on `rotate-window`, so a tag alone does not show which member a pane is.
        // Views that cannot be read claim every candidate: nothing is adopted by command then. The pane this member's
        // own view.json names, when that descriptor is not this generation's (`team_state::STALE_VIEW`), is claimed too.
        let stale: Vec<String> = superseded(&record);
        let claimed = || {
            let mut claimed: Vec<String> = match super::split::views(ctx, caller) {
                Some(views) => views
                    .into_iter()
                    .filter(|p| p.id != id.id)
                    .map(|p| p.pane)
                    .collect(),
                None => rows.iter().map(|r| r.pane.clone()).collect(),
            };
            claimed.extend(stale.clone());
            claimed
        };
        id.search_unclaimed(&record, &rows, &key, claimed)
    } else {
        id.view(&record, &rows, &key)
            .map(|pane| super::core_identity::Located {
                pane,
                adopted: false,
                duplicates: 0,
            })
    };
    if expected.is_some_and(|e| found.as_ref().is_none_or(|l| l.pane.pane != e)) {
        return refuse(
            2,
            "target",
            "the agent is no longer on the pane the bar drew",
        );
    }
    match (found, core) {
        (Some(l), _) => {
            if l.adopted {
                adopt(ctx, caller, id, &l.pane, &rows)?;
            }
            Ok(Some(l))
        }
        (None, Some(core)) => {
            create(ctx, core, caller, id, record, split().as_deref(), &rows).map(|mut l| {
                l.duplicates = attaching;
                Some(l)
            })
        }
        (None, None) => Ok(None),
    }
}

/// v6f calls 6, 17: the hc name a lifecycle view of `id` carries, from its subject generation's evidence (A3c
/// `subject_gen`), never from `record.json`. Unreadable refuses `evidence`; no subject or no name refuses `internal`.
fn subject_name(ctx: &Ctx, caller: &Caller, id: &str) -> Res<String> {
    let folder = super::server_dir(ctx, caller).join("agents").join(id);
    let super::gens::Member::Life(g) = super::gens::member_of(&folder) else {
        return Err(crate::error::Refusal::internal("not a lifecycle member"));
    };
    let s = g.status()?;
    super::team_state::subject_gen(&g, &s)?
        .and_then(|sub| sub.name().map(str::to_owned))
        .ok_or_else(|| crate::error::Refusal::internal("the subject generation has no hc name"))
}

/// V2: a pane that attaches the subject address with no valid descriptor (focus died after attach) becomes the
/// view: written once through A3c's writer, under the member lock `view_locked`'s caller holds, recording the program the
/// pane runs (v6f call 13).
fn adopt(
    ctx: &Ctx,
    caller: &Caller,
    id: &super::core_identity::Identity,
    p: &registry::Pane,
    rows: &[registry::Row],
) -> Res<()> {
    let n = super::gens::plain_gen(&id.generation)
        .ok_or_else(|| crate::error::Refusal::internal("invalid generation"))?;
    let name = subject_name(ctx, caller, &id.id)?;
    let program = super::core_identity::attach_program(
        &p.launch.command,
        &id.address,
        crate::state::root::HOST,
    )
    .ok_or_else(|| crate::error::Refusal::internal("unproven view"))?;
    let at = ViewAt {
        pane: &p.pane,
        window: &p.window,
        command: &p.launch.command,
        program: &program,
    };
    super::team_state::view_held(
        ctx,
        &super::team_state::Scope::of(caller),
        &id.id,
        // Only a record that names no core adopts by command (`Identity::search`), so the pane's core is unknown.
        &replacing(descriptor(caller, id, n, &name, &at, None), &p.record, rows),
    )?;
    // Tagged as this member's, as a new view is: another member's command-only adoption skips a tagged pane, so two
    // members never take one. A tag that cannot be set leaves the view as it is (its descriptor stands).
    let created = super::spawn::Created {
        pane: p.pane.clone(),
        window: p.window.clone(),
        command: p.launch.command.clone(),
    };
    let _ = super::attachment::tag_adopted(ctx, caller, &p.record, &created);
    Ok(())
}

/// v6f call 5: A3b-2's attach step. Under the member lock (inside the team lock `forward` holds, S9 order), the launch
/// finds or makes its view through `view_locked`, so a focus that ran after the promotion is adopted, never doubled.
/// Answers the descriptor that stands, read back once through the walk.
pub(crate) fn launch_view(
    ctx: &Ctx,
    core: &crate::hc::Core<'_>,
    caller: &Caller,
    record: &Value,
    split: Option<&str>,
) -> Res<Value> {
    let id_text = record.get("id").and_then(Value::as_str).unwrap_or_default();
    let team = super::membership::team(caller);
    let id = super::core_identity::Identity::read(record, id_text, &team)
        .ok_or_else(|| crate::error::Refusal::internal("a promoted record has no identity"))?;
    let scope = super::team_state::Scope::of(caller);
    lock(ctx, &scope.member_lock(&id.id), || {
        view_locked(ctx, Some(core), caller, &id, None, || {
            split.map(str::to_owned)
        })?
        .ok_or_else(|| crate::error::Refusal::internal("unproven new view"))?;
        let folder = super::server_dir(ctx, caller).join("agents").join(&id.id);
        super::gens::walk(&folder, &["view.json"])
            .known()?
            .ok_or_else(|| crate::error::Refusal::internal("unproven new view"))
    })
}

/// Where a view is: its pane, window, start command and the program that command runs.
pub(crate) struct ViewAt<'a> {
    pub pane: &'a str,
    pub window: &'a str,
    pub command: &'a str,
    pub program: &'a str,
}

/// A3c ambiguity 3's descriptor plus the recorded attach program (v6f call 13), shared by `create` and `adopt`.
/// `core` is the hc core the view's pane was given (`spawn::pane_env`), none when it was given none: a descriptor whose
/// core is not its member's is no view of it (`Identity::view`).
pub(crate) fn descriptor(
    caller: &Caller,
    id: &super::core_identity::Identity,
    n: u64,
    hc_name: &str,
    at: &ViewAt<'_>,
    core: Option<&crate::hc_core::CoreKey>,
) -> Value {
    let mut v = json!({"serverKey": caller.server_key, "session": caller.session, "pane": at.pane,
        "window": at.window, "startCommand": at.command, "attachProgram": at.program, "gen": n,
        "hcAddress": id.address, "hcName": hc_name});
    if let Some(core) = core {
        v["hcCore"] = core.to_json();
    }
    v
}

/// The panes of earlier views this member's view must never adopt by command (`team_state::STALE_VIEW`, from the
/// presented record).
fn superseded(record: &Value) -> Vec<String> {
    record
        .get(super::team_state::STALE_VIEW)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// `descriptor`, carrying the earlier views it replaces (`superseded`, other than its own pane) so a later focus
/// still never adopts them by command once this descriptor stands in for theirs. Only panes still live in the
/// session (`rows`) are kept: a pane id names nothing once its pane is gone, so the list never grows past the panes
/// that exist, and a live one is never dropped by age.
fn replacing(mut v: Value, record: &Value, rows: &[registry::Row]) -> Value {
    let pane = v["pane"].as_str().unwrap_or("").to_string();
    let kept: Vec<String> = superseded(record)
        .into_iter()
        .filter(|p| *p != pane && rows.iter().any(|r| r.pane == *p))
        .collect();
    if !kept.is_empty() {
        v["superseded"] = json!(kept);
    }
    v
}

/// The one place a view pane is made (v6f call 5), by a holder of the member lock: the subject's name is read first
/// (re-audit 1-3 F6), then the pane is attached and its descriptor written through A3c's writer. The panic boundary
/// sits here, around attachment, where the created pane is still in scope (v6f call 15): any failure cleans it.
fn create(
    ctx: &Ctx,
    core: &crate::hc::Core<'_>,
    caller: &Caller,
    id: &super::core_identity::Identity,
    record: Value,
    split: Option<&str>,
    rows: &[registry::Row],
) -> Res<super::core_identity::Located> {
    // Ambiguity 3: the generation is checked before any pane is made.
    let n = super::gens::plain_gen(&id.generation)
        .ok_or_else(|| crate::error::Refusal::internal("invalid generation"))?;
    // v6f call 17: only a lifecycle member has a subject generation; a pre-lifecycle member keeps its record's name.
    let name = if super::gens::lifecycle(&record) {
        subject_name(ctx, caller, &id.id)?
    } else {
        id.hc_name.clone()
    };
    let program = core.binary().display().to_string();
    // The member's own core: its view attaches there, whatever this caller's environment names.
    let on = crate::hc_core::for_view(&record);
    let mut created = None;
    let made = super::core_launch::attempt(|| {
        attach_core(
            ctx,
            core,
            caller,
            &record,
            &id.address,
            split,
            on.as_ref(),
            &mut created,
        )?;
        let v = created
            .clone()
            .ok_or_else(|| crate::error::Refusal::internal("unproven new view"))?;
        let at = ViewAt {
            pane: &v.pane,
            window: &v.window,
            command: &v.command,
            program: &program,
        };
        // S4, W1: the caller holds the member lock (not reentrant); the writer checks the subject generation.
        super::team_state::view_held(
            ctx,
            &super::team_state::Scope::of(caller),
            &id.id,
            &replacing(
                descriptor(caller, id, n, &name, &at, on.as_ref()),
                &record,
                rows,
            ),
        )?;
        Ok(v)
    });
    if made.is_err()
        && let Some(v) = &created
    {
        let _ = clean_core(ctx, v);
    }
    let v = made?;
    Ok(super::core_identity::Located {
        pane: registry::Pane {
            pane: v.pane,
            window: v.window,
            pid: String::new(),
            id: id.id.clone(),
            name: id.name.clone(),
            record,
            launch: registry::Launch {
                command: v.command,
                pid: None,
            },
        },
        adopted: false,
        duplicates: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::core_fixture as cf;
    use crate::agents::fixture::{ID, World, write};
    use crate::agents::lock_key;
    use crate::agents::mail::add_mail;
    use crate::ctx::Env;
    use serde_json::json;

    type Handler = fn(&Ctx, &Request) -> Res<Map<String, Value>>;

    fn run(w: &World, handler: Handler, args: &[&str]) -> String {
        let result = handler(&w.ctx, &w.request(args));
        w.fakes.hc_done().unwrap();
        match result {
            Ok(reply) => format!("ok {}", Value::Object(reply)),
            Err(r) => format!("{} {} {}", r.code, r.check, r.message),
        }
    }

    // focus keeps the bar of the focused view's window (@5), never the caller's (@1): its proven bar is
    // named in the reply; with the session's bar off, the reply names none and no record is read.
    #[test]
    fn focus_keeps_the_bar_of_the_focused_views_window() {
        for off in [false, true] {
            let w = World::human("");
            cf::member(
                &w,
                ID,
                json!({"startCommand":crate::agents::fixture::launch_command("%9")}),
            );
            w.panes(&["%9|@5|300|aaaaaaaaaaaa|worker"]);
            w.fakes.mux_rule("#{window_active}", 0, "%9|1|1|1\n", "");
            let exe = w.ctx.exe.display().to_string();
            w.fakes.process(crate::proc::Row {
                pid: 113,
                ppid: 900,
                start: Some(1130),
                path: Some(exe.clone()),
                argv: Some(vec![exe, "watch".into()]),
                image: None,
            });
            w.fakes.mux_rule(
                "show-options -wqv -t @5 @mux-agents-sidebar-id",
                0,
                "%13 113 1130\n",
                "",
            );
            w.fakes
                .mux_rule("#{pane_dead}|#{pane_pid}", 0, "%13|@5|0|113\n", "");
            if off {
                w.fakes
                    .mux_rule("show-options -qv -t $3 @mux-agents-sidebar", 0, "off\n", "");
            }
            cf::online(&w);
            let want = if off { "null" } else { r#""%13""# };
            assert_eq!(
                run(&w, focus, &["focus", "worker"]),
                format!(r#"ok {{"name":"worker","pane":"%9","window":"@5","sidebar":{want}}}"#),
                "{off}"
            );
            let reads: Vec<String> = w
                .fakes
                .mux_calls()
                .iter()
                .filter(|c| c.iter().any(|a| a == "@mux-agents-sidebar-id"))
                .map(|c| c.join(" "))
                .collect();
            let want: &[&str] = if off {
                &[]
            } else {
                &[
                    "-N show-options -qv -t $3 @mux-agents-sidebar-id",
                    "-N show-options -wqv -t @5 @mux-agents-sidebar-id",
                ]
            };
            assert_eq!(reads, want, "{off}");
        }
    }

    // A view focused beside the caller (its window @1): after the bar step, a main the bar squeezed gets its half back;
    // a resize that fails, or panics, still focuses.
    #[test]
    fn focus_beside_the_caller_gives_main_its_half_back() {
        for fault in ["none", "fails", "panics"] {
            let w = World::human("");
            cf::member(
                &w,
                ID,
                json!({"startCommand":crate::agents::fixture::launch_command("%9")}),
            );
            w.panes(&["%9|@1|300|aaaaaaaaaaaa|worker"]);
            w.fakes.mux_rule("#{window_active}", 0, "%9|1|1|1\n", "");
            w.fakes
                .mux_first("show-options -qv -t $3 @mux-agents-sidebar", 0, "off\n", "");
            w.fakes.mux_first(
                crate::agents::split::GEOMETRY,
                0,
                "%1|31|50|200|||\n%9|127|50|200|||\n%13|40|50|200|||sidebar\n",
                "",
            );
            match fault {
                "fails" => w.fakes.mux_rule("resize-pane", 1, "", "no space\n"),
                "panics" => w.fakes.mux_script("resize-pane", |_| panic!("mux")),
                _ => {}
            }
            cf::online(&w);
            let reply = run(&w, focus, &["focus", "worker"]);
            assert!(reply.starts_with("ok "), "{fault}: {reply}");
            let resized = w
                .fakes
                .mux_calls()
                .iter()
                .any(|c| c.join(" ") == "-N resize-pane -t %1 -x 79");
            // Tried in every case; its failure or panic stays inside the step.
            assert!(resized, "{fault}");
        }
    }

    #[test]
    fn focus_selects_window_then_pane() {
        let w = World::human("");
        cf::member(
            &w,
            ID,
            json!({"startCommand":crate::agents::fixture::launch_command("%9")}),
        );
        w.panes(&["%9|@5|300|aaaaaaaaaaaa|worker"]);
        w.fakes.mux_rule("#{window_active}", 0, "%9|1|1|1\n", "");
        // The session's bar is off: focus only reads that, after the select.
        w.fakes
            .mux_first("show-options -qv -t $3 @mux-agents-sidebar", 0, "off\n", "");
        w.fakes.clear_log();
        cf::online(&w);
        assert_eq!(
            run(&w, focus, &["focus", "worker"]),
            r#"ok {"name":"worker","pane":"%9","window":"@5","sidebar":null}"#
        );
        let live = registry::Launch {
            command: crate::agents::fixture::launch_command("%9"),
            pid: None,
        }
        .live();
        let calls = w.fakes.mux_calls();
        assert_eq!(calls[1][1], "list-panes");
        // One server-side command selects the window and the pane only while %9 is still its live launch; a read
        // then proves it active, live and that launch.
        assert_eq!(
            calls[2..4],
            [
                vec![
                    "-N".to_string(),
                    "if-shell".into(),
                    "-F".into(),
                    "-t".into(),
                    "%9".into(),
                    live.clone(),
                    "select-window -t %9 ; select-pane -t %9".into()
                ],
                vec![
                    "-N".to_string(),
                    "display-message".into(),
                    "-p".into(),
                    "-t".into(),
                    "%9".into(),
                    format!("#{{pane_id}}|#{{window_active}}|#{{pane_active}}|{live}")
                ]
            ]
        );
        // Replaced between the list and the select (the condition failed: not active, or not its launch), or a
        // failed read: refused.
        for (code, out) in [
            (0, "%9|1|1|0\n"),
            (0, "%9|0|1|1\n"),
            (0, "%9|1|0|1\n"),
            (0, "|||\n"),
            (1, "%9|1|1|1\n"),
        ] {
            w.fakes.mux_first("#{window_active}", code, out, "");
            cf::online(&w);
            assert_eq!(
                run(&w, focus, &["focus", "worker"]),
                "2 target the agent's pane is no longer its launch",
                "{code} {out:?}"
            );
        }
        cf::online(&w);
        assert_eq!(
            run(&w, focus, &["focus", "nobody"]),
            "2 target no unique committed member has that identity"
        );
        // A rotated tag names nobody: worker's pane is still %9.
        w.panes(&[
            "%9|@5|300|bbbbbbbbbbbb|other",
            "%8|@5|301|aaaaaaaaaaaa|worker",
        ]);
        w.fakes.mux_first("#{window_active}", 0, "%9|1|1|1\n", "");
        cf::online(&w);
        assert_eq!(
            run(&w, focus, &["focus", "worker"]),
            r#"ok {"name":"worker","pane":"%9","window":"@5","sidebar":null}"#
        );
        cf::online(&w);
        assert_eq!(
            run(&w, focus, &["focus", "other"]),
            "2 target no unique committed member has that identity"
        );
    }

    // A finite board snapshot; stepped focus queues its target connection separately.
    fn list_snapshot(w: &World, records: &[Value], ended: Option<&str>) {
        use crate::agents::core_fixture as cf;
        cf::online(w);
        let team = records.first().expect("nonempty member fixture")["team"]
            .as_str()
            .unwrap();
        cf::listing(w, team, &[]);
        for record in records {
            let mut terminal = cf::wire(record);
            if record["id"].as_str() == ended {
                terminal["state"] = json!("finished");
                terminal["reason"] = json!("killed");
            }
            cf::get(w, record["hcAddress"].as_str().unwrap(), terminal);
        }
    }

    #[test]
    fn focus_next_and_prev_step_through_the_ranked_board_and_wrap() {
        let w = World::human("");
        w.clock("2026-11-08T12:00:00.0000000Z");
        // In pane order: a works, b needs you, c is done (never seen). Ranked: b, c, a.
        let mut records = Vec::new();
        for (id, name, pane, state) in [
            ("aaaaaaaaaaaa", "a", "%10", "working"),
            ("bbbbbbbbbbbb", "b", "%11", "blocked"),
            ("cccccccccccc", "c", "%12", "idle"),
        ] {
            records.push(crate::agents::core_fixture::member(&w, id, json!({"name": name, "pane": pane, "startCommand":crate::agents::fixture::launch_command(pane)})));
            let folder = w.folder(id);
            write(
                &folder.join("activity.json"),
                json!({"state": state, "kind": null, "since": "2026-11-08T11:59:00.0000000Z"}),
            );
        }
        w.panes(&[
            "%10|@5|300|aaaaaaaaaaaa|a",
            "%11|@6|301|bbbbbbbbbbbb|b",
            "%12|@7|302|cccccccccccc|c",
        ]);
        // Every select is proved by its read-back, whichever pane it was.
        w.fakes.mux_script("#{window_active}", |argv| {
            let pane = argv[argv.len() - 2].clone();
            Ok(crate::mux::Output {
                code: 0,
                stdout: format!("{pane}|1|1|1\n"),
                stderr: String::new(),
            })
        });
        let step = |shown: &str, flag: &str| {
            w.fakes.mux_first(
                "#{pane_id}|#{session_attached}",
                0,
                &format!("{shown}|1\n"),
                "",
            );
            list_snapshot(&w, &records, None);
            cf::online(&w);
            let result = run(&w, focus, &["focus", flag]);
            w.fakes.hc_done().unwrap();
            result
        };
        let name = |out: String| {
            out.split(r#""name":""#)
                .nth(1)
                .map(|r| r[..1].to_string())
                .unwrap_or(out)
        };
        // From a pane that is no agent's: -Next is the most urgent, -Prev the last.
        assert_eq!(name(step("%1", "-Next")), "b");
        assert_eq!(name(step("%1", "-Prev")), "a");
        // From an agent's pane, its neighbour in rank order, wrapping.
        assert_eq!(name(step("%11", "-Next")), "c");
        assert_eq!(name(step("%12", "-Next")), "a");
        assert_eq!(name(step("%10", "-Next")), "b");
        assert_eq!(name(step("%11", "-Prev")), "a");
        // No client attached or no answer: as from no agent's pane.
        w.fakes
            .mux_first("#{pane_id}|#{session_attached}", 0, "%11|0\n", "");
        list_snapshot(&w, &records, None);
        cf::online(&w);
        assert_eq!(name(run(&w, focus, &["focus", "-Next"])), "b");
        w.fakes.hc_done().unwrap();
        // A name with a flag, both flags, or neither: usage, before the caller is resolved (as every verb's own usage).
        let usage = "2 usage usage: mux-agent focus (<name> | -Next | -Prev) [-Text]";
        w.fakes.clear_log();
        for args in [
            &["focus", "a", "-Next"][..],
            &["focus", "-Next", "-Prev"],
            &["focus"],
        ] {
            assert_eq!(run(&w, focus, args), usage, "{args:?}");
        }
        assert!(w.fakes.mux_calls().is_empty());
        assert!(w.fakes.hc_calls().is_empty());
        // No live agent: refused.
        let w = World::human("");
        w.panes(&[]);
        w.fakes
            .mux_first("#{pane_id}|#{session_attached}", 0, "%1|1\n", "");
        crate::agents::core_fixture::online(&w);
        crate::agents::core_fixture::listing(&w, &super::super::membership::team(&w.caller()), &[]);
        assert_eq!(
            run(&w, focus, &["focus", "-Next"]),
            "2 target no live agent to switch to"
        );
        w.fakes.hc_done().unwrap();
    }

    #[test]
    fn focus_hc_refuses_a_moved_agent_before_selecting() {
        let w = World::human("");
        cf::member(
            &w,
            ID,
            json!({"pane":"%10","startCommand":crate::agents::fixture::launch_command("%10")}),
        );
        w.panes(&["%10|@5|300|aaaaaaaaaaaa|worker"]);
        let caller = w.caller();
        cf::online(&w);
        let core = crate::hc::connect(&w.ctx).unwrap();
        // The bar drew worker on %9; it is on %10 now: refused before any select.
        w.fakes.clear_log();
        let moved = focus_hc(&w.ctx, &core, &caller, "worker", Some("%9")).unwrap_err();
        assert_eq!(
            (moved.code, moved.check, moved.message.as_str()),
            (
                2,
                "target",
                "the agent is no longer on the pane the bar drew"
            )
        );
        let selects = |calls: Vec<Vec<String>>| {
            calls
                .iter()
                .filter(|c| c.iter().any(|arg| arg.contains("select-window -t %10")))
                .count()
        };
        // Nothing that could select a pane ran: no `if-shell`, no select of any pane.
        assert!(
            w.fakes
                .mux_calls()
                .iter()
                .all(|c| c[1] != "if-shell" && !c.iter().any(|arg| arg.contains("select-"))),
            "{:?}",
            w.fakes.mux_calls()
        );
        // Still on the pane the bar drew: it selects that pane, and the read-back proves it focused.
        w.fakes.clear_log();
        w.fakes.mux_first("#{window_active}", 0, "%10|1|1|1\n", "");
        let focused = focus_hc(&w.ctx, &core, &caller, "worker", Some("%10")).unwrap();
        assert_eq!(selects(w.fakes.mux_calls()), 1, "{:?}", w.fakes.mux_calls());
        assert_eq!(
            (focused.name, focused.pane, focused.window),
            ("worker".into(), "%10".into(), "@5".into())
        );
        // A read-back that does not prove it focused.
        w.fakes.mux_first("#{window_active}", 0, "%10|1|0|1\n", "");
        let unproved = focus_hc(&w.ctx, &core, &caller, "worker", Some("%10")).unwrap_err();
        assert_eq!((unproved.code, unproved.check), (2, "target"));
        w.fakes.hc_done().unwrap();
    }

    #[test]
    fn status_only_agent_from_file() {
        let target = "2 target only an agent reports status";
        let missing = ["status", "-BodyFile", "missing.md"];
        // A human pane with a tag and a record.
        let w = World::human(ID);
        w.agent_record(ID, json!({"pane": "%1"}));
        w.panes(&["%1|@1|100|aaaaaaaaaaaa|worker"]);
        assert_eq!(run(&w, status, &missing), target);
        assert_eq!(run(&w, status, &["status", "-Body", "x"]), target);
        // An agent pane with no tag, a tag without a record, a record of another session or of another id.
        assert_eq!(run(&World::agent(""), status, &missing), target);
        assert_eq!(run(&World::agent("bbbbbbbbbbbb"), status, &missing), target);
        let w = World::agent(ID);
        w.panes(&["%1|@1|100|aaaaaaaaaaaa|worker"]);
        w.agent_record(ID, json!({"session": "$4", "pane": "%1"}));
        assert_eq!(run(&w, status, &missing), target);
        w.agent_record(ID, json!({"id": "bbbbbbbbbbbb", "pane": "%1"}));
        assert_eq!(run(&w, status, &missing), target);
        // Tagged with the agent's id but not its pane (the tag rotated here), or its own pane not its launch.
        let w = World::agent(ID);
        w.agent_record(ID, json!({"pane": "%9"}));
        w.panes(&["%1|@1|100|aaaaaaaaaaaa|worker", "%9|@5|300||"]);
        assert_eq!(run(&w, status, &missing), target);
        let w = World::agent("");
        w.agent_record(ID, json!({"pane": "%1", "startCommand": "something else"}));
        w.panes(&["%1|@1|100||"]);
        assert_eq!(run(&w, status, &missing), target);

        // The agent's own pane, tagless (rmux moved its tag): still itself.
        let w = World::agent("");
        let folder = w.agent_record(ID, json!({"pane": "%1"}));
        w.panes(&["%1|@1|100||"]);
        w.file("s.md", b"tagless");
        assert_eq!(
            run(&w, status, &["status", "-BodyFile", "s.md"]),
            r#"ok {"name":"worker","text":"tagless"}"#
        );
        assert!(folder.join("status.json").is_file());

        let w = World::agent(ID);
        let folder = w.agent_record(ID, json!({"pane": "%1"}));
        w.panes(&["%1|@1|100|aaaaaaaaaaaa|worker"]);
        let usage = "2 usage usage: mux-agent status (-Body <text> | -BodyFile <path>) [-Text]";
        w.file("blank.md", " \t\r\n\u{9b}\u{7}\n".as_bytes());
        w.fakes.clear_log();
        // Two bodies or none refuse before the caller is resolved.
        assert_eq!(
            run(
                &w,
                status,
                &["status", "-Body", "x", "-BodyFile", "blank.md"]
            ),
            usage
        );
        assert_eq!(run(&w, status, &["status"]), usage);
        assert!(w.fakes.mux_calls().is_empty());
        assert_eq!(
            run(&w, status, &["status", "-Body", "x"]),
            "2 usage agents pass free text only in files: use -BodyFile"
        );
        assert_eq!(
            run(&w, status, &["status", "-BodyFile", "blank.md"]),
            "2 usage the status is empty"
        );
        assert_eq!(
            run(&w, status, &missing),
            "2 usage a task or brief file cannot be read"
        );
        assert!(!folder.join("status.json").exists());

        // The cleaned first line, cut to 80, written while the agent lock is held.
        w.clock("2026-10-29T12:00:00.0000000Z");
        let body = format!(
            "\r\n  parse\u{1b}\u{9b}\tthe config {}\r\nnext",
            "z".repeat(100)
        );
        w.file("s.md", body.as_bytes());
        let file = folder.join("status.json");
        let seen = file.clone();
        w.fakes
            .lock_probe(move |_| format!("exists={}", seen.exists()));
        w.fakes.clear_log();
        let text = format!("parse the config {}", "z".repeat(63));
        assert_eq!(
            run(&w, status, &["status", "-BodyFile", "s.md"]),
            format!(r#"ok {{"name":"worker","text":"{text}"}}"#)
        );
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!(r#"{{"text":"{text}","at":"2026-10-29T12:00:00.0000000Z"}}"#)
        );
        let agent = lock_key("agent", &w.caller(), ID);
        assert_eq!(
            w.fakes.locks(),
            [
                format!("+{agent} exists=false"),
                format!("-{agent} exists=true")
            ]
        );
    }

    #[test]
    fn report_only_agent_enum_only() {
        let target = "2 target only an agent reports its activity";
        let usage = "2 usage usage: mux-agent report <working|blocked|idle|done> [-Kind <permission|question>] [-Quiet] [-Text] | report -Session (<sessionId> [-Source <word>] | -Stdin) [-Quiet]";
        // A human pane with a tag and a record.
        let w = World::human(ID);
        w.agent_record(ID, json!({"pane": "%1"}));
        w.panes(&["%1|@1|100|aaaaaaaaaaaa|worker"]);
        assert_eq!(run(&w, report, &["report", "idle"]), target);
        // An agent pane with no record.
        assert_eq!(run(&World::agent(""), report, &["report", "idle"]), target);

        let w = World::agent(ID);
        let folder = w.agent_record(ID, json!({"pane": "%1"}));
        w.panes(&["%1|@1|100|aaaaaaaaaaaa|worker"]);
        w.fakes.clear_log();
        // Any other word, a kind on a state that is not blocked, or another kind refuses before the caller is resolved.
        for args in [
            &["report", "finished"][..],
            &["report", "Working"],
            &["report", "idle", "-Kind", "question"],
            &["report", "blocked", "-Kind", "auth"],
        ] {
            assert_eq!(run(&w, report, args), usage, "{args:?}");
        }
        assert!(w.fakes.mux_calls().is_empty());
        assert!(!folder.join("activity.json").exists());

        // Written while the agent lock is held.
        w.clock("2026-11-08T12:00:00.0000000Z");
        let file = folder.join("activity.json");
        let seen = file.clone();
        w.fakes
            .lock_probe(move |_| format!("exists={}", seen.exists()));
        w.fakes.clear_log();
        assert_eq!(
            run(&w, report, &["report", "working"]),
            r#"ok {"name":"worker","state":"working","kind":null,"since":"2026-11-08T12:00:00.0000000Z"}"#
        );
        let agent = lock_key("agent", &w.caller(), ID);
        assert_eq!(
            w.fakes.locks(),
            [
                format!("+{agent} exists=false"),
                format!("-{agent} exists=true")
            ]
        );
        // The same state again keeps its since; a change moves it; a new kind is a change.
        w.clock("2026-11-08T12:00:05.0000000Z");
        run(&w, report, &["report", "working"]);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            r#"{"state":"working","kind":null,"since":"2026-11-08T12:00:00.0000000Z"}"#
        );
        run(&w, report, &["report", "blocked", "-Kind", "question"]);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            r#"{"state":"blocked","kind":"question","since":"2026-11-08T12:00:05.0000000Z"}"#
        );
        w.clock("2026-11-08T12:00:09.0000000Z");
        run(&w, report, &["report", "blocked", "-Kind", "permission"]);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            r#"{"state":"blocked","kind":"permission","since":"2026-11-08T12:00:09.0000000Z"}"#
        );
        // A blocked report without a kind is a plain blocked.
        run(&w, report, &["report", "blocked"]);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            r#"{"state":"blocked","kind":null,"since":"2026-11-08T12:00:09.0000000Z"}"#
        );
        // A kept since that is not a time is repaired.
        std::fs::write(&file, br#"{"state":"blocked","kind":null,"since":null}"#).unwrap();
        run(&w, report, &["report", "blocked"]);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            r#"{"state":"blocked","kind":null,"since":"2026-11-08T12:00:09.0000000Z"}"#
        );
        // An unreadable file is replaced as if there were none.
        std::fs::write(&file, b"{").unwrap();
        run(&w, report, &["report", "idle"]);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            r#"{"state":"idle","kind":null,"since":"2026-11-08T12:00:09.0000000Z"}"#
        );
    }

    // `list` counts each row's unread from that row's own source (`Mail::source`), as the bar's badge and `m` do: the
    // worker's mail to its parent pane (pane-1), whoever asks; mail in another pane's or its own mailbox is not its.
    #[test]
    fn list_counts_each_rows_mail_to_its_parent_whoever_asks() {
        let mut w = World::human("");
        let caller = w.caller();
        let a = crate::agents::core_fixture::member(
            &w,
            ID,
            json!({"startCommand":crate::agents::fixture::launch_command("%9")}),
        );
        let b = crate::agents::core_fixture::member(
            &w,
            "bbbbbbbbbbbb",
            json!({"name": "done", "pane": "%7"}),
        );
        let ended = w.folder("bbbbbbbbbbbb");
        let records = [a, b];
        write(
            &ended.join("notice.json"),
            json!({"kind": "stopped", "exitCode": null, "at": "x"}),
        );
        for (key, n) in [("pane-1", 1), ("pane-2", 2), (ID, 3)] {
            for _ in 0..n {
                add_mail(&w.ctx, &caller, key, "worker", "%9", "x", None).unwrap();
            }
        }
        w.panes(&["%9|@5|300|aaaaaaaaaaaa|worker"]);
        let rows = |w: &World, args: &[&str]| -> Vec<Value> {
            list_snapshot(w, &records, Some("bbbbbbbbbbbb"));
            let reply = list(&w.ctx, &w.request(args)).unwrap();
            w.fakes.hc_done().unwrap();
            reply["agents"].as_array().unwrap().clone()
        };
        assert_eq!(rows(&w, &["list"])[0]["unread"], 1);
        assert_eq!(rows(&w, &["list"]).len(), 1);
        assert_eq!(rows(&w, &["list", "-All"]).len(), 2);
        // Another human pane asks, tagged or not, then the running agent's own pane: the same count.
        let tmux = w.ctx.env.get("TMUX").unwrap().to_string();
        w.ctx.env = Env::from_pairs([("TMUX", tmux.clone()), ("TMUX_PANE", "%2".into())]);
        assert_eq!(rows(&w, &["list"])[0]["unread"], 1);
        w.fakes.mux_first(
            "#{pid}|#{pane_pid}|#{session_id}|#{window_id}|#{@agent-id}",
            0,
            "900|100|$3|@1|aaaaaaaaaaaa\n",
            "",
        );
        assert_eq!(rows(&w, &["list"])[0]["unread"], 1);
        w.ctx.env = Env::from_pairs([("TMUX", tmux), ("TMUX_PANE", "%9".into())]);
        w.fakes.mux_first(
            "#{pid}|#{pane_pid}|#{session_id}|#{window_id}|#{@agent-id}",
            0,
            "900|100|$3|@1|\n",
            "",
        );
        assert_eq!(rows(&w, &["list"])[0]["unread"], 1);
        // Listing writes no offset.
        let offsets = std::fs::read_dir(w.state().join("mail"))
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|x| x == "offset")
            })
            .count();
        assert_eq!(offsets, 0);
    }

    #[test]
    fn list_of_six_agents_is_one_pane_list() {
        // test 10: six running agents, their tags rotated one place: one list-panes, every row by its own pane.
        let w = World::human("");
        let mut rows = Vec::new();
        let mut records = Vec::new();
        for n in 0..6u32 {
            let id = format!("{:012x}", 0xe00 + n);
            let pane = format!("%{}", 30 + n);
            records.push(crate::agents::core_fixture::member(&w, &id, json!({"name": format!("w{n}"), "pane": pane,"startCommand":crate::agents::fixture::launch_command(&pane)})));
            let tag = format!("{:012x}", 0xe00 + (n + 1) % 6);
            rows.push(format!("{pane}|@5|{}|{tag}|w{}", 330 + n, (n + 1) % 6));
        }
        w.panes(&rows.iter().map(String::as_str).collect::<Vec<_>>());
        list_snapshot(&w, &records, None);
        w.fakes.clear_log();
        let reply = list(&w.ctx, &w.request(&["list"])).unwrap();
        w.fakes.hc_done().unwrap();
        assert_eq!(w.fakes.hc_calls().len(), 8);
        let got: Vec<String> = reply["agents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                format!(
                    "{}@{}",
                    r["name"].as_str().unwrap(),
                    r["pane"].as_str().unwrap()
                )
            })
            .collect();
        assert_eq!(
            got,
            ["w0@%30", "w1@%31", "w2@%32", "w3@%33", "w4@%34", "w5@%35"]
        );
        let verbs: Vec<String> = w.fakes.mux_calls().iter().map(|c| c[1].clone()).collect();
        assert_eq!(verbs, ["display-message", "list-panes"]);
    }

    #[test]
    fn focus_read_back_that_fails_to_run_is_a_target_refusal() {
        // D9: the read-back after the select fails as a call (no server, a timeout): `2 target`, never another check.
        let w = World::human("");
        cf::member(
            &w,
            ID,
            json!({"startCommand":crate::agents::fixture::launch_command("%9")}),
        );
        cf::online(&w);
        w.panes(&["%9|@5|300|aaaaaaaaaaaa|worker"]);
        w.fakes.mux_script("#{window_active}", |_| {
            Err(crate::error::Refusal {
                code: 1,
                check: "endpoint",
                message: "rmux endpoint did not answer".into(),
                reason: None,
                leftover: None,
                details: Default::default(),
            })
        });
        assert_eq!(
            run(&w, focus, &["focus", "worker"]),
            "2 target the agent's pane is no longer its launch"
        );
    }

    #[test]
    fn cli_focus_hc_named_and_steps_restore_detached() {
        use crate::agents::core_fixture as cf;
        for args in [
            vec!["focus", "next"],
            vec!["focus", "prev"],
            vec!["focus", "-Next"],
            vec!["focus", "-Prev"],
        ] {
            let w = World::human("");
            let c = w.caller();
            let a = cf::member(&w, ID, json!({"name":"next"}));
            let b = cf::member(&w, "bbbbbbbbbbbb", json!({"name":"prev","pane":"%8"}));
            let n = if args[1] == "prev" || args[1] == "-Prev" {
                "prev"
            } else {
                "next"
            };
            w.panes(&[]);
            if args[1].starts_with('-') {
                cf::online(&w);
                cf::listing(&w, &super::super::membership::team(&c), &[]);
                for r in [&a, &b] {
                    cf::get(&w, r["hcAddress"].as_str().unwrap(), cf::wire(r));
                }
            }
            cf::online(&w);
            let address = if n == "next" {
                "taaaaaaaaaaaa"
            } else {
                "tbbbbbbbbbbbb"
            };
            w.fakes.mux_first(
                "new-window",
                0,
                &format!("%20|@7|hc attach {address}\n"),
                "",
            );
            w.launches_hold();
            w.fakes.mux_first("#{window_active}", 0, "%20|1|1|1\n", "");
            w.fakes
                .mux_first("show-options -qv -t $3 @mux-agents-sidebar", 0, "off\n", "");
            let out = focus(&w.ctx, &w.request(&args)).unwrap();
            w.fakes.hc_done().unwrap();
            assert_eq!(
                Value::Object(out).to_string(),
                format!(r#"{{"name":"{n}","pane":"%20","window":"@7","sidebar":null}}"#)
            );
            let calls = w.fakes.hc_calls();
            assert_eq!(
                calls
                    .iter()
                    .map(|(_, a, _)| a[0].as_str())
                    .collect::<Vec<_>>(),
                if args[1].starts_with('-') {
                    vec!["--version", "ls", "get", "get", "--version"]
                } else {
                    vec!["--version"]
                }
            );
            assert_eq!(
                w.fakes
                    .mux_calls()
                    .iter()
                    .filter(|a| a[1] == "new-window")
                    .count(),
                1
            );
            assert!(
                !calls
                    .iter()
                    .any(|(_, a, _)| ["run", "kill"].contains(&a[0].as_str()))
            );
        }
    }

    #[test]
    fn focus_member_opens_by_id_and_reaches_hc_only_to_reopen() {
        // (case, a validated view, a reopen core, the member exists, what it gives)
        for (case, present, reopen, exists, want) in [
            ("view", true, false, true, "focused %9 true"),
            ("reopened", false, true, true, "focused %19 true"),
            ("no view", false, false, true, "no view"),
            ("gone", false, false, false, "gone"),
        ] {
            let w = World::human("");
            let c = w.caller();
            cf::member(&w, "bbbbbbbbbbbb", json!({"pane": "%7"})); // the same name "worker", another id
            if exists {
                cf::member(&w, ID, json!({}));
            }
            if present {
                let mut row = crate::agents::fixture::row_of("%9|@5|300||", &[]);
                row.command = "hc attach taaaaaaaaaaaa".into();
                w.pane_rows(&[row]);
            } else {
                w.panes(&[]);
            }
            w.launches_hold();
            w.fakes
                .mux_rule("new-window", 0, "%19|@8|hc attach taaaaaaaaaaaa\n", "");
            w.fakes.mux_rule(
                "#{window_active}",
                0,
                if present { "%9|1|1|1\n" } else { "%19|1|1|1\n" },
                "",
            );
            if reopen {
                cf::online(&w);
            }
            let core = reopen.then(|| crate::hc::connect(&w.ctx).unwrap());
            let got = match focus_member(&w.ctx, core.as_ref(), &c, ID, None).unwrap() {
                Member::Focused(f) => format!("focused {} {}", f.pane, f.id == ID),
                Member::NoView => "no view".into(),
                Member::Gone => "gone".into(),
            };
            assert_eq!(got, want, "{case}");
            assert_eq!(
                w.fakes
                    .mux_calls()
                    .iter()
                    .filter(|a| a[1] == "new-window")
                    .count(),
                usize::from(case == "reopened"),
                "{case}"
            );
            assert!(
                reopen || w.fakes.hc_calls().is_empty(),
                "{case}: a validated view needs no hc"
            );
            w.fakes.hc_done().unwrap();
        }
    }
}
