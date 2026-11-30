//! `mux-agent goal` (R11): set, replace or clear a goal of one agent or of the caller's core's session, or list them.
//! It only records, in the caller's core's goals record (team_state). Every delivery is the goal keeper's: it gives
//! each client its goal in the client's own form, from the record, and until it runs nothing is sent (the reply
//! says so). Only a person changes goals.

use serde_json::{Map, Value, json};

use crate::cli::Request;
use crate::ctx::Ctx;
use crate::error::{Res, refuse};
use crate::goals::{Change, Goal};

/// One `goal` call, parsed: exactly one of the six forms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Form {
    /// `goal <address> <text>` (`Some`), or `goal -Session <text>` (`None`).
    Set(Option<String>, String),
    /// `goal -Clear <address>` (`Some`), or `goal -Clear -Session` (`None`: the session goal only).
    Clear(Option<String>),
    /// `goal -List`.
    List,
    /// `goal -Clear -All`: the session goal and every agent goal, only when asked for exactly.
    ClearAll,
}

/// The form of `request`, or the usage refusal for anything else (a session set with no text never clears).
pub fn form(request: &Request) -> Result<Form, &'static str> {
    let (session, clear, list, all) = (
        request.switch("Session"),
        request.switch("Clear"),
        request.switch("List"),
        request.switch("All"),
    );
    match (session, clear, list, all, request.positional.as_slice()) {
        (false, false, false, false, [a, text]) => Ok(Form::Set(Some(a.clone()), text.clone())),
        (true, false, false, false, [text]) => Ok(Form::Set(None, text.clone())),
        (false, true, false, false, [a]) => Ok(Form::Clear(Some(a.clone()))),
        (true, true, false, false, []) => Ok(Form::Clear(None)),
        (false, true, false, true, []) => Ok(Form::ClearAll),
        (false, false, true, false, []) => Ok(Form::List),
        _ => Err(crate::goals::USAGE),
    }
}

/// Only a person sets or clears goals: an agent (sandboxed or not, a managed member included) is refused, as `notify`
/// refuses one. Listing is anyone's.
pub fn person_only(member: bool, agent: bool) -> Result<(), &'static str> {
    if member || agent {
        return Err("only a person sets or clears goals");
    }
    Ok(())
}

/// What the client is told for one change: the new goal, or the end of the old one.
pub fn client_form(change: &Change) -> Option<String> {
    match (&change.before, &change.after) {
        (_, Some(text)) => Some(format!("/goal {text}")),
        (Some(_), None) => Some("/goal clear".into()),
        (None, None) => None,
    }
}

fn now_ms(ctx: &Ctx) -> u64 {
    ctx.clock
        .now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn goal_json(g: &Goal) -> Value {
    json!({"text": g.text, "setMs": g.set_ms})
}

/// What the reply says of delivery once the change is recorded and the core's goal keeper runs.
pub const DELIVERY: &str = "recorded; the goal keeper delivers it";

/// What the reply says when the keeper could not be started: the change stands, nothing is given yet.
pub const NOT_STARTED: &str = "recorded; the goal keeper could not be started, so nothing is delivered yet: the next goal change tries again";

/// Makes sure the goal keeper of `core_id` runs: one raw `terminal.run` on the caller's core (never the hc CLI), hidden
/// and unique by name, with this state root. `started`, `running` (its name is taken: one runs), or `not started`
/// (no answer or another refusal; the change stays recorded).
pub fn start_keeper(ctx: &Ctx, core_id: &str) -> &'static str {
    let Ok(endpoint) = crate::hc::endpoint(ctx) else {
        return "not started";
    };
    let root = ctx.state_root.to_string_lossy().into_owned();
    let mut env = vec![("MUX_AGENTS_STATE", root.as_str())];
    if let Some(idle) = ctx.env.get(crate::goals::keeper::IDLE_VAR) {
        env.push((crate::goals::keeper::IDLE_VAR, idle));
    }
    // A caller that reaches its core through HC_SOCKET: the keeper reaches the same one.
    if let Some(socket) = ctx.env.get("HC_SOCKET").filter(|s| !s.is_empty()) {
        env.push(("HC_SOCKET", socket));
    }
    let request =
        crate::goals::start::run_request(1, &ctx.exe.to_string_lossy(), core_id, &root, &env);
    let reply = ctx
        .hc
        .raw(&endpoint, &request, std::time::Duration::from_secs(10));
    match reply.as_ref().map(crate::goals::start::started) {
        Some(crate::goals::start::Started::New(_)) => "started",
        Some(crate::goals::start::Started::Running) => "running",
        _ => "not started",
    }
}

