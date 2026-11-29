//! The board's subscription (spec A decisions 2–4): one supervisor owns it, on its own thread, so the 35 s deadline and
//! every resubscribe run while the owner is attached to an agent. `step` is one turn of that thread, driven by a clock
//! it is given, so the tests replay a feed on a fake clock.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::board::model::{Model, Step};
use crate::spawn::{End, Got};

/// No line (a heartbeat counts) for this long: the feed is lost.
pub const DEADLINE_MS: u64 = 35_000;
/// After a failed start or a lost feed, the next try waits this long.
pub const RETRY_MS: u64 = 1_000;
/// How long one turn waits for a line.
pub const WAIT: Duration = Duration::from_secs(1);

/// Milliseconds, from a clock the supervisor's thread may share.
pub trait Ticks: Send + Sync {
    fn now_ms(&self) -> u64;
    fn sleep(&self, duration: Duration);
}

/// Milliseconds since the epoch (the unit of hc's `status_ms`), read once, then moved by a monotonic clock: a wall
/// clock set back or forward never fakes or hides 35 s of silence.
pub struct WallTicks {
    epoch_ms: u64,
    since: std::time::Instant,
}

impl WallTicks {
    pub fn new() -> WallTicks {
        let epoch_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        WallTicks {
            epoch_ms,
            since: std::time::Instant::now(),
        }
    }
}

impl Default for WallTicks {
    fn default() -> Self {
        WallTicks::new()
    }
}

impl Ticks for WallTicks {
    fn now_ms(&self) -> u64 {
        self.epoch_ms + self.since.elapsed().as_millis() as u64
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// A running subscription.
pub trait Sub: Send {
    fn next(&mut self, wait: Duration) -> Got;
    fn cancel(&mut self);
}

/// Where subscriptions come from: the core, started if needed, and its events.
pub trait Source: Send {
    /// One bounded start, then the status read: the core id.
    fn connect(&mut self) -> Result<String, String>;
    fn subscribe(&mut self) -> Result<Box<dyn Sub>, String>;
}

/// What the board reads, under one lock.
#[derive(Debug, Default)]
pub struct Shared {
    pub model: Model,
    /// A snapshot came on the current subscription and nothing since has lost it.
    pub connected: bool,
    pub core: Option<String>,
    /// The core id changed on a resubscribe: (old, new). Shown until the board takes it.
    pub core_changed: Option<(String, String)>,
    /// Every change of core id seen, in order: the board's reply lists them.
    pub core_changes: Vec<(String, String)>,
    /// Since when the feed is down (from its last line, for silence); none while it is up.
    pub down_since: Option<u64>,
    pub subscriptions: u32,
    /// Why the feed is down, for the header.
    pub reason: Option<String>,
}

impl Shared {
    fn down(&mut self, at: u64, reason: &str) {
        self.connected = false;
        self.reason = Some(reason.to_string());
        self.down_since.get_or_insert(at);
    }

    fn up(&mut self, _at: u64) {
        self.connected = true;
        self.reason = None;
        self.down_since = None;
    }
}

/// What a board carries back from a takeover: the turns it saw by address, and the row it came back from.
type Carried = (Vec<(String, u64)>, Option<String>);

// The lock on a field: the supervisor's other fields stay free under it.
fn lock(shared: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|p| p.into_inner())
}

/// The supervisor: the subscription, its deadline and the retry time.
pub struct Supervisor {
    source: Box<dyn Source>,
    sub: Option<Box<dyn Sub>>,
    deadline: u64,
    last_line: u64,
    retry_at: u64,
    /// The core the last board was on, from a takeover: the previous core until this board knows one.
    carried_core: Option<String>,
    /// What the last board saw and the row it came back from, applied with the first snapshot (same core only).
    carried: Option<Carried>,
    pub shared: Arc<Mutex<Shared>>,
}

impl Supervisor {
    pub fn new(source: Box<dyn Source>) -> Supervisor {
        Supervisor {
            source,
            sub: None,
            deadline: 0,
            last_line: 0,
            retry_at: 0,
            carried_core: None,
            carried: None,
            shared: Arc::new(Mutex::new(Shared::default())),
        }
    }

