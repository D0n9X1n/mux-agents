//! The keeper's loop as a pure state machine (R11 keeper): it is fed the goals record and hc's terminal facts, and
//! answers the sends to make. The process around it (the lock, the raw connections, the clock, the record writes)
//! only carries these in and out, so every rule here is replay-tested without a core.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::goals::Goals;
use crate::goals::keeper_spec::{Member, Received, Term, goal_hash, message, owed, resolve};
use crate::goals::nudge::{self, Period, Status};
use crate::parse::Client;

/// What hc says of one terminal now, as the keeper keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fact {
    pub term: Term,
    pub status: Option<String>,
    pub status_ms: u64,
    pub turn: u64,
}

/// One send the keeper should make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Send {
    /// The goal's key in the record (an address).
    pub address: String,
    /// The terminal it goes to.
    pub terminal: String,
    pub text: String,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// The goal now in the record (its hash; None: a clear).
    Deliver(Option<String>),
    /// A keep-working nudge for this idle period.
    Nudge(Period),
    /// A clear no client can take (Copilot has no goal to clear; the agent's terminal is gone): recorded as given,
    /// with nothing sent.
    Settle,
}

/// What the keeper remembers between looks: hc's facts by address, and the sends in flight (one per address).
#[derive(Debug, Default)]
pub struct Keeper {
    pub facts: BTreeMap<String, Fact>,
    pub in_flight: BTreeMap<String, Kind>,
}

/// A clear settled with nothing sent.
fn settle(address: &str) -> Send {
    Send {
        address: address.to_string(),
        terminal: String::new(),
        text: String::new(),
        kind: Kind::Settle,
    }
}

/// A record entry's member identity, when the record has one (`member: {team, id, gen}`).
pub fn member_of(v: &Value) -> Option<(String, String, String)> {
    let m = v.get("member")?;
    Some((
        m.get("team")?.as_str()?.to_string(),
        m.get("id")?.as_str()?.to_string(),
        m.get("gen")?.as_str()?.to_string(),
    ))
}

/// A terminal's facts from a `Terminal` object (`terminal.list`, a snapshot, a created event).
pub fn fact(v: &Value) -> Option<Fact> {
    let address = v.get("address")?.as_str()?.to_string();
    let labels = v
        .get("labels")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let client = v["foreground"]["name"].as_str().and_then(|n| match n {
        "claude" => Some(Client::Claude),
        "copilot" => Some(Client::Copilot),
        _ => None,
    });
    Some(Fact {
        term: Term {
            address,
            labels,
            live: v.get("state").and_then(Value::as_str) == Some("live"),
            client,
        },
        status: v["status"]["state"].as_str().map(String::from),
        status_ms: v["status_ms"].as_u64().unwrap_or(0),
        turn: v["turn"].as_u64().unwrap_or(0),
    })
}

impl Keeper {
    /// Takes a snapshot: every terminal hc reports, replacing what was known.
    pub fn snapshot(&mut self, terminals: &[Value]) {
        self.facts = terminals
            .iter()
            .filter_map(fact)
            .map(|f| (f.term.address.clone(), f))
            .collect();
    }

    /// Takes one event's params (`{terminal, type, data}`), read at `now_ms`. A status event as hc sends it (measured,
    /// hc 0.1.22) is `data.status.state` with no time of its own: a change of state starts its period at `now_ms`.
    pub fn event(&mut self, params: &Value, now_ms: u64) {
        let Some(address) = params["terminal"].as_str() else {
            return;
        };
        let data = &params["data"];
        match params["type"].as_str() {
            Some("created") | Some("restarted") => {
                if let Some(f) = fact(data) {
                    self.facts.insert(address.to_string(), f);
                }
            }
            Some("finished") | Some("removed") | Some("lost") => {
                if let Some(f) = self.facts.get_mut(address) {
                    f.term.live = false;
                }
            }
            Some("status") => {
                if let Some(f) = self.facts.get_mut(address) {
                    let state = data["status"]["state"]
                        .as_str()
                        .or(data["state"].as_str())
                        .map(String::from);
                    // The same state again (a record or title changed) keeps its period.
                    if state != f.status {
                        f.status = state;
                        f.status_ms = data["status_ms"].as_u64().unwrap_or(now_ms);
                    }
                }
            }
            Some("turn") => {
                if let Some(f) = self.facts.get_mut(address) {
                    f.turn = data["turn"].as_u64().unwrap_or(f.turn);
                }
            }
            Some("foreground") => {
                if let Some(f) = self.facts.get_mut(address) {
                    f.term.client = match data["name"].as_str() {
                        Some("claude") => Some(Client::Claude),
                        Some("copilot") => Some(Client::Copilot),
                        _ => None,
                    };
                }
            }
            Some("labels") => {
                if let (Some(f), Some(m)) =
                    (self.facts.get_mut(address), data["labels"].as_object())
                {
                    f.term.labels = m
                        .iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                        .collect();
                }
            }
            _ => {}
        }
    }