/// The reply fields of a recorded change: the keeper's start and what it means for delivery.
fn keeper_reply(ctx: &Ctx, core_id: &str, reply: &mut Map<String, Value>) {
    let keeper = start_keeper(ctx, core_id);
    reply.insert("keeper".into(), keeper.into());
    let delivery = if keeper == "not started" {
        NOT_STARTED
    } else {
        DELIVERY
    };
    reply.insert("delivery".into(), delivery.into());
}

/// `up -Goal`'s entry, after the leader is launched: records `text` as the goal of the agent at `address` on the
/// caller's core (by a raw hello) and starts that core's keeper. The caller is already proven a person (`up`'s gate).
pub(crate) fn record_agent_goal(ctx: &Ctx, address: &str, text: &str) -> Res<Map<String, Value>> {
    let core_id = crate::agents::team_state::canonical_core_id(&crate::hc::core_id(ctx)?)
        .map_err(crate::error::Refusal::internal)?;
    let now = now_ms(ctx);
    let changes = match crate::agents::team_state::goals(ctx, &core_id, |g| {
        g.set(Some(address), text, now).map(|c| vec![c])
    })? {
        Ok(c) => c,
        Err(why) => return refuse(2, "usage", why),
    };
    let mut reply = Map::new();
    reply.insert("coreId".into(), core_id.clone().into());
    reply.insert("address".into(), address.into());
    reply.insert("changes".into(), changes_json(&changes));
    keeper_reply(ctx, &core_id, &mut reply);
    Ok(reply)
}

/// `open -Goal`'s entry: records `text` as the session goal of the named core `core_id` (any case; the record's id is
/// canonical) with the verb's own checks (a person only, the text rules, the cap), then starts that core's keeper as
/// `goal -Session` does. The reply is `goal -Session`'s.
pub fn record_session_goal(ctx: &Ctx, core_id: &str, text: &str) -> Res<Map<String, Value>> {
    crate::sandbox::assert_unsandboxed(ctx)?;
    let caller = crate::caller::resolve(ctx)?;
    if let Err(why) = person_only(
        caller.member.is_some(),
        caller.kind == crate::caller::Kind::Agent,
    ) {
        return refuse(2, "authority", why);
    }
    let core_id = crate::agents::team_state::canonical_core_id(core_id)
        .map_err(crate::error::Refusal::internal)?;
    let now = now_ms(ctx);
    let changes = match crate::agents::team_state::goals(ctx, &core_id, |g| {
        g.set(None, text, now).map(|c| vec![c])
    })? {
        Ok(c) => c,
        Err(why) => return refuse(2, "usage", why),
    };
    let mut reply = Map::new();
    reply.insert("coreId".into(), core_id.clone().into());
    reply.insert("changes".into(), changes_json(&changes));
    keeper_reply(ctx, &core_id, &mut reply);
    Ok(reply)
}

/// What each agent received, by address: whether it is the agent's goal now (its own, else the session's), and the
/// turn it went in at. Set, delivered and received only: hc carries no "met" signal (measured), so none is shown.
fn delivery_json(goals: &crate::goals::Goals) -> Map<String, Value> {
    goals
        .delivery
        .iter()
        .filter_map(|(a, d)| {
            let r = d.received.as_ref()?;
            let want = goals
                .agents
                .get(a)
                .or(goals.session.as_ref())
                .map(|g| crate::goals::keeper_spec::goal_hash(&g.text));
            let delivered = r.goal.is_some() && r.goal == want;
            Some((a.clone(), json!({"delivered": delivered, "turn": r.turn})))
        })
        .collect()
}

fn changes_json(changes: &[Change]) -> Value {
    changes
        .iter()
        .map(|c| json!({"address": c.address, "before": c.before, "after": c.after}))
        .collect::<Vec<_>>()
        .into()
}