    /// What a board coming back from a takeover carries: the core it was on, what it saw, the row it came back
    /// from. Seen and back count from the first snapshot, and only when it is from that core; a different core is a
    /// core change.
    pub fn carry(&mut self, core: Option<String>, seen: Vec<(String, u64)>, back: Option<String>) {
        self.carried = core.is_some().then_some((seen, back));
        self.carried_core = core;
    }

    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// One turn: subscribe when there is none and its retry time came, else one wait for a line, then its effect.
    pub fn step(&mut self, ticks: &dyn Ticks) {
        let now = ticks.now_ms();
        let Some(sub) = self.sub.as_mut() else {
            if now < self.retry_at {
                ticks.sleep(Duration::from_millis(self.retry_at - now).min(WAIT));
                return;
            }
            self.start(now, ticks);
            return;
        };
        // Never past the deadline: a feed that goes silent is down at 35 s, not up to a wait later.
        let left = Duration::from_millis(self.deadline.saturating_sub(now).max(1));
        let got = sub.next(left.min(WAIT));
        let now = ticks.now_ms();
        // Past the deadline is lost, whatever came: a line read late (the supervisor was not scheduled) does not
        // make up for the silence before it.
        if now >= self.deadline {
            self.lose(self.last_line, now, "no word from the core for 35 s");
            return;
        }
        match got {
            Got::Line(line) => {
                self.last_line = now;
                self.deadline = now + DEADLINE_MS;
                let step = {
                    let mut s = lock(&self.shared);
                    let was_live = s.model.live();
                    let step = s.model.apply_line(&line, now);
                    // The first snapshot: what the last board saw counts from it, before any later line or key.
                    if step == Step::Applied
                        && !was_live
                        && s.model.live()
                        && let Some((seen, back)) = self.carried.take()
                    {
                        s.model.seed_seen(&seen);
                        if let Some(back) = &back {
                            s.model.mark_seen(back);
                        }
                    }
                    if step == Step::Applied && s.model.live() && !s.connected {
                        s.up(now);
                    }
                    // Down under the same lock that found the rows invalid: no attach in between.
                    if let Step::Resubscribe(why) = step {
                        s.model.reset();
                        s.down(now, why);
                    }
                    step
                };
                if let Step::Resubscribe(why) = step {
                    self.lose(now, now, why);
                }
            }
            Got::Quiet => {}
            Got::End(end) => {
                let why = match end {
                    End::Eof => "the feed closed",
                    End::Exited => "the feed exited",
                    End::Full => "the board fell behind the feed",
                };
                self.lose(now, now, why);
            }
        }
    }

    // The core (started if needed) and its id, then a subscription; either failing is down until the retry.
    fn start(&mut self, now: u64, ticks: &dyn Ticks) {
        let core = match self.source.connect() {
            Ok(core) => core,
            Err(why) => {
                self.shared().down(now, &why);
                self.retry_at = now + RETRY_MS;
                return;
            }
        };
        {
            let mut s = lock(&self.shared);
            if let Some(old) = s.core.clone().or_else(|| self.carried_core.clone())
                && old != core
            {
                s.core_changed = Some((old.clone(), core.clone()));
                s.core_changes.push((old, core.clone()));
                // Addresses name another core's terminals now.
                s.model.forget_seen();
                self.carried = None;
            }
            s.core = Some(core);
        }
        match self.source.subscribe() {
            Ok(sub) => {
                // From when the subscription began, not from before the start and status calls.
                let now = ticks.now_ms();
                self.sub = Some(sub);
                self.deadline = now + DEADLINE_MS;
                self.last_line = now;
                let mut s = self.shared();
                s.subscriptions += 1;
                // Only a snapshot is taken now: it rebuilds the rows.
                s.model.reset();
            }
            Err(why) => {
                let now = ticks.now_ms();
                self.shared().down(now, &why);
                self.retry_at = now + RETRY_MS;
            }
        }
    }

