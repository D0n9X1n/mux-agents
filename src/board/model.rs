//! The board's rows, folded from `hc events --json` (spec A decisions 4, 5): a snapshot, then events in `seq` order.
//! Pure: no process, no clock of its own (the caller passes `now_ms`), so every rule here is tested line by line.
//!
//! States follow Herdr's: an OSC 7501 `working` is working; `blocked` or `error` needs the person; otherwise a turn
//! newer than the one seen is done, else idle. A terminal that reports no status is not an agent and is not listed;
//! a finished terminal is gone. Rows are ordered pinned first, then needs you > done > working > idle.

use std::collections::BTreeMap;

use serde_json::Value;

/// A row's state, in the order the board shows them (most urgent first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    NeedsYou,
    Done,
    Working,
    Idle,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::NeedsYou => "needs you",
            State::Done => "done",
            State::Working => "working",
            State::Idle => "idle",
        }
    }
}

/// What the board keeps of one terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    pub address: String,
    pub name: String,
    pub cwd: String,
    /// The OSC 7501 report: `(state, app)`; none for a terminal that reported nothing.
    pub status: Option<(String, String)>,
    pub status_ms: Option<u64>,
    pub turn: u64,
    pub labels: BTreeMap<String, String>,
}

impl Terminal {
    fn from_json(v: &Value) -> Option<Terminal> {
        let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let address = text("address");
        if address.is_empty() || v.get("state").and_then(Value::as_str) == Some("finished") {
            return None;
        }
        let labels = v
            .get("labels")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        Some(Terminal {
            address,
            name: text("name"),
            cwd: text("cwd"),
            status: status_of(v.get("status")),
            status_ms: v.get("status_ms").and_then(Value::as_u64),
            turn: v.get("turn").and_then(Value::as_u64).unwrap_or(0),
            labels,
        })
    }

    /// The turn the person has seen: `herdr.seen` when set, else what this board saw, else none.
    fn seen(&self, local: Option<u64>) -> Option<u64> {
        self.labels
            .get("herdr.seen")
            .and_then(|s| s.parse().ok())
            .or(local)
    }

    pub fn state(&self, local_seen: Option<u64>) -> Option<State> {
        let (state, _) = self.status.as_ref()?;
        Some(match state.as_str() {
            "working" => State::Working,
            "blocked" | "error" => State::NeedsYou,
            _ if self.turn > self.seen(local_seen).unwrap_or(0) => State::Done,
            _ => State::Idle,
        })
    }

    /// Herdr's rule: `herdr.pinned` present with any nonempty value (`0` and `false` included).
    pub fn pinned(&self) -> bool {
        self.labels
            .get("herdr.pinned")
            .is_some_and(|v| !v.is_empty())
    }

    /// A mux-agents member: `mux.managed=1` with a `mux.id`. Its team and name, for the row.
    pub fn managed(&self) -> Option<(&str, &str)> {
        let id = self.labels.get("mux.id")?;
        (self.labels.get("mux.managed").map(String::as_str) == Some("1") && !id.is_empty()).then(
            || {
                (
                    self.labels.get("mux.team").map_or("", String::as_str),
                    self.labels.get("mux.name").map_or("", String::as_str),
                )
            },
        )
    }

    pub fn app(&self) -> &str {
        self.status.as_ref().map_or("", |(_, app)| app.as_str())
    }
}

fn status_of(v: Option<&Value>) -> Option<(String, String)> {
    let v = v?;
    let state = v.get("state").and_then(Value::as_str)?;
    let app = v.get("app").and_then(Value::as_str).unwrap_or("");
    Some((state.to_string(), app.to_string()))
}

/// What one line of the feed did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Applied, or a line the board does not use (a heartbeat in order, a foreground change).
    Applied,
    /// An event already applied (`seq` at or below the current one): dropped.
    Stale,
    /// The model cannot follow from here: resubscribe and rebuild from a new snapshot.
    Resubscribe(&'static str),
}

/// The folded feed.
#[derive(Debug, Clone, Default)]
pub struct Model {
    seq: Option<u64>,
    terminals: BTreeMap<String, Terminal>,
    /// Turns the person saw on this board (they returned from that row), for rows with no `herdr.seen`.
    local_seen: BTreeMap<String, u64>,
    /// Rows that entered "needs you" since the last `take_alerts`.
    alerts: Vec<String>,
}

impl Model {
    /// Whether a snapshot has been applied since the last reset.
    pub fn live(&self) -> bool {
        self.seq.is_some()
    }

