//! The keeper's driver (R11 keeper): one pass of the loop over a `Host` that carries every side effect (the clock,
//! the goals record, the raw core calls). `run` repeats passes until `next` says to end. The real host wires the raw
//! client and team_state; the tests drive a scripted one, so the loop is proven without a core.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::goals::Goals;
use crate::goals::keeper_spec::{
    GRACE_MS, Next, Received, Seen, Sent, may_send, next, send_request, sent,
};
use crate::goals::nudge::Period;
use crate::goals::run::{Keeper, Kind, Send};

/// The record as the keeper reads it: the goals, each goal's member identity, and what each agent last received
/// and was last nudged for.
#[derive(Debug, Clone, Default)]
pub struct View {
    pub goals: Goals,
    pub members: BTreeMap<String, (String, String, String)>,
    pub received: BTreeMap<String, Received>,
    pub nudged: BTreeMap<String, Period>,
}

/// Everything the keeper does outside its own memory.
pub trait Host {
    fn now_ms(&mut self) -> u64;
    /// The record, read under the goals lock; None when it cannot be read (the keeper then waits).
    fn read(&mut self) -> Option<View>;
    /// The record read again under the goals lock, right after a send returned: a change made while hc held the send
    /// is seen here, and its replacement goes in the same pass.
    fn read_locked(&mut self) -> Option<View> {
        self.read()
    }
    /// A raw `hello`: the core id, or None when the core does not answer.
    fn hello(&mut self) -> Option<String>;
    /// The terminals hc reports now (`terminal.list`), or None when the core does not answer.
    fn terminals(&mut self) -> Option<Vec<Value>>;
    /// The events since the last call (each an `event` notification's params), without waiting past `wait_ms`.
    fn events(&mut self, wait_ms: u64) -> Option<Vec<Value>>;
    /// A fresh snapshot of the terminals when the subscription was opened again since the last call (it replaces
    /// every fact the keeper holds); None otherwise.
    fn snapshot(&mut self) -> Option<Vec<Value>> {
        None
    }
    /// Under the goals lock: re-reads the record and calls `f` with it; `f` says whether to send. Then sends
    /// `request` when `f` agreed, and answers hc's reply.
    fn send_checked(
        &mut self,
        check: &mut dyn FnMut(&View) -> bool,
        request: &Value,
    ) -> Option<Value>;
    /// Records what one agent received, or the period it was nudged for, under the goals lock.
    fn received(&mut self, address: &str, got: Received);
    fn nudged(&mut self, address: &str, period: Period);
    /// Waits `ms` (the core gave no events to wait on: it is down).
    fn sleep_ms(&mut self, ms: u64);
}

/// How long the keeper waits for events between passes.
pub const PASS_MS: u64 = 1_000;
/// How long a send that came back `Retry` waits before it is tried again.
pub const RETRY_MS: u64 = 30_000;
/// The most replacements one agent gets in one pass, one after another: a goal changed while its send was held is
/// followed at once; one that keeps changing waits for the next pass.
pub const FOLLOW: usize = 4;

/// The keeper's memory across passes.
pub struct Driver {
    pub core_id: String,
    pub keeper: Keeper,
    pub idle_ms: u64,
    request_id: u64,
    down_since: Option<u64>,
    retry_at: BTreeMap<String, u64>,
    /// Events read while waiting between passes, for the next pass.
    pending: Vec<Value>,
    /// The turn each address's last send went in at, for a settled clear.
    last_turn: BTreeMap<String, u64>,
}

impl Driver {
    pub fn new(core_id: &str, idle_ms: u64) -> Driver {
        Driver {
            core_id: core_id.to_string(),
            keeper: Keeper::default(),
            idle_ms,
            request_id: 0,
            down_since: None,
            retry_at: BTreeMap::new(),
            pending: Vec::new(),
            last_turn: BTreeMap::new(),
        }
    }