    /// The subscription ends: cancelled (guard and feed gone, reader joined), the feed down from `from`.
    fn lose(&mut self, from: u64, now: u64, reason: &str) {
        // Down first, so nothing is attached from these rows while the old feed is being ended.
        {
            let mut s = self.shared();
            s.model.reset();
            s.down(from, reason);
        }
        if let Some(mut sub) = self.sub.take() {
            sub.cancel();
        }
        self.retry_at = now + RETRY_MS;
    }

    /// Runs turns until `stop`; the subscription is cancelled on the way out.
    pub fn run(mut self, ticks: &dyn Ticks, stop: &std::sync::atomic::AtomicBool) {
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            self.step(ticks);
        }
        if let Some(mut sub) = self.sub.take() {
            sub.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Default)]
    struct Clock(AtomicU64);

    impl Ticks for Clock {
        fn now_ms(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }

        fn sleep(&self, duration: Duration) {
            self.0
                .fetch_add(duration.as_millis() as u64, Ordering::SeqCst);
        }
    }

    // A subscription replaying `(at_ms, got)`: each wait gives the next item once the clock reaches it, else Quiet
    // after moving the clock by the wait. After the script: Quiet forever.
    struct Script {
        clock: Arc<Clock>,
        items: VecDeque<(u64, Got)>,
        cancelled: Arc<AtomicU64>,
        // At each cancel: whether the board could still attach from these rows (it must not).
        shared: Arc<std::sync::OnceLock<Arc<Mutex<Shared>>>>,
        connected_at_cancel: Arc<Mutex<Vec<bool>>>,
    }

    impl Sub for Script {
        fn next(&mut self, wait: Duration) -> Got {
            let now = self.clock.now_ms();
            if let Some((at, _)) = self.items.front()
                && *at <= now
            {
                let (_, got) = self.items.pop_front().unwrap();
                // `LATE <ms> <line>`: the supervisor was not scheduled for `ms`, then the line was there.
                if let Got::Line(l) = &got
                    && let Some(rest) = l.strip_prefix("LATE ")
                {
                    let (ms, line) = rest.split_once(' ').unwrap();
                    self.clock
                        .0
                        .fetch_add(ms.parse().unwrap(), Ordering::SeqCst);
                    return Got::Line(line.to_string());
                }
                return got;
            }
            self.clock
                .0
                .fetch_add(wait.as_millis() as u64, Ordering::SeqCst);
            Got::Quiet
        }

        fn cancel(&mut self) {
            self.cancelled.fetch_add(1, Ordering::SeqCst);
            if let Some(shared) = self.shared.get() {
                let connected = shared.lock().unwrap().connected;
                self.connected_at_cancel.lock().unwrap().push(connected);
            }
        }
    }

    struct Scripted {
        clock: Arc<Clock>,
        cores: VecDeque<Result<String, String>>,
        subs: VecDeque<VecDeque<(u64, Got)>>,
        cancelled: Arc<AtomicU64>,
        // How long the start and status calls take.
        connect_ms: u64,
        shared: Arc<std::sync::OnceLock<Arc<Mutex<Shared>>>>,
        connected_at_cancel: Arc<Mutex<Vec<bool>>>,
    }

    impl Source for Scripted {
        fn connect(&mut self) -> Result<String, String> {
            self.clock.0.fetch_add(self.connect_ms, Ordering::SeqCst);
            self.cores.pop_front().unwrap_or(Ok("core-a".into()))
        }

        fn subscribe(&mut self) -> Result<Box<dyn Sub>, String> {
            let items = self.subs.pop_front().ok_or("no more subscriptions")?;
            Ok(Box::new(Script {
                clock: self.clock.clone(),
                items,
                cancelled: self.cancelled.clone(),
                shared: self.shared.clone(),
                connected_at_cancel: self.connected_at_cancel.clone(),
            }))
        }
    }

