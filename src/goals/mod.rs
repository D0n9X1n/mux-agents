//! Agent and session goals (R11): one goals record per hc core, written only through team_state under
//! the state lock. An agent's own goal wins over its session's. The goal keeper (one process per core) delivers each
//! change in the client's own form and nudges an idle agent.

pub mod driver;
pub mod host;
pub mod keeper;
pub mod keeper_spec;
pub mod link;
pub mod nudge;
pub mod rpc;
pub mod run;
pub mod start;
pub mod verb;

use std::collections::BTreeMap;

use serde_json::{Value, json};

/// A goal: its text and when it was set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Goal {
    pub text: String,
    pub set_ms: u64,
}

/// The goals of one hc core: the session goal, agent goals by terminal address, and what the goal keeper gave each
/// agent (by terminal address).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Goals {
    pub core_id: String,
    pub session: Option<Goal>,
    pub agents: BTreeMap<String, Goal>,
    pub delivery: BTreeMap<String, Delivery>,
}

/// What the keeper gave one agent: the change it last received (`lastReceived`), and the idle period it was last
/// nudged for (`lastNudged`). Written by the keeper only, under the goals lock.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Delivery {
    pub received: Option<keeper_spec::Received>,
    pub nudged: Option<nudge::Period>,
}

/// What one change did, for the reply and for delivery: the goal an agent had before and has now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub address: Option<String>,
    pub before: Option<String>,
    pub after: Option<String>,
}

impl Goals {
    pub fn new(core_id: &str) -> Goals {
        Goals {
            core_id: core_id.to_string(),
            ..Goals::default()
        }
    }

    /// Sets or replaces `address`'s goal (`None`: the session goal).
    pub fn set(
        &mut self,
        address: Option<&str>,
        text: &str,
        now_ms: u64,
    ) -> Result<Change, &'static str> {
        check_text(text)?;
        if let Some(a) = address {
            check_address(a)?;
        }
        // The same goal again changes nothing: the record keeps its first time.
        let current = match address {
            Some(a) => self.agents.get(a),
            None => self.session.as_ref(),
        };
        if current.is_some_and(|g| g.text == text) {
            return Ok(Change {
                address: address.map(String::from),
                before: Some(text.to_string()),
                after: Some(text.to_string()),
            });
        }
        let goal = Goal {
            text: text.to_string(),
            set_ms: now_ms,
        };
        let before = match address {
            Some(a) => self.agents.insert(a.to_string(), goal),
            None => self.session.replace(goal),
        };
        Ok(Change {
            address: address.map(String::from),
            before: before.map(|g| g.text),
            after: Some(text.to_string()),
        })
    }

    /// Ends `address`'s goal (`None`: the session goal only; every agent goal stays).
    pub fn clear(&mut self, address: Option<&str>) -> Vec<Change> {
        let ended = |address: Option<String>, g: Goal| Change {
            address,
            before: Some(g.text),
            after: None,
        };
        match address {
            Some(a) => self
                .agents
                .remove(a)
                .map(|g| ended(Some(a.to_string()), g))
                .into_iter()
                .collect(),
            None => self
                .session
                .take()
                .map(|g| ended(None, g))
                .into_iter()
                .collect(),
        }
    }

    /// Ends every goal: the session goal and each agent goal (`goal -Clear -All`).
    pub fn clear_all(&mut self) -> Vec<Change> {
        let mut out = self.clear(None);
        out.extend(
            std::mem::take(&mut self.agents)
                .into_iter()
                .map(|(a, g)| Change {
                    address: Some(a),
                    before: Some(g.text),
                    after: None,
                }),
        );
        out
    }

    /// `clear`, with the address checked as `set` checks it: a blank or flag-like address is refused.
    pub fn clear_checked(&mut self, address: Option<&str>) -> Result<Vec<Change>, &'static str> {
        if let Some(a) = address {
            check_address(a)?;
        }
        Ok(self.clear(address))
    }

    /// The goal `address` works toward: its own, else its session's.
    pub fn effective(&self, address: &str) -> Option<&Goal> {
        self.agents.get(address).or(self.session.as_ref())
    }

    pub fn is_empty(&self) -> bool {
        self.session.is_none() && self.agents.is_empty()
    }

    pub fn to_json(&self) -> Value {
        let goal = |g: &Goal| json!({"text": g.text, "setMs": g.set_ms});
        let mut v = json!({
            "coreId": self.core_id,
            "session": self.session.as_ref().map(goal),
            "agents": self
                .agents
                .iter()
                .map(|(a, g)| (a.clone(), goal(g)))
                .collect::<serde_json::Map<_, _>>(),
        });
        // Only once the keeper has given something: a record of goals alone stays as an earlier version wrote it.
        if !self.delivery.is_empty() {
            v["delivery"] = self
                .delivery
                .iter()
                .map(|(a, d)| (a.clone(), d.to_json()))
                .collect::<serde_json::Map<_, _>>()
                .into();
        }
        v
    }

    /// A record as written, or None when it is not one: no core id, a goal that is not one, or a goal or address the
    /// verb would refuse now (`check_text`, `check_address`), such as one a previous revision stored. One bad entry
    /// refuses the whole record, so it is never listed, never delivered, and never written back by another change.
    pub fn from_json(v: &Value) -> Option<Goals> {
        let goal = |v: &Value| -> Option<Goal> {
            let text = v.get("text")?.as_str()?;
            check_text(text).ok()?;
            Some(Goal {
                text: text.to_string(),
                set_ms: v.get("setMs")?.as_u64()?,
            })
        };
        let core_id = v
            .get("coreId")?
            .as_str()
            .filter(|c| !c.is_empty())?
            .to_string();
        let session = match v.get("session") {
            None | Some(Value::Null) => None,
            Some(g) => Some(goal(g)?),
        };
        let mut agents = BTreeMap::new();
        if let Some(map) = v.get("agents") {
            for (a, g) in map.as_object()? {
                check_address(a).ok()?;
                agents.insert(a.clone(), goal(g)?);
            }
        }
        let mut delivery = BTreeMap::new();
        if let Some(map) = v.get("delivery") {
            for (a, d) in map.as_object()? {
                check_address(a).ok()?;
                delivery.insert(a.clone(), Delivery::from_json(d)?);
            }
        }
        Some(Goals {
            core_id,
            session,
            agents,
            delivery,
        })
    }
}

