//! The goal keeper's rules (R11 keeper), as pure decisions the keeper loop runs. This file is the tests-as-spec:
//! every rule the parent set for the keeper is one test here, written before the loop.
//!
//! The rules:
//! - One keeper per core, by an exclusive lock named for the core's canonical id.
//! - It never starts a core: every call is a raw JSON-RPC request on the core's socket or named pipe, never the hc
//!   CLI (every hc verb, `schema` included, may start one; measured).
//! - It ends when no goals remain, when its core answers with another id, or when its core is gone for the grace.
//! - A goal's agent is found by its mux labels (team, member id, generation), never by a name or an address alone.
//! - Before each delivery it re-reads the goals record and re-checks the core id, under the goals lock.
//! - The draft rule: it never forces a send; a person's draft (hc holds a send for up to 60 s after their last key)
//!   or a blocked program defers the delivery, which is retried later.
//! - Claude Code gets `/goal <text>` and `/goal clear`. Copilot gets the goal as a plain message, and nothing on a
//!   clear; its autopilot comes from `up -Client copilot -Goal` starting it with `--mode autopilot`. A kept shell
//!   gets nothing.
//! - A per-agent last-received record (the hash of the goal text it last received and the turn it went in at) makes
//!   a delivery happen once per change, retried until it is received, and in record order.
//! - On Windows the endpoint is the named pipe `\\.\pipe\<HC_SESSION>`, unless `HC_SOCKET` names one.

use crate::parse::Client;

/// What the keeper does after one look at its core and the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// Keep going: wait for the next event or record change.
    Run,
    /// End now, for this reason.
    End(&'static str),
}

/// What the keeper saw of its core: the id a raw `hello` returned, or none (refused, missing or timed out), and for
/// how long it has not answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen<'a> {
    pub hello_id: Option<&'a str>,
    pub down_ms: u64,
}

/// How long a core may not answer before the keeper ends.
pub const GRACE_MS: u64 = 30_000;

/// Whether the keeper keeps running: goals left, and its own core answering (or not yet gone for the grace).
pub fn next(goals_left: bool, core_id: &str, seen: &Seen<'_>) -> Next {
    if !goals_left {
        return Next::End("no goals remain");
    }
    match seen.hello_id {
        Some(id) if id == core_id => Next::Run,
        Some(_) => Next::End("another core answers on this endpoint"),
        None if seen.down_ms >= GRACE_MS => Next::End("the core is gone"),
        None => Next::Run,
    }
}

/// The lock that makes a keeper the only one of its core.
pub fn lock_key(canonical_core_id: &str) -> String {
    // A canonical id is `a-z0-9-`; the lock name keeps only its letters and digits.
    let id: String = canonical_core_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    format!("goal-keeper-{id}")
}

/// One terminal as `terminal.list` or an event reports it: its address, labels, state and what runs in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Term {
    pub address: String,
    pub labels: Vec<(String, String)>,
    pub live: bool,
    /// The client running in the foreground, when it is one.
    pub client: Option<Client>,
}

/// Who a goal is for, as the record names it: a team member by id and generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member<'a> {
    pub team: &'a str,
    pub id: &'a str,
    pub generation: &'a str,
}

/// A label of `t`.
fn label<'t>(t: &'t Term, k: &str) -> Option<&'t str> {
    t.labels
        .iter()
        .find(|(name, _)| name == k)
        .map(|(_, v)| v.as_str())
}

/// The one live terminal that is `member`, by its `mux.team`, `mux.id` and `mux.gen` labels, and not a kept shell
/// (`mux.kept`). None when there is none, or more than one.
pub fn resolve<'t>(member: &Member<'_>, terms: &'t [Term]) -> Option<&'t Term> {
    let mut found = terms.iter().filter(|t| {
        t.live
            && label(t, crate::agents::kept::KEPT).is_none()
            && label(t, "mux.team") == Some(member.team)
            && label(t, "mux.id") == Some(member.id)
            && label(t, "mux.gen") == Some(member.generation)
    });
    match (found.next(), found.next()) {
        (Some(one), None) => Some(one),
        _ => None,
    }
}