    fn snap(seq: u64, rows: Vec<serde_json::Value>) -> Got {
        Got::Line(json!({"channel": null, "seq": seq, "terminals": rows}).to_string())
    }

    fn ev(seq: u64, t: &str, kind: &str, data: serde_json::Value) -> Got {
        Got::Line(
            json!({"jsonrpc": "2.0", "method": "event", "params": {"seq": seq, "terminal": t, "type": kind, "data": data}})
                .to_string(),
        )
    }

    fn heartbeat(seq: u64) -> Got {
        Got::Line(
            json!({"jsonrpc": "2.0", "method": "heartbeat", "params": {"seq": seq}}).to_string(),
        )
    }

    fn agent(t: &str, state: &str) -> serde_json::Value {
        json!({"address": t, "name": t, "cwd": "/tmp/demo", "state": "live",
            "status": {"app": "claude", "state": state}, "turn": 0, "labels": {}})
    }

    struct Rig {
        clock: Arc<Clock>,
        cancelled: Arc<AtomicU64>,
        connected_at_cancel: Arc<Mutex<Vec<bool>>>,
        sup: Supervisor,
    }

    fn rig(cores: Vec<Result<String, String>>, subs: Vec<Vec<(u64, Got)>>) -> Rig {
        rig_slow(cores, subs, 0)
    }

    fn rig_slow(
        cores: Vec<Result<String, String>>,
        subs: Vec<Vec<(u64, Got)>>,
        connect_ms: u64,
    ) -> Rig {
        let clock = Arc::new(Clock::default());
        let cancelled = Arc::new(AtomicU64::new(0));
        let shared = Arc::new(std::sync::OnceLock::new());
        let connected_at_cancel = Arc::new(Mutex::new(Vec::new()));
        let source = Scripted {
            clock: clock.clone(),
            cores: cores.into(),
            subs: subs.into_iter().map(VecDeque::from).collect(),
            cancelled: cancelled.clone(),
            connect_ms,
            shared: shared.clone(),
            connected_at_cancel: connected_at_cancel.clone(),
        };
        let sup = Supervisor::new(Box::new(source));
        shared.set(sup.shared.clone()).unwrap();
        Rig {
            clock,
            cancelled,
            connected_at_cancel,
            sup,
        }
    }

    impl Rig {
        // Turns until the clock reaches `ms` (each Quiet turn moves it by WAIT).
        fn until(&mut self, ms: u64) {
            for _ in 0..10_000 {
                if self.clock.now_ms() >= ms {
                    return;
                }
                self.sup.step(self.clock.as_ref());
            }
            panic!("the clock never reached {ms}");
        }

        fn turns(&mut self, n: usize) {
            for _ in 0..n {
                self.sup.step(self.clock.as_ref());
            }
        }

        fn rows(&self) -> Vec<(String, &'static str)> {
            let s = self.sup.shared.lock().unwrap();
            s.model
                .rows()
                .into_iter()
                .map(|(st, t)| (t.address.clone(), st.word()))
                .collect()
        }

        fn connected(&self) -> bool {
            self.sup.shared.lock().unwrap().connected
        }

        fn subscriptions(&self) -> u32 {
            self.sup.shared.lock().unwrap().subscriptions
        }
    }

    #[test]
    fn a_snapshot_then_deltas_connect_and_fold() {
        let mut r = rig(
            vec![],
            vec![vec![
                (0, snap(0, vec![agent("t1", "working")])),
                (
                    500,
                    ev(
                        1,
                        "t1",
                        "status",
                        json!({"status": {"app": "claude", "state": "blocked"}}),
                    ),
                ),
            ]],
        );
        r.turns(2);
        assert!(r.connected());
        assert_eq!(r.rows(), [("t1".into(), "working")]);
        r.until(1000);
        r.turns(1);
        assert_eq!(r.rows(), [("t1".into(), "needs you")]);
        assert_eq!(r.subscriptions(), 1);
    }

