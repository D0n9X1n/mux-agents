//! `mux-agent goal` (R11): set, replace or clear a goal of one agent or of the caller's session, or list them.
//! The goal is kept in the caller's core's goals record (team_state) and given to the client in its own goal form:
//! Claude Code's `/goal <text>` and `/goal clear` (measured, 2.1.326), through `hc send`, which waits for a person's
//! draft. Copilot has no goal form (measured, 1.0.118): its goal is only recorded and nudged.

use serde_json::{Map, Value, json};

use crate::cli::Request;
use crate::ctx::Ctx;
use crate::error::{Res, refuse};
use crate::goals::{Change, Goal};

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

pub fn goal(ctx: &Ctx, request: &Request) -> Res<Map<String, Value>> {
    let core = crate::hc::connect(ctx)?;
    let core_id = core.core_id()?;
    let session = request.switch("Session");
    let mut reply = Map::new();
    reply.insert("coreId".into(), core_id.clone().into());
    if request.switch("List") {
        let goals = crate::agents::team_state::goals(ctx, &core_id, |g| Ok::<_, ()>(g.clone()))?
            .unwrap_or_default();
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
    let (address, text) = match (session, request.positional.as_slice()) {
        (true, [text]) if !request.switch("Clear") => (None, Some(text.as_str())),
        (true, []) => (None, None),
        (false, [a, text]) if !request.switch("Clear") => (Some(a.as_str()), Some(text.as_str())),
        (false, [a]) if request.switch("Clear") => (Some(a.as_str()), None),
        _ => return refuse(2, "usage", crate::goals::USAGE),
    };
    let now = now_ms(ctx);
    let changes = crate::agents::team_state::goals(ctx, &core_id, |g| match text {
        Some(t) => g.set(address, t, now).map(|c| vec![c]),
        None => Ok(g.clear(address)),
    })?;
    let changes = match changes {
        Ok(c) => c,
        Err(why) => return refuse(2, "usage", why),
    };
    // A session goal reaches its agents through the keeper, as each one is ready; an agent goal goes now.
    for change in &changes {
        if let (Some(a), Some(form)) = (&change.address, client_form(change)) {
            core.send(a, &form)?;
        }
    }
    reply.insert(
        "changes".into(),
        changes
            .iter()
            .map(|c| json!({"address": c.address, "before": c.before, "after": c.after}))
            .collect::<Vec<_>>()
            .into(),
    );
    Ok(reply)
}

pub fn goal_text(reply: &Map<String, Value>, _color: bool) -> String {
    if let Some(changes) = reply.get("changes").and_then(Value::as_array) {
        return changes
            .iter()
            .map(|c| {
                let who = c["address"].as_str().unwrap_or("session");
                match c["after"].as_str() {
                    Some(t) => format!("{who}: {t}"),
                    None => format!("{who}: cleared"),
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    let mut lines = Vec::new();
    if let Some(t) = reply.get("session").and_then(|s| s["text"].as_str()) {
        lines.push(format!("session: {t}"));
    }
    if let Some(agents) = reply.get("agents").and_then(Value::as_object) {
        for (a, g) in agents {
            lines.push(format!("{a}: {}", g["text"].as_str().unwrap_or("")));
        }
    }
    if lines.is_empty() {
        "no goals".into()
    } else {
        lines.join("\n")
    }
}