    /// One pass: the core checked, the facts refreshed, every due send made. What to do next.
    pub fn pass(&mut self, host: &mut dyn Host) -> Next {
        let now = host.now_ms();
        let hello = host.hello();
        let down_ms = match (&hello, self.down_since) {
            (Some(_), _) => {
                self.down_since = None;
                0
            }
            (None, Some(since)) => now.saturating_sub(since),
            (None, None) => {
                self.down_since = Some(now);
                0
            }
        };
        let view = host.read();
        let goals_left = view
            .as_ref()
            .is_none_or(|v| !v.goals.is_empty() || v.received.values().any(|r| r.goal.is_some()));
        let verdict = next(
            goals_left,
            &self.core_id,
            &Seen {
                hello_id: hello.as_deref(),
                down_ms,
            },
        );
        if verdict != Next::Run || hello.is_none() {
            return verdict;
        }
        let Some(view) = view else {
            return Next::Run;
        };
        // Facts: a fresh snapshot after a resubscribe (or a first list), then the events in between, in order: those
        // read while waiting, then any since.
        if let Some(list) = host.snapshot() {
            self.keeper.snapshot(&list);
        } else if self.keeper.facts.is_empty()
            && let Some(list) = host.terminals()
        {
            self.keeper.snapshot(&list);
        }
        let mut events = std::mem::take(&mut self.pending);
        events.extend(host.events(0).unwrap_or_default());
        for e in &events {
            self.keeper.event(e, now);
        }
        let due = self.keeper.due(
            &view.goals,
            &view.members,
            &view.received,
            &view.nudged,
            now,
            self.idle_ms,
        );
        for send in due {
            if self.retry_at.get(&send.address).is_some_and(|at| now < *at) {
                continue;
            }
            // A delivery received: the record is read again under the goals lock, and a replacement owed to the same
            // agent (its goal changed while hc held the send) goes right after it, so an older goal is never the
            // last word for longer than one send.
            let mut next = Some(send);
            for _ in 0..FOLLOW {
                let Some(send) = next.take() else { break };
                let delivered = self.make(host, &send, now);
                if !delivered || !matches!(send.kind, Kind::Deliver(_)) {
                    break;
                }
                next = host.read_locked().and_then(|v| {
                    self.keeper
                        .due(
                            &v.goals,
                            &v.members,
                            &v.received,
                            &v.nudged,
                            now,
                            self.idle_ms,
                        )
                        .into_iter()
                        .find(|f| {
                            f.address == send.address
                                && matches!(f.kind, Kind::Deliver(_) | Kind::Settle)
                        })
                });
            }
        }
        Next::Run
    }

    /// Makes one send; whether it was received (a settled clear counts as given).
    fn make(&mut self, host: &mut dyn Host, send: &Send, now: u64) -> bool {
        if send.kind == Kind::Settle {
            // Nothing to send: the clear is recorded as given, at the turn it last received.
            let turn = self
                .last_turn
                .get(&send.address)
                .copied()
                .unwrap_or_default();
            host.received(&send.address, Received { goal: None, turn });
            return true;
        }
        self.request_id += 1;
        let nudge = matches!(send.kind, Kind::Nudge(_));
        let request = send_request(self.request_id, &send.terminal, &send.text, nudge);
        let core = self.core_id.clone();
        let address = send.address.clone();
        let kind = send.kind.clone();
        let mut check = |v: &View| {
            // The record still names this core, and the change is still owed (a later set or clear may have moved it).
            if !may_send(&v.goals.core_id, &core, Some(&core)) {
                return false;
            }
            match &kind {
                Kind::Deliver(want) => {
                    let now_want = v
                        .goals
                        .agents
                        .get(&address)
                        .or(v.goals.session.as_ref())
                        .map(|g| crate::goals::keeper_spec::goal_hash(&g.text));
                    &now_want == want
                }
                Kind::Nudge(p) => v.nudged.get(&address) != Some(p),
                Kind::Settle => false,
            }
        };
        let reply = host.send_checked(&mut check, &request);
        match reply.as_ref().map(sent) {
            Some(Sent::Received(turn)) => {
                self.retry_at.remove(&send.address);
                self.last_turn.insert(send.address.clone(), turn);
                match &send.kind {
                    Kind::Deliver(goal) => host.received(
                        &send.address,
                        Received {
                            goal: goal.clone(),
                            turn,
                        },
                    ),
                    Kind::Nudge(p) => host.nudged(&send.address, *p),
                    Kind::Settle => {}
                }
                true
            }
            _ => {
                self.retry_at.insert(send.address.clone(), now + RETRY_MS);
                false
            }
        }
    }

    /// Passes until the keeper ends; the reason.
    pub fn run(&mut self, host: &mut dyn Host) -> &'static str {
        loop {
            if let Next::End(why) = self.pass(host) {
                return why;
            }
            // What arrives while waiting is kept for the next pass, never dropped. A core that does not answer gives
            // nothing to wait on: the pass is waited out, so the core is asked about once a pass, never in a spin.
            match host.events(PASS_MS) {
                Some(waited) => self.pending.extend(waited),
                None => host.sleep_ms(PASS_MS),
            }
        }
    }
}