    #[test]
    fn a_gap_missed_eof_exit_silence_or_a_full_channel_resubscribes_and_rebuilds() {
        let lost: [(&str, Vec<(u64, Got)>); 6] = [
            ("gap", vec![(100, ev(5, "t1", "turn", json!({"turn": 1})))]),
            (
                "missed",
                vec![(
                    100,
                    Got::Line(
                        json!({"jsonrpc": "2.0", "method": "missed", "params": {}}).to_string(),
                    ),
                )],
            ),
            ("eof", vec![(100, Got::End(End::Eof))]),
            ("exit", vec![(100, Got::End(End::Exited))]),
            ("full", vec![(100, Got::End(End::Full))]),
            ("silence", vec![]),
        ];
        for (name, after) in lost {
            let mut first = vec![(0, snap(0, vec![agent("t1", "working")]))];
            first.extend(after);
            let second = vec![(
                0,
                snap(9, vec![agent("t1", "blocked"), agent("t2", "idle")]),
            )];
            let mut r = rig(vec![], vec![first, second]);
            r.turns(2);
            assert!(r.connected(), "{name}");
            // Silence is lost at the deadline; anything else at once. Then past the retry, with the second
            // subscription well inside its own deadline.
            let lost_by = if name == "silence" {
                DEADLINE_MS + RETRY_MS
            } else {
                1000
            };
            r.until(lost_by + 3 * RETRY_MS);
            r.turns(2);
            assert_eq!(r.subscriptions(), 2, "{name}");
            assert_eq!(
                r.cancelled.load(Ordering::SeqCst),
                1,
                "{name}: the lost subscription is cancelled"
            );
            assert_eq!(
                *r.connected_at_cancel.lock().unwrap(),
                [false],
                "{name}: down before the cancel"
            );
            assert!(r.connected(), "{name}");
            assert_eq!(
                r.rows(),
                [("t1".into(), "needs you"), ("t2".into(), "idle")],
                "{name}: rebuilt"
            );
            let s = r.sup.shared.lock().unwrap();
            assert_eq!(s.down_since, None, "{name}: up again");
        }
    }

    #[test]
    fn rows_stay_grey_until_the_new_snapshot_and_an_event_before_it_is_not_applied() {
        let mut r = rig(
            vec![],
            vec![
                vec![
                    (0, snap(0, vec![agent("t1", "working")])),
                    (0, Got::End(End::Eof)),
                ],
                // The new subscription's first line is not a snapshot: lost again, nothing applied.
                vec![(
                    0,
                    ev(
                        1,
                        "t1",
                        "status",
                        json!({"status": {"app": "claude", "state": "blocked"}}),
                    ),
                )],
                vec![(0, snap(4, vec![agent("t1", "idle")]))],
            ],
        );
        r.turns(3);
        assert!(!r.connected());
        assert_eq!(
            r.rows(),
            [("t1".into(), "working")],
            "the last rows stay while down"
        );
        r.until(RETRY_MS);
        r.turns(1);
        assert!(!r.connected());
        assert_eq!(r.rows(), [("t1".into(), "working")]);
        r.until(4 * RETRY_MS);
        r.turns(2);
        assert!(r.connected());
        assert_eq!(r.rows(), [("t1".into(), "idle")]);
    }

    #[test]
    fn an_exit_right_after_a_heartbeat_is_down_at_once() {
        let mut r = rig(
            vec![],
            vec![vec![
                (0, snap(0, vec![agent("t1", "working")])),
                (0, heartbeat(0)),
                (0, Got::End(End::Exited)),
            ]],
        );
        r.turns(4);
        assert_eq!(r.clock.now_ms(), 0, "no time passed");
        assert!(!r.connected(), "down without waiting for the deadline");
        // The retry waits: with the clock where it is, still down.
        r.turns(1);
        assert!(!r.connected());
        assert_eq!(r.subscriptions(), 1);
    }