    /// Forgets where the feed was (a resubscribe): only a snapshot is taken next, which replaces the rows. Until then
    /// the rows stay, for the board to show greyed; what the person saw stays too.
    pub fn reset(&mut self) {
        // Alerts already seen stay until drawn: a feed lost before the next frame still rings.
        self.seq = None;
    }

    /// One line of `hc events --json`.
    pub fn apply_line(&mut self, line: &str, now_ms: u64) -> Step {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            return Step::Resubscribe("an unreadable line");
        };
        if let Some(rows) = v.get("terminals").and_then(Value::as_array) {
            return self.snapshot(&v, rows);
        }
        let method = v.get("method").and_then(Value::as_str).unwrap_or("");
        let params = v.get("params").cloned().unwrap_or(Value::Null);
        if method == "missed" || params.get("type").and_then(Value::as_str) == Some("missed") {
            return Step::Resubscribe("missed");
        }
        let Some(current) = self.seq else {
            return Step::Resubscribe("an event before the snapshot");
        };
        let Some(seq) = params.get("seq").and_then(Value::as_u64) else {
            return Step::Applied;
        };
        if method == "heartbeat" {
            // A heartbeat names the current seq: anything newer was lost.
            return if seq > current {
                Step::Resubscribe("a gap in the feed")
            } else {
                Step::Applied
            };
        }
        if seq <= current {
            return Step::Stale;
        }
        if seq > current + 1 {
            return Step::Resubscribe("a gap in the feed");
        }
        self.seq = Some(seq);
        // An event of no terminal (a document's `doc`) keeps the order and changes no row.
        if let Some(address) = params.get("terminal").and_then(Value::as_str) {
            let kind = params.get("type").and_then(Value::as_str).unwrap_or("");
            let data = params.get("data").cloned().unwrap_or(Value::Null);
            self.event(address, kind, &data, now_ms);
        }
        Step::Applied
    }

    fn snapshot(&mut self, v: &Value, rows: &[Value]) -> Step {
        let Some(seq) = v.get("seq").and_then(Value::as_u64) else {
            return Step::Resubscribe("a snapshot without seq");
        };
        self.terminals = rows
            .iter()
            .filter_map(Terminal::from_json)
            .map(|t| (t.address.clone(), t))
            .collect();
        self.seq = Some(seq);
        // A snapshot tells what is, not what happened: nothing in it alerts (alerts from events before it stay).
        Step::Applied
    }

    fn event(&mut self, address: &str, kind: &str, data: &Value, now_ms: u64) {
        let before = self.state_of(address);
        match kind {
            "finished" | "removed" => {
                self.terminals.remove(address);
            }
            // `created`, `restarted` and any event that carries the whole record: the row as it now is (a
            // restarted terminal comes back after its `finished`).
            _ if data.get("address").is_some() => {
                self.terminals.remove(address);
                if let Some(t) = Terminal::from_json(data) {
                    self.terminals.insert(t.address.clone(), t);
                }
            }
            "status" => {
                if let Some(t) = self.terminals.get_mut(address) {
                    let status = status_of(data.get("status"));
                    // As hc: the time moves only when the state word does, not on progress within it.
                    let word = |s: &Option<(String, String)>| s.as_ref().map(|(w, _)| w.clone());
                    if word(&status) != word(&t.status) {
                        t.status_ms = Some(now_ms);
                    }
                    t.status = status;
                }
            }
            "turn" => {
                if let Some(t) = self.terminals.get_mut(address)
                    && let Some(turn) = data.get("turn").and_then(Value::as_u64)
                {
                    t.turn = turn;
                }
            }
            "labels" | "label" => {
                if let Some(t) = self.terminals.get_mut(address)
                    && let Some(labels) = data.get("labels").and_then(Value::as_object)
                {
                    t.labels = labels
                        .iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect();
                }
            }
            _ => {}
        }
        if before != Some(State::NeedsYou) && self.state_of(address) == Some(State::NeedsYou) {
            self.alerts.push(address.to_string());
        }
    }

    fn state_of(&self, address: &str) -> Option<State> {
        let t = self.terminals.get(address)?;
        t.state(self.local_seen.get(address).copied())
    }

    /// The person returned from `address`: its current turn counts as seen on this board.
    pub fn mark_seen(&mut self, address: &str) {
        if let Some(t) = self.terminals.get(address) {
            self.local_seen.insert(address.to_string(), t.turn);
        }
    }

    /// What this board saw, to carry across a takeover.
    pub fn seen_list(&self) -> Vec<(String, u64)> {
        self.local_seen
            .iter()
            .map(|(a, t)| (a.clone(), *t))
            .collect()
    }

    /// What the last board saw, on the same core.
    pub fn seed_seen(&mut self, seen: &[(String, u64)]) {
        for (a, t) in seen {
            self.local_seen.insert(a.clone(), *t);
        }
    }

    /// The core changed: the turns this board saw were another core's terminals.
    pub fn forget_seen(&mut self) {
        self.local_seen.clear();
    }

    /// Rows that entered "needs you" since the last call, each once.
    pub fn take_alerts(&mut self) -> Vec<String> {
        std::mem::take(&mut self.alerts)
    }

    /// The listed rows in the board's order: pinned first, then by state, then the newest status first.
    pub fn rows(&self) -> Vec<(State, &Terminal)> {
        let mut rows: Vec<(State, &Terminal)> = self
            .terminals
            .values()
            .filter_map(|t| {
                t.state(self.local_seen.get(&t.address).copied())
                    .map(|s| (s, t))
            })
            .collect();
        rows.sort_by(|(sa, a), (sb, b)| {
            b.pinned()
                .cmp(&a.pinned())
                .then(sa.cmp(sb))
                .then(b.status_ms.cmp(&a.status_ms))
                .then(a.address.cmp(&b.address))
        });
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn term(address: &str, status: Option<&str>, turn: u64, labels: Value) -> Value {
        json!({"address": address, "name": format!("n-{address}"), "cwd": "/tmp/demo/x", "state": "live",
            "status": status.map(|s| json!({"app": "claude", "state": s})), "status_ms": 1000, "turn": turn,
            "labels": labels})
    }

    fn snap(seq: u64, rows: Vec<Value>) -> String {
        json!({"channel": null, "seq": seq, "terminals": rows}).to_string()
    }

    fn ev(seq: u64, address: &str, kind: &str, data: Value) -> String {
        json!({"jsonrpc": "2.0", "method": "event",
            "params": {"seq": seq, "terminal": address, "type": kind, "data": data}})
        .to_string()
    }

    fn doc(seq: u64) -> String {
        json!({"jsonrpc": "2.0", "method": "event", "params": {"seq": seq, "type": "doc", "data": {"name": "x"}}})
            .to_string()
    }

    fn heartbeat(seq: u64) -> String {
        json!({"jsonrpc": "2.0", "method": "heartbeat", "params": {"seq": seq}}).to_string()
    }

    fn states(m: &Model) -> Vec<(String, &'static str)> {
        m.rows()
            .into_iter()
            .map(|(s, t)| (t.address.clone(), s.word()))
            .collect()
    }

    #[test]
    fn the_state_table_follows_herdr() {
        let cases = [
            (Some("working"), 3, json!({}), Some(State::Working)),
            (Some("blocked"), 0, json!({}), Some(State::NeedsYou)),
            (Some("error"), 0, json!({}), Some(State::NeedsYou)),
            (Some("idle"), 2, json!({}), Some(State::Done)),
            (
                Some("done"),
                2,
                json!({"herdr.seen": "1"}),
                Some(State::Done),
            ),
            (
                Some("done"),
                2,
                json!({"herdr.seen": "2"}),
                Some(State::Idle),
            ),
            (Some("idle"), 0, json!({}), Some(State::Idle)),
            (None, 5, json!({}), None),
        ];
        for (status, turn, labels, want) in cases {
            let t = Terminal::from_json(&term("t1", status, turn, labels.clone())).unwrap();
            assert_eq!(t.state(None), want, "{status:?} {turn} {labels}");
        }
        // The board's own seen counts only where the label is missing.
        let t = Terminal::from_json(&term("t1", Some("idle"), 2, json!({}))).unwrap();
        assert_eq!(t.state(Some(2)), Some(State::Idle));
        let t =
            Terminal::from_json(&term("t1", Some("idle"), 3, json!({"herdr.seen": "2"}))).unwrap();
        assert_eq!(t.state(Some(5)), Some(State::Done));
    }

    #[test]
    fn rows_are_pinned_first_then_by_state_and_statusless_and_finished_are_not_listed() {
        let mut m = Model::default();
        let mut finished = term("t6", Some("blocked"), 0, json!({}));
        finished["state"] = json!("finished");
        m.apply_line(
            &snap(
                0,
                vec![
                    term("t1", Some("idle"), 0, json!({})),
                    term("t2", Some("working"), 0, json!({})),
                    term("t3", Some("idle"), 1, json!({})),
                    term("t4", Some("blocked"), 0, json!({})),
                    term("t5", None, 0, json!({})),
                    finished,
                    term("t7", Some("idle"), 0, json!({"herdr.pinned": "false"})),
                ],
            ),
            0,
        );
        assert_eq!(
            states(&m),
            [
                ("t7".into(), "idle"),
                ("t4".into(), "needs you"),
                ("t3".into(), "done"),
                ("t2".into(), "working"),
                ("t1".into(), "idle"),
            ]
        );
    }

    #[test]
    fn events_apply_in_seq_order_and_a_stale_one_is_dropped() {
        let mut m = Model::default();
        assert_eq!(m.apply_line(&snap(4, vec![]), 0), Step::Applied);
        let created = term("t1", None, 0, json!({}));
        assert_eq!(
            m.apply_line(&ev(5, "t1", "created", created), 0),
            Step::Applied
        );
        assert!(m.rows().is_empty(), "no status yet: not an agent");
        let status = json!({"records": {}, "reported": true, "status": {"app": "claude", "state": "working"}});
        assert_eq!(
            m.apply_line(&ev(6, "t1", "status", status.clone()), 10),
            Step::Applied
        );
        assert_eq!(states(&m), [("t1".into(), "working")]);
        // A replay of an applied event changes nothing.
        let blocked = json!({"status": {"app": "claude", "state": "blocked"}});
        assert_eq!(
            m.apply_line(&ev(6, "t1", "status", blocked), 20),
            Step::Stale
        );
        assert_eq!(states(&m), [("t1".into(), "working")]);
        assert_eq!(m.apply_line(&heartbeat(6), 30), Step::Applied);
        assert_eq!(
            m.apply_line(&ev(7, "t1", "finished", json!({})), 40),
            Step::Applied
        );
        assert!(m.rows().is_empty());
    }

    #[test]
    fn a_gap_missed_an_unreadable_line_or_an_event_before_the_snapshot_resubscribes() {
        let mut m = Model::default();
        assert!(matches!(
            m.apply_line(&ev(1, "t1", "turn", json!({"turn": 1})), 0),
            Step::Resubscribe(_)
        ));
        m.apply_line(&snap(3, vec![]), 0);
        assert!(matches!(
            m.apply_line(&ev(5, "t1", "turn", json!({})), 0),
            Step::Resubscribe(_)
        ));
        assert!(matches!(
            m.apply_line(&heartbeat(4), 0),
            Step::Resubscribe(_)
        ));
        assert!(matches!(
            m.apply_line(
                &json!({"jsonrpc": "2.0", "method": "missed", "params": {}}).to_string(),
                0
            ),
            Step::Resubscribe(_)
        ));
        assert!(matches!(m.apply_line("{not json", 0), Step::Resubscribe(_)));
    }

    #[test]
    fn entering_needs_you_alerts_once_and_a_snapshot_never_alerts() {
        let mut m = Model::default();
        m.apply_line(
            &snap(
                0,
                vec![
                    term("t1", Some("blocked"), 0, json!({})),
                    term("t2", Some("working"), 0, json!({})),
                ],
            ),
            0,
        );
        assert!(
            m.take_alerts().is_empty(),
            "a snapshot tells what is, not what happened"
        );
        let blocked = json!({"status": {"app": "claude", "state": "blocked"}});
        m.apply_line(&ev(1, "t2", "status", blocked.clone()), 0);
        m.apply_line(
            &ev(2, "t2", "turn", json!({"state": "blocked", "turn": 1})),
            0,
        );
        assert_eq!(m.take_alerts(), ["t2"]);
        m.apply_line(&ev(3, "t2", "status", blocked), 0);
        assert!(m.take_alerts().is_empty(), "already needs you");
        // A rebuild after a resubscribe: the row that needs you does not alert again.
        m.reset();
        m.apply_line(
            &snap(
                9,
                vec![
                    term("t1", Some("idle"), 0, json!({})),
                    term("t2", Some("blocked"), 1, json!({})),
                ],
            ),
            0,
        );
        assert!(m.take_alerts().is_empty());
        // An alert seen just before the feed is lost still rings once.
        m.apply_line(
            &ev(
                10,
                "t1",
                "status",
                json!({"status": {"app": "claude", "state": "working"}}),
            ),
            0,
        );
        m.apply_line(
            &ev(
                11,
                "t1",
                "status",
                json!({"status": {"app": "claude", "state": "blocked"}}),
            ),
            0,
        );
        m.reset();
        m.apply_line(
            &snap(20, vec![term("t1", Some("blocked"), 0, json!({}))]),
            0,
        );
        assert_eq!(m.take_alerts(), ["t1"]);
    }

    #[test]
    fn a_row_the_person_returned_from_is_seen_on_this_board() {
        let mut m = Model::default();
        m.apply_line(&snap(0, vec![term("t1", Some("idle"), 2, json!({}))]), 0);
        assert_eq!(states(&m), [("t1".into(), "done")]);
        m.mark_seen("t1");
        assert_eq!(states(&m), [("t1".into(), "idle")]);
        m.apply_line(&ev(1, "t1", "turn", json!({"turn": 3})), 0);
        assert_eq!(
            states(&m),
            [("t1".into(), "done")],
            "a newer turn is done again"
        );
        // Seen survives a rebuild.
        m.reset();
        m.apply_line(&snap(5, vec![term("t1", Some("idle"), 3, json!({}))]), 0);
        assert_eq!(states(&m), [("t1".into(), "done")]);
        m.mark_seen("t1");
        m.reset();
        m.apply_line(&snap(6, vec![term("t1", Some("idle"), 3, json!({}))]), 0);
        assert_eq!(states(&m), [("t1".into(), "idle")]);
    }

    #[test]
    fn a_terminals_restart_brings_its_row_back_and_a_doc_event_keeps_the_order() {
        let mut m = Model::default();
        m.apply_line(&snap(0, vec![term("t1", Some("working"), 0, json!({}))]), 0);
        m.apply_line(
            &ev(
                1,
                "t1",
                "finished",
                json!({"exit_code": null, "reason": "lost"}),
            ),
            0,
        );
        assert!(m.rows().is_empty());
        // hc's `restarted` carries the whole record, its status cleared; then a status.
        m.apply_line(&ev(2, "t1", "restarted", term("t1", None, 0, json!({}))), 0);
        m.apply_line(
            &ev(
                3,
                "t1",
                "status",
                json!({"status": {"app": "claude", "state": "blocked"}}),
            ),
            0,
        );
        assert_eq!(states(&m), [("t1".into(), "needs you")]);
        // A document event is in the order, of no terminal: applied, not a gap.
        assert_eq!(m.apply_line(&doc(4), 0), Step::Applied);
        assert_eq!(
            m.apply_line(&ev(5, "t1", "turn", json!({"turn": 1})), 0),
            Step::Applied
        );
        // The labels event carries the whole set.
        m.apply_line(
            &ev(6, "t1", "labels", json!({"labels": {"herdr.pinned": "0"}})),
            0,
        );
        assert!(
            m.rows()[0].1.pinned(),
            "any nonempty herdr.pinned is pinned, as in Herdr"
        );
        m.apply_line(&ev(7, "t1", "labels", json!({"labels": {}})), 0);
        assert!(!m.rows()[0].1.pinned());
    }

    #[test]
    fn the_age_moves_only_with_the_state_word() {
        let mut m = Model::default();
        m.apply_line(&snap(0, vec![term("t1", Some("idle"), 0, json!({}))]), 0);
        m.apply_line(
            &ev(
                1,
                "t1",
                "status",
                json!({"status": {"app": "claude", "state": "working"}}),
            ),
            5_000,
        );
        m.apply_line(
            &ev(
                2,
                "t1",
                "status",
                json!({"status": {"app": "claude", "state": "working", "progress": 40}}),
            ),
            90_000,
        );
        assert_eq!(
            m.rows()[0].1.status_ms,
            Some(5_000),
            "progress within working is no new state"
        );
        m.apply_line(
            &ev(
                3,
                "t1",
                "status",
                json!({"status": {"app": "claude", "state": "blocked"}}),
            ),
            99_000,
        );
        assert_eq!(m.rows()[0].1.status_ms, Some(99_000));
    }

    #[test]
    fn a_changed_core_forgets_what_was_seen() {
        let mut m = Model::default();
        m.apply_line(&snap(0, vec![term("t1", Some("idle"), 2, json!({}))]), 0);
        m.mark_seen("t1");
        assert_eq!(states(&m), [("t1".into(), "idle")]);
        m.forget_seen();
        assert_eq!(states(&m), [("t1".into(), "done")]);
    }

    #[test]
    fn a_managed_member_shows_its_team_and_name() {
        let labels = json!({"mux.managed": "1", "mux.id": "aaaaaaaaaaaa", "mux.team": "k:$3", "mux.name": "w1"});
        let t = Terminal::from_json(&term("t1", Some("working"), 0, labels)).unwrap();
        assert_eq!(t.managed(), Some(("k:$3", "w1")));
        let kept =
            Terminal::from_json(&term("t2", Some("idle"), 0, json!({"mux.kept": "k:$3"}))).unwrap();
        assert_eq!(kept.managed(), None, "an old kept shell is plain");
    }
}
