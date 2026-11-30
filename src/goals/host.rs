//! The keeper's real host (R11 keeper): the driver's side effects over the core link (raw calls only) and the goals
//! record (team_state, under the goals lock). The driver's tests drive a scripted host; this one is what the
//! `goal-keeper` process runs.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

use crate::ctx::Ctx;
use crate::goals::Goals;
use crate::goals::driver::{Host, View};
use crate::goals::keeper_spec::Received;
use crate::goals::link::Link;
use crate::goals::nudge::Period;

/// The record as the driver reads it: the goals, and what each agent last received and was nudged for. The record
/// names no member identity, so a goal's agent is found by its address (live, not a kept shell).
pub fn view(goals: Goals) -> View {
    let received = goals
        .delivery
        .iter()
        .filter_map(|(a, d)| Some((a.clone(), d.received.clone()?)))
        .collect();
    let nudged = goals
        .delivery
        .iter()
        .filter_map(|(a, d)| Some((a.clone(), d.nudged?)))
        .collect();
    View {
        goals,
        members: BTreeMap::new(),
        received,
        nudged,
    }
}

/// One delivery the record has not taken yet (its write failed): kept, and written before the record is read again.
type Unwritten = (String, Option<Received>, Option<Period>);

pub struct Real<'a> {
    ctx: &'a Ctx,
    core_id: String,
    link: Link,
    unwritten: Vec<Unwritten>,
}

impl<'a> Real<'a> {
    pub fn new(ctx: &'a Ctx, core_id: &str, link: Link) -> Real<'a> {
        Real {
            ctx,
            core_id: core_id.to_string(),
            link,
            unwritten: Vec::new(),
        }
    }

    fn write(&mut self, address: &str, received: Option<Received>, nudged: Option<Period>) {
        let written = crate::agents::team_state::goals_delivered(
            self.ctx,
            &self.core_id,
            address,
            received.clone(),
            nudged,
        );
        if written.is_err() {
            self.unwritten.push((address.to_string(), received, nudged));
        }
    }
}

impl Host for Real<'_> {
    fn now_ms(&mut self) -> u64 {
        self.ctx
            .clock
            .now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64)
    }

    /// The record, after any delivery it has not taken yet: while one cannot be written, nothing is read, so nothing
    /// is sent again for a change already given.
    fn read(&mut self) -> Option<View> {
        for (address, received, nudged) in std::mem::take(&mut self.unwritten) {
            self.write(&address, received, nudged);
        }
        if !self.unwritten.is_empty() {
            return None;
        }
        crate::agents::team_state::goals_read(self.ctx, &self.core_id)
            .ok()
            .map(view)
    }

    /// The record under the goals lock, after any delivery it has not taken yet (as `read`).
    fn read_locked(&mut self) -> Option<View> {
        for (address, received, nudged) in std::mem::take(&mut self.unwritten) {
            self.write(&address, received, nudged);
        }
        if !self.unwritten.is_empty() {
            return None;
        }
        crate::agents::team_state::goals_checked(self.ctx, &self.core_id, |g| view(g.clone())).ok()
    }

    /// The core id a raw hello answers, as the record names a core (canonical).
    fn hello(&mut self) -> Option<String> {
        let id = self.link.hello()?;
        crate::agents::team_state::canonical_core_id(&id).ok()
    }

    fn terminals(&mut self) -> Option<Vec<Value>> {
        self.link.terminals()
    }

    fn snapshot(&mut self) -> Option<Vec<Value>> {
        if self.link.resubscribed() {
            self.link.terminals()
        } else {
            None
        }
    }

    fn events(&mut self, wait_ms: u64) -> Option<Vec<Value>> {
        self.link.events(Duration::from_millis(wait_ms))
    }

    /// Under the goals lock: the record re-read for `check`, and the core asked again by a fresh hello; then, with
    /// the lock released, the send (hc may hold it for a person's draft for up to a minute, and a goal change must
    /// not wait that long). A change made meanwhile is owed again at the next pass, so the order still holds.
    fn send_checked(
        &mut self,
        check: &mut dyn FnMut(&View) -> bool,
        request: &Value,
    ) -> Option<Value> {
        let Real {
            ctx, core_id, link, ..
        } = self;
        let ok = crate::agents::team_state::goals_checked(ctx, core_id, |g| {
            check(&view(g.clone()))
                && link
                    .hello()
                    .and_then(|id| crate::agents::team_state::canonical_core_id(&id).ok())
                    .as_deref()
                    == Some(core_id.as_str())
        })
        .ok()?;
        if !ok {
            return None;
        }
        self.link.send(request)
    }

    fn received(&mut self, address: &str, got: Received) {
        self.write(address, Some(got), None);
    }

    fn nudged(&mut self, address: &str, period: Period) {
        self.write(address, None, Some(period));
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.ctx.clock.sleep(Duration::from_millis(ms));
    }
}