    #[test]
    fn no_core_is_down_and_retried_and_a_changed_core_is_recorded() {
        let mut r = rig(
            vec![
                Err("no core".into()),
                Ok("core-a".into()),
                Ok("core-b".into()),
            ],
            vec![
                vec![(0, snap(0, vec![])), (0, Got::End(End::Eof))],
                vec![(0, snap(0, vec![]))],
            ],
        );
        r.turns(1);
        assert!(!r.connected());
        assert_eq!(r.subscriptions(), 0);
        assert_eq!(
            r.sup.shared.lock().unwrap().reason.as_deref(),
            Some("no core")
        );
        r.until(RETRY_MS);
        r.turns(2);
        assert_eq!(r.sup.shared.lock().unwrap().core.as_deref(), Some("core-a"));
        r.turns(1);
        r.until(3 * RETRY_MS);
        r.turns(2);
        let s = r.sup.shared.lock().unwrap();
        assert_eq!(s.core.as_deref(), Some("core-b"));
        assert_eq!(s.core_changed, Some(("core-a".into(), "core-b".into())));
        assert_eq!(
            s.core_changes,
            [("core-a".to_string(), "core-b".to_string())]
        );
    }

    #[test]
    fn a_line_read_past_the_deadline_does_not_hide_the_silence() {
        // The supervisor was not scheduled for 40 s; then a heartbeat was waiting.
        let late = format!(
            "LATE 40000 {}",
            json!({"jsonrpc": "2.0", "method": "heartbeat", "params": {"seq": 0}})
        );
        let mut r = rig(
            vec![],
            vec![
                vec![
                    (0, snap(0, vec![agent("t1", "working")])),
                    (0, Got::Line(late)),
                ],
                vec![(0, snap(1, vec![agent("t1", "working")]))],
            ],
        );
        r.turns(3);
        assert!(!r.connected(), "the late line did not count");
        let s = r.sup.shared.lock().unwrap();
        assert_eq!(s.down_since, Some(0), "lost since the last line");
    }

    #[test]
    fn the_deadline_starts_when_the_subscription_does() {
        // Start and status take 30 s; the snapshot comes 10 s after the subscription: past 35 s from before the
        // start, well inside 35 s from the subscription.
        let mut r = rig_slow(
            vec![],
            vec![vec![(40_000, snap(0, vec![agent("t1", "idle")]))]],
            30_000,
        );
        r.until(45_000);
        assert!(
            r.connected(),
            "a slow start does not eat the new subscription's 35 s"
        );
        assert_eq!(r.subscriptions(), 1);
        // The snapshot at 40 s renews it; silent after that, lost at 40 + 35 s.
        r.until(40_000 + DEADLINE_MS + 1000);
        assert!(!r.connected());
    }

    // The wait is never longer than what is left of the deadline: a silent feed is down at 35 s, not a wait later.
    #[test]
    fn a_silent_feed_is_down_at_the_deadline_not_after_it() {
        let mut r = rig(
            vec![],
            vec![vec![(0, snap(0, vec![agent("t1", "working")]))]],
        );
        r.turns(2);
        // 34.5 s in, then one more turn: its wait stops at 35 s.
        r.clock.0.store(34_500, Ordering::SeqCst);
        r.turns(1);
        assert!(
            r.clock.now_ms() <= DEADLINE_MS,
            "waited past the deadline: {}",
            r.clock.now_ms()
        );
        r.turns(1);
        assert!(!r.connected());
    }

    // A gap is down in the same step that found it: a reader taking the lock right after sees it down.
    #[test]
    fn a_gap_is_down_in_the_step_that_finds_it() {
        let mut r = rig(
            vec![],
            vec![vec![
                (0, snap(0, vec![agent("t1", "working")])),
                (0, ev(5, "t1", "turn", json!({"turn": 1}))),
            ]],
        );
        r.turns(3);
        assert!(!r.connected());
        assert_eq!(*r.connected_at_cancel.lock().unwrap(), [false]);
    }