impl Delivery {
    fn to_json(&self) -> Value {
        let mut v = json!({});
        if let Some(r) = &self.received {
            v["lastReceived"] = json!({"goal": r.goal, "turn": r.turn});
        }
        if let Some(p) = &self.nudged {
            v["lastNudged"] = json!({"turn": p.turn, "idleSinceMs": p.idle_since_ms});
        }
        v
    }

    /// One entry as written, or None: only `lastReceived` (a goal hash or null, and a turn) and `lastNudged` (a turn
    /// and an idle start), each complete.
    fn from_json(v: &Value) -> Option<Delivery> {
        let map = v.as_object()?;
        if map.keys().any(|k| k != "lastReceived" && k != "lastNudged") {
            return None;
        }
        let received = match map.get("lastReceived") {
            None => None,
            Some(r) => {
                let goal = match r.get("goal")? {
                    Value::Null => None,
                    Value::String(h)
                        if h.len() == 32
                            && h.bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
                    {
                        Some(h.clone())
                    }
                    _ => return None,
                };
                Some(keeper_spec::Received {
                    goal,
                    turn: r.get("turn")?.as_u64()?,
                })
            }
        };
        let nudged = match map.get("lastNudged") {
            None => None,
            Some(p) => Some(nudge::Period {
                turn: p.get("turn")?.as_u64()?,
                idle_since_ms: p.get("idleSinceMs")?.as_u64()?,
            }),
        };
        Some(Delivery { received, nudged })
    }
}

/// Whether the JSON text `text` (already parsed once, so valid) has an object holding one key twice, after its escapes
/// are read (`t1` and `t\u0031` are one key). serde_json keeps only the last of them, so a record read through it
/// cannot tell which goal stands: such a record is refused whole. A small streaming scan of the raw text.
pub fn duplicate_key(text: &[u8]) -> bool {
    // Per open container: the keys seen (objects only) and whether the next string is a key.
    let mut open: Vec<Option<(std::collections::HashSet<String>, bool)>> = Vec::new();
    let mut i = 0;
    while i < text.len() {
        match text[i] {
            b'"' => {
                let start = i;
                i += 1;
                while i < text.len() && text[i] != b'"' {
                    i += if text[i] == b'\\' { 2 } else { 1 };
                }
                if let Some(Some((keys, expect_key))) = open.last_mut()
                    && *expect_key
                {
                    *expect_key = false;
                    let raw = text.get(start..=i).unwrap_or_default();
                    let Ok(key) = serde_json::from_slice::<String>(raw) else {
                        return true;
                    };
                    if !keys.insert(key) {
                        return true;
                    }
                }
            }
            b'{' => open.push(Some((Default::default(), true))),
            b'[' => open.push(None),
            b'}' | b']' => {
                open.pop();
            }
            b',' => {
                if let Some(Some((_, expect_key))) = open.last_mut() {
                    *expect_key = true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// The `goal` verb's usage line.
pub const USAGE: &str = "usage: mux-agent goal <address> [--] <text> | goal -Clear <address> | goal -Session [--] <text> | goal -Clear -Session | goal -Clear -All | goal -List [-Text]";

/// The words Claude Code's `/goal` takes as a clear (measured, 2.1.326).
pub const CLEAR_WORDS: [&str; 6] = ["clear", "stop", "off", "reset", "none", "cancel"];

/// The longest goal text: Claude Code's own limit for `/goal` (measured, 2.1.326).
pub const MAX_TEXT: usize = 4000;

/// A goal is one line of text (a newline would submit it early), not blank, at most `MAX_TEXT` characters.
pub fn check_text(text: &str) -> Result<(), &'static str> {
    // One line, plain: no control character (a newline would submit it early, an escape would reach the terminal),
    // no Unicode line or paragraph separator.
    if text
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err("a goal is one plain line");
    }
    if js_trim(text).is_empty() {
        return Err("a goal needs some text");
    }
    // Claude Code counts UTF-16 code units (measured, 2.1.326).
    if text.encode_utf16().count() > MAX_TEXT {
        return Err("a goal is at most 4000 characters");
    }
    // Claude Code reads the whole text, trimmed, in any case, as its own clear when it is one of these words.
    if CLEAR_WORDS.contains(&js_trim(text).to_lowercase().as_str()) {
        return Err("that text is a clear word to Claude Code; say more");
    }
    Ok(())
}

/// JavaScript's `String.prototype.trim`, as Claude Code applies it: Rust's whitespace, and U+FEFF too.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
}

/// A terminal address as hc names one (`t7`), never a flag.
fn check_address(address: &str) -> Result<(), &'static str> {
    let ok = !address.is_empty()
        && !address.starts_with('-')
        && address
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/'));
    if ok {
        Ok(())
    } else {
        Err("not a terminal address")
    }
}

#[cfg(test)]
mod tests;
