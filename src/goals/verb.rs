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

/// What the reply says of delivery while the goal keeper is not running: the goal is kept, not yet given.
pub const DELIVERY: &str = "recorded; delivered when the goal keeper runs";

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
            return Ok(reply);
        }
        // Recorded only: the goal keeper gives each agent its goal (and ends one) from the record.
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
    reply.insert(
        "changes".into(),
        changes
            .iter()
            .map(|c| json!({"address": c.address, "before": c.before, "after": c.after}))
            .collect::<Vec<_>>()
            .into(),
    );
    reply.insert("delivery".into(), DELIVERY.into());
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
    let mut lines = Vec::new();
    if let Some(g) = reply.get("session").filter(|s| !s.is_null()) {
        lines.push(format!("session: {}", clean(&g["text"])));
    }
    if let Some(agents) = reply.get("agents").and_then(Value::as_object) {
        for (a, g) in agents {
            lines.push(format!("{}: {}", crate::paint::clean(a), clean(&g["text"])));
        }
    }
    if lines.is_empty() {
        let core = reply.get("coreId").and_then(Value::as_str).unwrap_or("");
        format!("no goals on core {}", crate::paint::clean(core))
    } else {
        lines.join("\n")
    }
}