pub fn goal(ctx: &Ctx, request: &Request) -> Res<Map<String, Value>> {
    let form = match form(request) {
        Ok(f) => f,
        Err(why) => return refuse(2, "usage", why),
    };
    if form != Form::List {
        let caller = crate::caller::resolve(ctx)?;
        if let Err(why) = person_only(
            caller.member.is_some(),
            caller.kind == crate::caller::Kind::Agent,
        ) {
            return refuse(2, "authority", why);
        }
    }
    // The core id as the record and its file name it, so the reply names the same core. A raw hello, never an hc
    // command: a stopped core is refused, never started.
    let core_id = crate::agents::team_state::canonical_core_id(&crate::hc::core_id(ctx)?)
        .map_err(crate::error::Refusal::internal)?;
    let mut reply = Map::new();
    reply.insert("coreId".into(), core_id.clone().into());
    let now = now_ms(ctx);
    let changes = match form {
        Form::List => {
            let goals = crate::agents::team_state::goals_read(ctx, &core_id)?;
            reply.insert(
                "session".into(),
                goals.session.as_ref().map(goal_json).into(),
            );
            reply.insert(
                "agents".into(),
                goals
                    .agents
                    .iter()
                    .map(|(a, g)| (a.clone(), goal_json(g)))
                    .collect::<Map<_, _>>()
                    .into(),
            );
            reply.insert("delivery".into(), delivery_json(&goals).into());
            return Ok(reply);
        }
        // Recorded, then the keeper started: it gives each agent its goal (and ends one) from the record.
        Form::Set(address, text) => crate::agents::team_state::goals(ctx, &core_id, |g| {
            g.set(address.as_deref(), &text, now).map(|c| vec![c])
        })?,
        Form::Clear(address) => crate::agents::team_state::goals(ctx, &core_id, |g| {
            g.clear_checked(address.as_deref())
        })?,
        Form::ClearAll => crate::agents::team_state::goals(ctx, &core_id, |g| {
            Ok::<_, &'static str>(g.clear_all())
        })?,
    };
    let changes = match changes {
        Ok(c) => c,
        Err(why) => return refuse(2, "usage", why),
    };
    reply.insert("changes".into(), changes_json(&changes));
    keeper_reply(ctx, &core_id, &mut reply);
    Ok(reply)
}

pub fn goal_text(reply: &Map<String, Value>, _color: bool) -> String {
    let clean = |v: &Value| crate::paint::clean(v.as_str().unwrap_or(""));
    if let Some(changes) = reply.get("changes").and_then(Value::as_array) {
        let mut lines: Vec<String> = changes
            .iter()
            .map(|c| {
                let who = c["address"]
                    .as_str()
                    .map_or("session".to_string(), crate::paint::clean);
                match c["after"].as_str() {
                    Some(_) => format!("{who}: {}", clean(&c["after"])),
                    None => format!("{who}: cleared"),
                }
            })
            .collect();
        if lines.is_empty() {
            lines.push("no goal changed".into());
        }
        if let Some(d) = reply.get("delivery").and_then(Value::as_str) {
            lines.push(d.to_string());
        }
        return lines.join("\n");
    }
    let empty = Map::new();
    let delivery = reply
        .get("delivery")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    // Set, then delivered (at a turn) or not yet: never "met".
    let state = |a: &str| match delivery.get(a) {
        Some(d) if d["delivered"] == true => format!("(delivered at turn {})", d["turn"]),
        _ => "(set; not delivered yet)".to_string(),
    };
    let mut lines = Vec::new();
    if let Some(g) = reply.get("session").filter(|s| !s.is_null()) {
        lines.push(format!("session: {}", clean(&g["text"])));
    }
    let agents = reply
        .get("agents")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    for (a, g) in agents {
        lines.push(format!(
            "{}: {} {}",
            crate::paint::clean(a),
            clean(&g["text"]),
            state(a)
        ));
    }
    // An agent working toward the session goal, as the keeper gave it.
    for (a, d) in delivery {
        if !agents.contains_key(a) && d["delivered"] == true {
            lines.push(format!(
                "{}: the session goal {}",
                crate::paint::clean(a),
                state(a)
            ));
        }
    }
    if lines.is_empty() {
        let core = reply.get("coreId").and_then(Value::as_str).unwrap_or("");
        format!("no goals on core {}", crate::paint::clean(core))
    } else {
        lines.join("\n")
    }
}