/// How long the keeper may go without its core before it ends (re-exported for the process).
pub const GRACE: u64 = GRACE_MS;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goals::keeper_spec::goal_hash;
    use serde_json::json;

    const CORE: &str = "aaaa1111bbbb2222";

    /// A scripted host: a record, a core that answers or not, terminals, and a log of every send.
    struct Script {
        now: u64,
        view: Option<View>,
        hello: Option<String>,
        terminals: Vec<Value>,
        events: Vec<Value>,
        replies: Vec<Value>,
        sent: Vec<Value>,
        /// The record as `send_checked` re-reads it (None: the same as `view`).
        under_lock: Option<View>,
        /// Events that arrive while the loop waits between passes (`events` with a wait).
        waited: Vec<Value>,
        /// After a send is received, the goals are cleared from the record (so `run` ends).
        clear_after_send: bool,
        waits: u32,
        hellos: u32,
        /// The record a send's wait ends with: the send is held until the record has changed to this (a goal replaced
        /// while hc held the send for a draft).
        changed_during_send: Option<Goals>,
        /// Every `received` the driver recorded, in order.
        received_log: Vec<(String, Received)>,
    }

    impl Script {
        fn new(goals: Goals) -> Script {
            Script {
                now: 1_000,
                view: Some(View {
                    goals,
                    ..View::default()
                }),
                hello: Some(CORE.into()),
                terminals: vec![json!({"address": "t1", "state": "live",
                    "labels": {"mux.managed": "1", "mux.team": "k:$3", "mux.id": "w1", "mux.gen": "1"},
                    "foreground": {"name": "claude"}, "status": {"state": "working"}, "status_ms": 0, "turn": 1})],
                events: vec![],
                replies: vec![],
                sent: vec![],
                under_lock: None,
                waited: vec![],
                clear_after_send: false,
                waits: 0,
                hellos: 0,
                changed_during_send: None,
                received_log: vec![],
            }
        }
    }

    impl Host for Script {
        fn now_ms(&mut self) -> u64 {
            self.now
        }
        fn read(&mut self) -> Option<View> {
            self.view.clone()
        }
        fn hello(&mut self) -> Option<String> {
            self.hellos += 1;
            assert!(
                self.hellos < 1_000,
                "the loop spins: {} hellos",
                self.hellos
            );
            self.hello.clone()
        }
        fn terminals(&mut self) -> Option<Vec<Value>> {
            Some(self.terminals.clone())
        }
        fn events(&mut self, wait_ms: u64) -> Option<Vec<Value>> {
            // A core that does not answer has no events, at once (as the link answers a refused connect).
            self.hello.as_ref()?;
            if wait_ms > 0 {
                self.now += wait_ms;
                self.waits += 1;
                // A bound for `run` in a test: after 20 waits the core stops answering, so the keeper ends by its
                // grace instead of hanging the test.
                if self.waits > 20 {
                    self.hello = None;
                    self.now += GRACE;
                }
                return Some(std::mem::take(&mut self.waited));
            }
            Some(std::mem::take(&mut self.events))
        }
        fn send_checked(
            &mut self,
            check: &mut dyn FnMut(&View) -> bool,
            request: &Value,
        ) -> Option<Value> {
            let v = self.under_lock.clone().or(self.view.clone())?;
            if !check(&v) {
                return None;
            }
            self.sent.push(request.clone());
            if let (Some(changed), Some(v)) = (self.changed_during_send.take(), &mut self.view) {
                v.goals = changed;
            }
            Some(if self.replies.is_empty() {
                json!({"jsonrpc": "2.0", "id": request["id"], "result": {"turn": 2}})
            } else {
                self.replies.remove(0)
            })
        }
        fn received(&mut self, address: &str, got: Received) {
            self.received_log.push((address.into(), got.clone()));
            if let Some(v) = &mut self.view {
                v.received.insert(address.into(), got);
                if self.clear_after_send {
                    v.goals = Goals::new(CORE);
                }
            }
        }
        fn nudged(&mut self, address: &str, period: Period) {
            if let Some(v) = &mut self.view {
                v.nudged.insert(address.into(), period);
            }
        }
        fn sleep_ms(&mut self, ms: u64) {
            self.now += ms;
        }
    }

    fn with_goal(text: &str) -> Goals {
        let mut g = Goals::new(CORE);
        g.set(Some("t1"), text, 1).unwrap();
        g
    }

    // The events read while the loop waits between passes are kept: a client that starts during the wait (its
    // `created` and `foreground` events) gets its goal on the next pass.
    #[test]
    fn events_read_while_waiting_are_kept() {
        let mut host = Script::new(with_goal("ship it"));
        host.terminals = vec![];
        host.waited = vec![
            json!({"seq": 2, "terminal": "t1", "type": "created", "data": {"address": "t1", "state": "live",
                "labels": {"mux.managed": "1"}, "foreground": {"name": "claude"}}}),
        ];
        let mut d = Driver::new(CORE, crate::goals::nudge::IDLE_MS);
        // Ends once the goal is received and then cleared from the record.
        host.clear_after_send = true;
        let why = d.run(&mut host);
        assert_eq!(why, "no goals remain");
        assert_eq!(host.sent.len(), 2, "{:?}", host.sent);
        assert_eq!(host.sent[0]["params"]["text"], "/goal ship it");
    }

    // A status event as hc sends it (measured, hc 0.1.22): `data.status.state`, no time of its own; the keeper takes
    // the time it read it as the idle period's start.
    #[test]
    fn a_status_event_as_hc_sends_it_starts_an_idle_period() {
        let mut host = Script::new(with_goal("ship it"));
        let mut d = Driver::new(CORE, 1_000);
        d.pass(&mut host);
        assert_eq!(host.sent.len(), 1, "delivered");
        host.events = vec![json!({"seq": 3, "terminal": "t1", "type": "status",
            "data": {"records": {}, "reported": true, "status": {"app": "claude", "state": "idle"}}})];
        host.now += 10;
        d.pass(&mut host);
        assert_eq!(host.sent.len(), 1, "idle only just now");
        host.now += 1_000;
        d.pass(&mut host);
        assert_eq!(host.sent.len(), 2, "one nudge after the idle time");
        assert_eq!(host.sent[1]["params"]["if"], "idle");
        host.now += 5_000;
        d.pass(&mut host);
        assert_eq!(host.sent.len(), 2, "one per idle period");
    }

    // A clear that cannot be given (Copilot has no goal to clear; an agent whose terminal is gone) is recorded as
    // done without a send, so the keeper still ends once the record is empty.
    #[test]
    fn a_clear_no_client_can_take_is_recorded_and_the_keeper_ends() {
        for gone in [false, true] {
            let mut host = Script::new(with_goal("a"));
            host.terminals[0]["foreground"]["name"] = "copilot".into();
            let mut d = Driver::new(CORE, crate::goals::nudge::IDLE_MS);
            d.pass(&mut host);
            assert_eq!(host.sent.len(), 1, "the goal as a message");
            host.view.as_mut().unwrap().goals = Goals::new(CORE);
            if gone {
                host.events =
                    vec![json!({"seq": 9, "terminal": "t1", "type": "finished", "data": {}})];
            }
            assert_eq!(d.pass(&mut host), Next::Run);
            assert_eq!(
                host.sent.len(),
                1,
                "nothing to send for the clear (gone: {gone})"
            );
            assert!(
                matches!(d.pass(&mut host), Next::End(_)),
                "the keeper ends (gone: {gone})"
            );
        }
    }

    // With its core down, the loop still waits a pass between looks (the link answers at once), and ends after the
    // grace, having asked the core about once a pass.
    #[test]
    fn a_down_core_is_asked_once_a_pass_and_the_keeper_ends_after_the_grace() {
        let mut host = Script::new(with_goal("a"));
        host.hello = None;
        let mut d = Driver::new(CORE, crate::goals::nudge::IDLE_MS);
        let started = host.now;
        assert_eq!(d.run(&mut host), "the core is gone");
        assert!(host.now - started >= GRACE, "ended before the grace");
        assert!(
            host.hellos as u64 <= GRACE / PASS_MS + 2,
            "{} hellos",
            host.hellos
        );
        assert!(host.sent.is_empty());
    }

    // A goal replaced while its send is held (hc waits for a person's draft): once the send returns, the record is read
    // again under the goals lock and the replacement goes in the same pass, right after, in order. Each version is
    // recorded as received only once it was actually sent, so the older goal is never the last word.
    #[test]
    fn a_goal_replaced_during_a_held_send_is_followed_by_its_replacement_in_the_same_pass() {
        let mut host = Script::new(with_goal("old"));
        host.changed_during_send = Some(with_goal("new"));
        let mut d = Driver::new(CORE, crate::goals::nudge::IDLE_MS);
        assert_eq!(d.pass(&mut host), Next::Run);
        let texts: Vec<_> = host
            .sent
            .iter()
            .map(|r| r["params"]["text"].clone())
            .collect();
        assert_eq!(
            texts,
            ["/goal old", "/goal new"],
            "the replacement right after"
        );
        assert_eq!(
            host.received_log
                .iter()
                .map(|(_, r)| r.goal.clone())
                .collect::<Vec<_>>(),
            [Some(goal_hash("old")), Some(goal_hash("new"))],
            "each version recorded once sent"
        );
        assert_eq!(
            host.view.as_ref().unwrap().received["t1"].goal,
            Some(goal_hash("new"))
        );
        d.pass(&mut host);
        assert_eq!(host.sent.len(), 2, "nothing sent again");
    }

    #[test]
    fn a_goal_is_delivered_once_and_recorded_as_received() {
        let mut host = Script::new(with_goal("ship it"));
        let mut d = Driver::new(CORE, crate::goals::nudge::IDLE_MS);
        assert_eq!(d.pass(&mut host), Next::Run);
        assert_eq!(host.sent.len(), 1);
        assert_eq!(host.sent[0]["params"]["text"], "/goal ship it");
        assert_eq!(
            host.view.as_ref().unwrap().received["t1"].goal,
            Some(goal_hash("ship it"))
        );
        assert_eq!(d.pass(&mut host), Next::Run);
        assert_eq!(host.sent.len(), 1, "not sent again");
    }

    #[test]
    fn a_change_made_since_the_pass_read_is_not_sent_stale() {
        let mut host = Script::new(with_goal("old"));
        host.under_lock = Some(View {
            goals: with_goal("new"),
            ..View::default()
        });
        let mut d = Driver::new(CORE, crate::goals::nudge::IDLE_MS);
        d.pass(&mut host);
        assert!(
            host.sent.is_empty(),
            "the record moved under the lock: nothing stale goes"
        );
    }

    #[test]
    fn a_record_for_another_core_sends_nothing() {
        let mut host = Script::new(with_goal("ship it"));
        host.under_lock = Some(View {
            goals: {
                let mut g = Goals::new("cccc");
                g.set(Some("t1"), "ship it", 1).unwrap();
                g
            },
            ..View::default()
        });
        let mut d = Driver::new(CORE, crate::goals::nudge::IDLE_MS);
        d.pass(&mut host);
        assert!(host.sent.is_empty());
    }

    #[test]
    fn a_held_send_is_retried_later_not_at_once() {
        let mut host = Script::new(with_goal("ship it"));
        host.replies = vec![
            json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": "blocked"}}),
        ];
        let mut d = Driver::new(CORE, crate::goals::nudge::IDLE_MS);
        d.pass(&mut host);
        assert_eq!(host.sent.len(), 1);
        host.now += 1_000;
        d.pass(&mut host);
        assert_eq!(host.sent.len(), 1, "too soon");
        host.now += RETRY_MS;
        d.pass(&mut host);
        assert_eq!(host.sent.len(), 2, "retried");
        assert!(host.view.as_ref().unwrap().received.contains_key("t1"));
    }

    #[test]
    fn it_ends_with_no_goals_and_waits_while_its_core_is_down() {
        let mut host = Script::new(Goals::new(CORE));
        let mut d = Driver::new(CORE, crate::goals::nudge::IDLE_MS);
        assert!(matches!(d.pass(&mut host), Next::End(_)), "no goals");
        let mut host = Script::new(with_goal("a"));
        host.hello = None;
        let mut d = Driver::new(CORE, crate::goals::nudge::IDLE_MS);
        assert_eq!(d.pass(&mut host), Next::Run);
        host.now += GRACE - 1;
        assert_eq!(d.pass(&mut host), Next::Run);
        assert!(host.sent.is_empty(), "nothing sent while the core is down");
        host.now += 1;
        assert!(matches!(d.pass(&mut host), Next::End(_)));
    }

    #[test]
    fn a_cleared_goal_still_owes_its_clear_before_the_keeper_ends() {
        let mut host = Script::new(with_goal("a"));
        let mut d = Driver::new(CORE, crate::goals::nudge::IDLE_MS);
        d.pass(&mut host);
        host.view.as_mut().unwrap().goals = Goals::new(CORE);
        assert_eq!(d.pass(&mut host), Next::Run, "the clear is owed");
        assert_eq!(host.sent.last().unwrap()["params"]["text"], "/goal clear");
        assert!(matches!(d.pass(&mut host), Next::End(_)), "nothing left");
    }

    #[test]
    fn another_core_on_the_endpoint_ends_it_at_once() {
        let mut host = Script::new(with_goal("a"));
        host.hello = Some("ffff".into());
        let mut d = Driver::new(CORE, crate::goals::nudge::IDLE_MS);
        assert!(matches!(d.pass(&mut host), Next::End(w) if w.contains("another core")));
        assert!(host.sent.is_empty());
    }
}