    /// The terminal a goal keyed `address` goes to: by its member labels when the record names a member, else the
    /// live, non-kept terminal at that address.
    fn target(&self, address: &str, member: Option<&(String, String, String)>) -> Option<&Fact> {
        let terms: Vec<Term> = self.facts.values().map(|f| f.term.clone()).collect();
        let term = match member {
            Some((team, id, generation)) => resolve(
                &Member {
                    team,
                    id,
                    generation,
                },
                &terms,
            )?
            .clone(),
            None => {
                let t = &self.facts.get(address)?.term;
                let kept = t.labels.iter().any(|(k, _)| k == crate::agents::kept::KEPT);
                if !t.live || kept {
                    return None;
                }
                t.clone()
            }
        };
        self.facts.get(&term.address)
    }

    /// The sends due now. `goals` is the record; `members` its member identities by address; `received` and `nudged`
    /// the per-agent records; `before` the goal each agent last received, as text, for a clear's form.
    pub fn due(
        &self,
        goals: &Goals,
        members: &BTreeMap<String, (String, String, String)>,
        received: &BTreeMap<String, Received>,
        nudged: &BTreeMap<String, Period>,
        now_ms: u64,
        idle_ms: u64,
    ) -> Vec<Send> {
        let mut out = Vec::new();
        // Every address with a goal now, or one that received a goal and may be owed a clear.
        let mut addresses: Vec<&String> = goals.agents.keys().chain(received.keys()).collect();
        if goals.session.is_some() {
            addresses.extend(self.facts.keys());
        }
        addresses.sort();
        addresses.dedup();
        for address in addresses {
            if self.in_flight.contains_key(address) {
                continue;
            }
            let last = received.get(address.as_str());
            let cleared = !goals.agents.contains_key(address.as_str()) && goals.session.is_none();
            let Some(fact) = self.target(address, members.get(address)) else {
                // Gone, and its goal ended: nothing can take the clear, so it is settled.
                if cleared && owed(None, last) {
                    out.push(settle(address));
                }
                continue;
            };
            // A session goal reaches only managed members, never a plain shell or another program.
            let is_member = fact
                .term
                .labels
                .iter()
                .any(|(k, v)| k == "mux.managed" && v == "1");
            let want = match goals.agents.get(address.as_str()) {
                Some(g) => Some(g.text.as_str()),
                None if is_member => goals.session.as_ref().map(|g| g.text.as_str()),
                None => None,
            };
            let Some(client) = fact.term.client else {
                continue;
            };
            if owed(want, last) {
                // `message` needs only whether a goal was received before (a clear is owed only then), not its text.
                let had = last.is_some_and(|r| r.goal.is_some()).then_some("");
                match message(client, had, want) {
                    Some(text) => out.push(Send {
                        address: address.clone(),
                        terminal: fact.term.address.clone(),
                        text,
                        kind: Kind::Deliver(want.map(goal_hash)),
                    }),
                    // A clear this client has no form for.
                    None if want.is_none() => out.push(settle(address)),
                    None => {}
                }
                continue;
            }
            // Received and current: a nudge when idle long enough, once per idle period.
            let Some(text) = want else { continue };
            let status = match fact.status.as_deref() {
                Some("idle") => Status::Idle,
                Some("done") => Status::Done,
                Some("blocked") | Some("error") => Status::Blocked,
                _ => Status::Working,
            };
            let period = Period {
                turn: fact.turn,
                idle_since_ms: fact.status_ms,
            };
            if nudge::due(
                true,
                status,
                period,
                now_ms,
                idle_ms,
                false,
                nudged.get(address.as_str()).copied(),
            ) {
                out.push(Send {
                    address: address.clone(),
                    terminal: fact.term.address.clone(),
                    text: format!("Continue toward your goal: {text}"),
                    kind: Kind::Nudge(period),
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CORE: &str = "aaaa1111bbbb2222";

    fn terminal(address: &str, client: &str, labels: Value) -> Value {
        json!({"address": address, "state": "live", "labels": labels,
               "foreground": {"name": client}, "status": {"state": "working"}, "status_ms": 0, "turn": 1})
    }

    fn member_labels(id: &str, generation: &str) -> Value {
        json!({"mux.managed": "1", "mux.team": "k:$3", "mux.id": id, "mux.gen": generation})
    }

    fn goals(agents: &[(&str, &str)], session: Option<&str>) -> Goals {
        let mut g = Goals::new(CORE);
        for (a, t) in agents {
            g.set(Some(a), t, 1).unwrap();
        }
        if let Some(t) = session {
            g.set(None, t, 1).unwrap();
        }
        g
    }

    fn none<K: Ord, V>() -> BTreeMap<K, V> {
        BTreeMap::new()
    }

    #[test]
    fn a_new_goal_is_delivered_in_the_clients_form() {
        let mut k = Keeper::default();
        k.snapshot(&[
            terminal("t1", "claude", member_labels("w1", "1")),
            terminal("t2", "copilot", member_labels("w2", "1")),
        ]);
        let due = k.due(
            &goals(&[("t1", "ship it"), ("t2", "test it")], None),
            &none(),
            &none(),
            &none(),
            0,
            nudge::IDLE_MS,
        );
        assert_eq!(due.len(), 2);
        assert_eq!(due[0].text, "/goal ship it");
        assert_eq!(due[0].kind, Kind::Deliver(Some(goal_hash("ship it"))));
        assert!(!due[1].text.starts_with('/') && due[1].text.contains("test it"));
    }

    #[test]
    fn a_received_goal_is_not_sent_again_and_a_clear_follows_one() {
        let mut k = Keeper::default();
        k.snapshot(&[terminal("t1", "claude", member_labels("w1", "1"))]);
        let mut received = BTreeMap::new();
        received.insert(
            "t1".to_string(),
            Received {
                goal: Some(goal_hash("ship it")),
                turn: 1,
            },
        );
        let g = goals(&[("t1", "ship it")], None);
        assert!(
            k.due(&g, &none(), &received, &none(), 0, nudge::IDLE_MS)
                .is_empty()
        );
        let cleared = Goals::new(CORE);
        let due = k.due(&cleared, &none(), &received, &none(), 0, nudge::IDLE_MS);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].text, "/goal clear");
        assert_eq!(due[0].kind, Kind::Deliver(None));
    }

    #[test]
    fn one_send_in_flight_per_agent() {
        let mut k = Keeper::default();
        k.snapshot(&[terminal("t1", "claude", member_labels("w1", "1"))]);
        k.in_flight
            .insert("t1".into(), Kind::Deliver(Some(goal_hash("a"))));
        assert!(
            k.due(
                &goals(&[("t1", "b")], None),
                &none(),
                &none(),
                &none(),
                0,
                nudge::IDLE_MS
            )
            .is_empty()
        );
    }

    #[test]
    fn a_session_goal_reaches_members_only_and_a_later_one() {
        let mut k = Keeper::default();
        k.snapshot(&[
            terminal("t1", "claude", member_labels("w1", "1")),
            terminal("t2", "claude", json!({})),
        ]);
        let g = goals(&[], Some("keep going"));
        let due = k.due(&g, &none(), &none(), &none(), 0, nudge::IDLE_MS);
        assert_eq!(
            due.iter().map(|s| s.terminal.as_str()).collect::<Vec<_>>(),
            ["t1"]
        );
        // A member started later gets it too.
        k.event(
            &json!({"terminal": "t3", "type": "created",
                        "data": terminal("t3", "claude", member_labels("w3", "1"))}),
            0,
        );
        let due = k.due(&g, &none(), &none(), &none(), 0, nudge::IDLE_MS);
        assert!(due.iter().any(|s| s.terminal == "t3"));
    }

    #[test]
    fn a_member_goal_follows_the_member_to_its_new_generation() {
        let mut k = Keeper::default();
        k.snapshot(&[
            terminal("t1", "claude", member_labels("w1", "1")),
            terminal("t5", "claude", member_labels("w1", "2")),
        ]);
        k.event(
            &json!({"terminal": "t1", "type": "finished", "data": {}}),
            0,
        );
        let mut members = BTreeMap::new();
        members.insert("t1".to_string(), ("k:$3".into(), "w1".into(), "2".into()));
        let due = k.due(
            &goals(&[("t1", "ship it")], None),
            &members,
            &none(),
            &none(),
            0,
            nudge::IDLE_MS,
        );
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].terminal, "t5", "the member's live generation");
        assert_eq!(due[0].address, "t1", "the record's key");
    }

    #[test]
    fn a_kept_shell_or_a_finished_terminal_gets_nothing() {
        let mut k = Keeper::default();
        let mut kept = member_labels("w1", "1");
        kept["mux.kept"] = "k:$3".into();
        k.snapshot(&[
            terminal("t1", "claude", kept),
            terminal("t2", "claude", member_labels("w2", "1")),
        ]);
        k.event(
            &json!({"terminal": "t2", "type": "finished", "data": {}}),
            0,
        );
        assert!(
            k.due(
                &goals(&[("t1", "a"), ("t2", "b")], None),
                &none(),
                &none(),
                &none(),
                0,
                nudge::IDLE_MS
            )
            .is_empty()
        );
    }

    #[test]
    fn a_terminal_running_no_client_gets_nothing() {
        let mut k = Keeper::default();
        k.snapshot(&[terminal("t1", "zsh", member_labels("w1", "1"))]);
        assert!(
            k.due(
                &goals(&[("t1", "a")], None),
                &none(),
                &none(),
                &none(),
                0,
                nudge::IDLE_MS
            )
            .is_empty()
        );
    }

    #[test]
    fn one_nudge_per_idle_period_after_the_goal_was_received() {
        let mut k = Keeper::default();
        k.snapshot(&[terminal("t1", "claude", member_labels("w1", "1"))]);
        k.event(&json!({"terminal": "t1", "type": "status", "data": {"state": "idle", "status_ms": 1000}}), 0);
        let mut received = BTreeMap::new();
        received.insert(
            "t1".to_string(),
            Received {
                goal: Some(goal_hash("ship it")),
                turn: 1,
            },
        );
        let g = goals(&[("t1", "ship it")], None);
        let at = 1000 + nudge::IDLE_MS;
        let due = k.due(&g, &none(), &received, &none(), at, nudge::IDLE_MS);
        assert_eq!(due.len(), 1);
        let Kind::Nudge(period) = due[0].kind else {
            panic!("{due:?}")
        };
        let mut nudged = BTreeMap::new();
        nudged.insert("t1".to_string(), period);
        assert!(
            k.due(&g, &none(), &received, &nudged, at + 1, nudge::IDLE_MS)
                .is_empty()
        );
        // Blocked: never.
        k.event(&json!({"terminal": "t1", "type": "status", "data": {"state": "blocked", "status_ms": 9000}}), 0);
        assert!(
            k.due(
                &g,
                &none(),
                &received,
                &none(),
                9000 + nudge::IDLE_MS,
                nudge::IDLE_MS
            )
            .is_empty()
        );
    }

    #[test]
    fn events_keep_the_facts() {
        let mut k = Keeper::default();
        k.snapshot(&[terminal("t1", "zsh", member_labels("w1", "1"))]);
        k.event(
            &json!({"terminal": "t1", "type": "foreground", "data": {"name": "claude"}}),
            0,
        );
        k.event(
            &json!({"terminal": "t1", "type": "turn", "data": {"turn": 7}}),
            0,
        );
        let f = &k.facts["t1"];
        assert_eq!(f.term.client, Some(Client::Claude));
        assert_eq!(f.turn, 7);
        k.event(
            &json!({"terminal": "t1", "type": "labels", "data": {"labels": {"mux.kept": "k:$3"}}}),
            0,
        );
        assert!(
            k.facts["t1"]
                .term
                .labels
                .iter()
                .any(|(k, _)| k == "mux.kept")
        );
    }

    #[test]
    fn a_record_entry_may_name_its_member() {
        assert_eq!(
            member_of(
                &json!({"text": "a", "setMs": 1, "member": {"team": "k:$3", "id": "w1", "gen": "2"}})
            ),
            Some(("k:$3".into(), "w1".into(), "2".into()))
        );
        assert_eq!(member_of(&json!({"text": "a", "setMs": 1})), None);
    }
}