    #[test]
    fn a_changed_core_forgets_what_this_board_saw() {
        let mut r = rig(
            vec![Ok("core-a".into()), Ok("core-b".into())],
            vec![
                vec![
                    (0, snap(0, vec![agent("t1", "idle")])),
                    (0, Got::End(End::Eof)),
                ],
                vec![(0, snap(0, vec![agent("t1", "idle")]))],
            ],
        );
        r.turns(2);
        {
            let mut s = r.sup.shared.lock().unwrap();
            s.model.apply_line(
                &json!({"jsonrpc": "2.0", "method": "event", "params": {"seq": 1, "terminal": "t1", "type": "turn", "data": {"turn": 1}}}).to_string(),
                0,
            );
            s.model.mark_seen("t1");
        }
        assert_eq!(r.rows(), [("t1".into(), "idle")]);
        r.turns(1);
        r.until(3 * RETRY_MS);
        r.turns(2);
        // Core b's t1 at turn 0 is idle either way; at turn 1 it is done, not seen.
        let mut s = r.sup.shared.lock().unwrap();
        s.model.apply_line(
            &json!({"jsonrpc": "2.0", "method": "event", "params": {"seq": 1, "terminal": "t1", "type": "turn", "data": {"turn": 1}}}).to_string(),
            0,
        );
        let rows: Vec<&str> = s.model.rows().iter().map(|(st, _)| st.word()).collect();
        assert_eq!(rows, ["done"]);
    }

    fn agent_at(t: &str, state: &str, turn: u64) -> serde_json::Value {
        let mut a = agent(t, state);
        a["turn"] = json!(turn);
        a
    }

    // What the last board saw is applied with the first snapshot itself: a turn that ends after it, before any
    // draw, is not counted as seen.
    #[test]
    fn what_the_last_board_saw_is_applied_at_the_first_snapshot() {
        let mut r = rig(
            vec![Ok("core-a".into())],
            vec![vec![
                (
                    0,
                    snap(
                        0,
                        vec![agent_at("t1", "idle", 4), agent_at("t2", "idle", 5)],
                    ),
                ),
                (0, ev(1, "t1", "turn", json!({"turn": 5}))),
                (0, ev(2, "t2", "turn", json!({"turn": 6}))),
            ]],
        );
        r.sup.carry(
            Some("core-a".into()),
            vec![("t1".into(), 4)],
            Some("t2".into()),
        );
        r.turns(2);
        assert_eq!(
            r.rows(),
            [("t1".into(), "idle"), ("t2".into(), "idle")],
            "seen and back count at the snapshot"
        );
        r.turns(2);
        assert_eq!(
            r.rows(),
            [("t1".into(), "done"), ("t2".into(), "done")],
            "turns after the snapshot are new"
        );
        let s = r.sup.shared.lock().unwrap();
        assert_eq!(s.core_changed, None);
        assert!(s.core_changes.is_empty());
    }

    // Back from a takeover on another core: the change is shown and recorded, and only then is what the last board
    // saw dropped.
    #[test]
    fn a_core_swapped_during_a_takeover_is_shown_and_drops_what_was_seen() {
        let mut r = rig(
            vec![Ok("core-b".into())],
            vec![vec![(0, snap(0, vec![agent_at("t1", "idle", 4)]))]],
        );
        r.sup.carry(
            Some("core-a".into()),
            vec![("t1".into(), 4)],
            Some("t1".into()),
        );
        r.turns(2);
        assert_eq!(r.rows(), [("t1".into(), "done")]);
        let s = r.sup.shared.lock().unwrap();
        assert_eq!(s.core.as_deref(), Some("core-b"));
        assert_eq!(s.core_changed, Some(("core-a".into(), "core-b".into())));
        assert_eq!(
            s.core_changes,
            [("core-a".to_string(), "core-b".to_string())]
        );
    }
}