/// What one goal change becomes for one client: the text to send, or nothing.
pub fn message(client: Client, before: Option<&str>, after: Option<&str>) -> Option<String> {
    match client {
        Client::Claude => match (before, after) {
            (_, Some(text)) => Some(format!("/goal {text}")),
            (Some(_), None) => Some("/goal clear".into()),
            (None, None) => None,
        },
        // No goal mode: the goal as a message, and nothing to clear.
        Client::Copilot => after.map(|text| format!("Your goal: {text}")),
    }
}

/// The core check right before a send, made under the goals lock: the record's core id must be the keeper's, and
/// the core must answer with it.
pub fn may_send(record_core_id: &str, keeper_core_id: &str, hello_id: Option<&str>) -> bool {
    record_core_id == keeper_core_id && hello_id == Some(keeper_core_id)
}

/// The raw `terminal.send` request the keeper makes: never `force`, so hc's draft rule and a blocked program hold
/// it; a nudge only while the agent is idle (`if: "idle"`).
pub fn send_request(id: u64, terminal: &str, text: &str, nudge: bool) -> serde_json::Value {
    let mut params = serde_json::json!({"terminal": terminal, "text": text});
    if nudge {
        params["if"] = "idle".into();
    }
    serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "terminal.send", "params": params})
}

/// What became of one send, from hc's reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sent {
    /// It went in at this turn.
    Received(u64),
    /// Held or refused (a blocked program, a draft that never cleared): try again later.
    Retry,
}

/// A `terminal.send` reply (the whole JSON-RPC response line) read as `Sent`.
pub fn sent(reply: &serde_json::Value) -> Sent {
    if reply.get("error").is_some() {
        return Sent::Retry;
    }
    match reply["result"]["turn"].as_u64() {
        Some(turn) => Sent::Received(turn),
        None => Sent::Retry,
    }
}

/// What one agent last received: the hash of the goal text (None: a clear), and the turn it went in at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    pub goal: Option<String>,
    pub turn: u64,
}

/// The hash the last-received record keeps of a goal text.
pub fn goal_hash(text: &str) -> String {
    crate::util::sha256_hex(text)[..32].to_string()
}

/// Whether `want` (the goal now in the record, None when cleared) must still be delivered to an agent whose last
/// received is `last`. A clear is owed only to an agent that received a goal.
pub fn owed(want: Option<&str>, last: Option<&Received>) -> bool {
    match (want, last) {
        (Some(text), Some(r)) => r.goal.as_deref() != Some(goal_hash(text).as_str()),
        (Some(_), None) => true,
        (None, Some(r)) => r.goal.is_some(),
        (None, None) => false,
    }
}

