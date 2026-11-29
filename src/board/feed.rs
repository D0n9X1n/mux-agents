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

/// One time the feed was down: from, and to (none while it still is).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outage {
    pub from: u64,
    pub to: Option<u64>,
}

/// Outages kept between attaches.
const OUTAGES: usize = 64;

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
    pub outages: Vec<Outage>,
    pub subscriptions: u32,
    /// Why the feed is down, for the header.
    pub reason: Option<String>,
    /// While the owner is attached: when that began. No outage after it is dropped until the board has counted it.
    pub watching_since: Option<u64>,
}

impl Shared {
    /// How long the feed was down within `[since, now]`, in whole seconds; none when it never was.
    pub fn lost_secs(&self, since: u64, now: u64) -> Option<u64> {
        let mut lost = None;
        for o in &self.outages {
            let to = o.to.unwrap_or(now);
            if o.from <= now && to >= since {
                *lost.get_or_insert(0) += to.min(now) - o.from.max(since);
            }
        }
        lost.map(|ms: u64| ms.div_ceil(1000))
    }

    fn down(&mut self, at: u64, reason: &str) {
        self.connected = false;
        self.reason = Some(reason.to_string());
        // Each outage as it was: from its start to its end, the time up in between never counted.
        if self.outages.last().is_none_or(|o| o.to.is_some()) {
            self.outages.push(Outage { from: at, to: None });
        }
        // Only what no question can need goes: outages that ended before the current attach began (or, between
        // attaches, all but the newest `OUTAGES`).
        match self.watching_since {
            Some(since) => self.outages.retain(|o| o.to.is_none_or(|to| to >= since)),
            None => {
                let extra = self.outages.len().saturating_sub(OUTAGES);
                self.outages.drain(..extra);
            }
        }
    }

    fn up(&mut self, at: u64) {
        self.connected = true;
        self.reason = None;
        if let Some(o) = self.outages.last_mut()
            && o.to.is_none()
        {
            o.to = Some(at);
        }
    }
}

/// The supervisor: the subscription, its deadline and the retry time.
pub struct Supervisor {
    source: Box<dyn Source>,
    sub: Option<Box<dyn Sub>>,
    deadline: u64,
    last_line: u64,
    retry_at: u64,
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
            shared: Arc::new(Mutex::new(Shared::default())),
        }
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
        let got = sub.next(WAIT);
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
                    let mut s = self.shared();
                    let step = s.model.apply_line(&line, now);
                    if step == Step::Applied && s.model.live() && !s.connected {
                        s.up(now);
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
            let mut s = self.shared();
            if let Some(old) = s.core.clone()
                && old != core
            {
                s.core_changed = Some((old.clone(), core.clone()));
                s.core_changes.push((old, core.clone()));
                // Addresses name another core's terminals now.
                s.model.forget_seen();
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
            assert_eq!(s.outages.len(), 1, "{name}");
            assert!(s.outages[0].to.is_some(), "{name}: the outage is closed");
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
    fn the_supervisor_resubscribes_while_the_owner_is_attached() {
        // Silent from the snapshot; the owner attaches at 10 s; the stale subscription would only beat at 50 s; the
        // owner is back at 55 s: already resubscribed (at the 35 s deadline), and the outage is there to show.
        let mut r = rig(
            vec![],
            vec![
                vec![
                    (0, snap(0, vec![agent("t1", "working")])),
                    (50_000, heartbeat(0)),
                ],
                vec![(0, snap(3, vec![agent("t1", "working")]))],
            ],
        );
        r.turns(1);
        let attached = 10_000;
        r.until(55_000);
        assert_eq!(r.subscriptions(), 2);
        assert!(r.connected());
        let s = r.sup.shared.lock().unwrap();
        assert_eq!(s.outages.len(), 1);
        // Lost from the last line (0 s), so within the attach: 10 s to the resubscribe just past 35 s.
        let lost = s.lost_secs(attached, 55_000).unwrap();
        assert!((25..=28).contains(&lost), "{lost}");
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
        assert_eq!(s.outages.len(), 1);
        assert_eq!(s.outages[0].from, 0, "lost since the last line");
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

    #[test]
    fn a_flapping_feed_is_counted_whole_within_an_attach() {
        // Between attaches a long flapping feed keeps only its newest outages.
        let mut s = Shared::default();
        for i in 0..200u64 {
            s.down(i * 5000, "x");
            s.up(i * 5000 + 1000);
        }
        assert!(s.outages.len() <= 64);
        // While attached: every one of them is kept until the board counts them.
        let mut s = Shared {
            watching_since: Some(0),
            ..Shared::default()
        };
        for i in 0..20_000u64 {
            s.down(i * 5000, "x");
            s.up(i * 5000 + 1000);
        }
        assert_eq!(s.lost_secs(0, 100_000_000), Some(20_000));
        // Back after 1.5 s up: two outages, the time up between them not counted.
        let mut s = Shared::default();
        s.down(0, "x");
        s.up(1000);
        s.down(2500, "x");
        s.up(3000);
        assert_eq!(
            s.lost_secs(0, 10_000),
            Some(2),
            "1.5 s of loss, rounded up, never 3"
        );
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

    #[test]
    fn lost_secs_counts_only_the_window() {
        let s = Shared {
            outages: vec![
                Outage {
                    from: 0,
                    to: Some(5_000),
                },
                Outage {
                    from: 20_000,
                    to: None,
                },
            ],
            ..Shared::default()
        };
        assert_eq!(s.lost_secs(10_000, 15_000), None);
        assert_eq!(s.lost_secs(2_000, 30_000), Some(13));
    }
}