/// The core's endpoint: `HC_SOCKET` when set, else on Windows the pipe `\\.\pipe\<session>`, else (Unix) the
/// measured socket paths (`keeper::socket_path`).
pub fn endpoint(env: &crate::ctx::Env, session: Option<&str>, windows: bool) -> Option<String> {
    if let Some(socket) = env.get("HC_SOCKET").filter(|s| !s.is_empty()) {
        return Some(socket.to_string());
    }
    if windows {
        return Some(format!(r"\\.\pipe\{}", session.unwrap_or("default")));
    }
    crate::goals::keeper::socket_path(env, session).map(|p| p.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CORE: &str = "aaaa1111bbbb2222";

    fn seen(id: Option<&str>, down_ms: u64) -> Seen<'_> {
        Seen {
            hello_id: id,
            down_ms,
        }
    }

    // One keeper per core: the lock is named for the canonical core id, so two keepers of one core share it, and
    // keepers of two cores do not.
    #[test]
    fn one_keeper_per_core() {
        assert_eq!(lock_key(CORE), lock_key(CORE));
        assert_ne!(lock_key(CORE), lock_key("cccc3333dddd4444"));
        assert!(lock_key(CORE).starts_with("goal-keeper-"));
        // A lock key is a state file name: nothing but the id's own characters after the prefix.
        assert!(
            lock_key(CORE)["goal-keeper-".len()..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric())
        );
    }

    // It ends with its goals, with its core gone for the grace, and at once when another core answers; it waits
    // (and starts nothing) while its core is briefly down.
    #[test]
    fn the_keeper_ends_with_its_goals_or_its_core() {
        assert_eq!(next(true, CORE, &seen(Some(CORE), 0)), Next::Run);
        assert!(matches!(
            next(false, CORE, &seen(Some(CORE), 0)),
            Next::End(_)
        ));
        assert_eq!(next(true, CORE, &seen(None, GRACE_MS - 1)), Next::Run);
        assert!(matches!(
            next(true, CORE, &seen(None, GRACE_MS)),
            Next::End(_)
        ));
        assert!(
            matches!(next(true, CORE, &seen(Some("ffff"), 0)), Next::End(w) if w.contains("another core")),
            "another core on the socket: it ends at once, sends nothing"
        );
    }

    fn term(address: &str, labels: &[(&str, &str)], client: Option<Client>) -> Term {
        Term {
            address: address.into(),
            labels: labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            live: true,
            client,
        }
    }

    const W1: Member<'static> = Member {
        team: "k:$3",
        id: "w1",
        generation: "2",
    };

    fn w1_labels(generation: &'static str) -> Vec<(&'static str, &'static str)> {
        vec![
            ("mux.managed", "1"),
            ("mux.team", "k:$3"),
            ("mux.id", "w1"),
            ("mux.gen", generation),
            ("mux.name", "worker"),
        ]
    }

    // The client is found by its mux labels: the same name or an old generation is never it, a kept shell is never
    // it, and two matches are none.
    #[test]
    fn the_client_is_found_by_its_labels() {
        let ours = term("t4", &w1_labels("2"), Some(Client::Claude));
        let terms = vec![
            term("t1", &[("mux.name", "worker")], Some(Client::Claude)),
            term("t2", &w1_labels("1"), Some(Client::Claude)),
            ours.clone(),
            term(
                "t5",
                &[("mux.team", "k:$9"), ("mux.id", "w1"), ("mux.gen", "2")],
                Some(Client::Claude),
            ),
        ];
        assert_eq!(resolve(&W1, &terms), Some(&ours));
        let mut kept = term("t6", &w1_labels("2"), None);
        kept.labels.push(("mux.kept".into(), "k:$3".into()));
        assert_eq!(resolve(&W1, &[kept.clone()]), None, "a kept shell");
        let mut finished = ours.clone();
        finished.live = false;
        assert_eq!(resolve(&W1, &[finished]), None, "a finished terminal");
        let twin = term("t7", &w1_labels("2"), Some(Client::Claude));
        assert_eq!(resolve(&W1, &[ours, twin]), None, "two matches are none");
    }

    // Claude Code gets its own `/goal` forms; Copilot gets the goal as a plain message and nothing on a clear.
    #[test]
    fn each_client_gets_its_own_form() {
        assert_eq!(
            message(Client::Claude, None, Some("ship it")).as_deref(),
            Some("/goal ship it")
        );
        assert_eq!(
            message(Client::Claude, Some("a"), Some("b")).as_deref(),
            Some("/goal b"),
            "a replace is the new goal: Claude Code replaces its goal on set (measured)"
        );
        assert_eq!(
            message(Client::Claude, Some("a"), None).as_deref(),
            Some("/goal clear")
        );
        assert_eq!(message(Client::Claude, None, None), None);
        let copilot = message(Client::Copilot, None, Some("ship it")).unwrap();
        assert!(!copilot.starts_with('/'), "no slash command: {copilot}");
        assert!(copilot.contains("ship it"), "{copilot}");
        assert_eq!(
            message(Client::Copilot, Some("a"), None),
            None,
            "Copilot has no goal to clear"
        );
    }

    // Under the goals lock, right before a send: the record is still this keeper's core, and the core still answers
    // with it.
    #[test]
    fn a_send_needs_the_core_rechecked_under_the_goals_lock() {
        assert!(may_send(CORE, CORE, Some(CORE)));
        assert!(!may_send("cccc", CORE, Some(CORE)), "the record moved");
        assert!(!may_send(CORE, CORE, Some("cccc")), "another core answers");
        assert!(!may_send(CORE, CORE, None), "the core does not answer");
    }

    // The draft rule: the keeper never forces, so hc holds a send over a person's draft and refuses a blocked
    // program; a nudge goes in only while the agent is idle.
    #[test]
    fn the_keeper_never_forces_a_send() {
        let r = send_request(7, "t4", "/goal ship it", false);
        assert_eq!(r["jsonrpc"], "2.0");
        assert_eq!(r["id"], 7);
        assert_eq!(r["method"], "terminal.send");
        assert_eq!(r["params"]["terminal"], "t4");
        assert_eq!(r["params"]["text"], "/goal ship it");
        assert!(r["params"].get("force").is_none_or(|f| f == false));
        assert!(r["params"].get("if").is_none_or(|f| f.is_null()));
        let n = send_request(8, "t4", "continue", true);
        assert_eq!(n["params"]["if"], "idle");
    }

    // A send went in only when hc says so with a turn; anything else is retried.
    #[test]
    fn only_a_received_send_counts() {
        assert_eq!(
            sent(
                &json!({"jsonrpc":"2.0","id":7,"result":{"turn":12,"status":"idle","started":true}})
            ),
            Sent::Received(12)
        );
        assert_eq!(
            sent(&json!({"jsonrpc":"2.0","id":7,"error":{"code":-32000,"message":"blocked"}})),
            Sent::Retry
        );
        assert_eq!(
            sent(&json!({"jsonrpc":"2.0","id":7,"result":{"turn":12},"error":{"code":1}})),
            Sent::Retry,
            "both a result and an error"
        );
        assert_eq!(
            sent(&json!({"jsonrpc":"2.0","id":7,"result":{}})),
            Sent::Retry
        );
    }

    // Each change is delivered once and retried until received: owed while the last received goal differs from the
    // record's; a clear is owed only to an agent that received a goal.
    #[test]
    fn each_change_is_delivered_once_until_received() {
        let got = |text: Option<&str>| Received {
            goal: text.map(goal_hash),
            turn: 3,
        };
        assert!(owed(Some("ship it"), None));
        assert!(!owed(Some("ship it"), Some(&got(Some("ship it")))));
        assert!(owed(Some("ship it now"), Some(&got(Some("ship it")))));
        assert!(
            owed(None, Some(&got(Some("ship it")))),
            "a clear after a goal"
        );
        assert!(!owed(None, None), "nothing to clear");
        assert!(!owed(None, Some(&got(None))), "already cleared");
        assert_ne!(goal_hash("a"), goal_hash("b"));
        assert_eq!(goal_hash("a"), goal_hash("a"));
        assert!(
            !goal_hash("secret goal").contains("secret"),
            "the record keeps a hash, not the text"
        );
    }

    // The endpoint: HC_SOCKET as it is, else the Windows pipe for the session, else the measured Unix socket.
    #[test]
    fn the_endpoint_is_the_socket_or_the_windows_pipe() {
        let env = |pairs: &[(&str, &str)]| {
            crate::ctx::Env::from_pairs(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())))
        };
        assert_eq!(
            endpoint(&env(&[]), Some("sw-0123abcd"), true).as_deref(),
            Some(r"\\.\pipe\sw-0123abcd")
        );
        assert_eq!(
            endpoint(&env(&[]), None, true).as_deref(),
            Some(r"\\.\pipe\default")
        );
        assert_eq!(
            endpoint(&env(&[("HC_SOCKET", r"\\.\pipe\mine")]), Some("x"), true).as_deref(),
            Some(r"\\.\pipe\mine")
        );
        assert_eq!(
            endpoint(
                &env(&[("XDG_RUNTIME_DIR", "/run/u")]),
                Some("sw-0123abcd"),
                false
            )
            .map(std::path::PathBuf::from),
            Some(
                std::path::Path::new("/run/u")
                    .join("herdr-core")
                    .join("sw-0123abcd.sock")
            ),
            "the measured socket, joined as this OS joins a path"
        );
        assert_eq!(
            endpoint(&env(&[]), Some("sw-0123abcd"), false),
            None,
            "no runtime folder and no home: no endpoint, never a guess"
        );
    }
}
