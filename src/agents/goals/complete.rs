use super::*;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Witness {
    pub team: String,
    pub epoch: String,
    pub owner: Owner,
    pub transition: u64,
    pub rev: Option<Rev>,
}

/// Only goal metadata from the supplied receipt. A physical batch or held ID contributes no witness.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Offered {
    pub settled: bool,
    pub pending: Option<Witness>,
    pub acked: Option<Witness>,
}
impl Offered {
    /// Capture an owned tuple before waiting. A pending goal, even a foreign or null one, supersedes the older acknowledgement.
    pub fn capture(&self, owner: &Owner) -> Result<Witness, Error> {
        if !self.settled {
            return Err(Error::Mail);
        }
        self.pending
            .as_ref()
            .or(self.acked.as_ref())
            .filter(|w| w.owner == *owner && w.rev.is_some())
            .cloned()
            .ok_or(Error::Stale)
    }
}

pub(super) enum Binding<'a> {
    Named(&'a Rev),
    Bare {
        entry: &'a Witness,
        locked: &'a Offered,
    },
}
impl Goals {
    /// A named revision can be completed without a read. A bare completion cannot cross even a temporary override.
    pub(super) fn bind(
        &self,
        proof: Option<&Proof>,
        roster: &Roster,
        binding: Binding<'_>,
    ) -> Result<&Assignment, Error> {
        let p = self.authorized(proof, roster, Role::Member)?;
        let effective = self.effective(roster, &p.id)?;
        let rev = match binding {
            Binding::Named(rev) => rev,
            Binding::Bare { entry, locked } => {
                let selected = locked.capture(&Owner {
                    id: p.id.clone(),
                    generation: p.generation.clone(),
                })?;
                if selected != *entry
                    || entry.team != self.team
                    || entry.epoch != self.epoch
                    || entry.transition != effective.transition
                {
                    return Err(Error::Stale);
                }
                entry.rev.as_ref().ok_or(Error::Stale)?
            }
        };
        effective
            .assignment
            .filter(|a| a.rev == *rev)
            .ok_or(Error::Stale)
    }
}

/// The outbox retains these values, not pointers into a replaceable assignment or a reusable slot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Report {
    pub id: String,
    pub team: String,
    pub leader_id: String,
    pub leader_box: String,
    pub sender: Addr,
    pub assignment: Assignment,
    pub done: Done,
    pub op: u64,
}
impl Report {
    pub(super) fn freeze(
        team: &str,
        leader: &Addr,
        sender: &Addr,
        assignment: &Assignment,
        done: &Done,
        op: u64,
    ) -> Self {
        let rev = &assignment.rev;
        let fields = serde_json::json!([rev.epoch, sender.id, rev.wire(), "done"]);
        let id = crate::util::sha256_hex(fields.to_string())[..32].to_owned();
        Self {
            id,
            team: team.into(),
            leader_id: leader.id.clone(),
            leader_box: leader.mailbox.clone(),
            sender: sender.clone(),
            assignment: assignment.clone(),
            done: done.clone(),
            op,
        }
    }
}

/// A retry confirms the original summary and time without minting another report.
#[derive(Debug, Eq, PartialEq)]
pub struct Confirmation {
    pub goal: Assignment,
    pub first: Done,
    pub delta: Delta,
}

impl Goals {
    /// Replacing a source retires its history, not its unposted reports.
    pub fn reports(&self) -> &[Report] {
        &self.owed
    }

    pub fn complete_named(
        &self,
        proof: Option<&Proof>,
        roster: &Roster,
        rev: &Rev,
        summary: &str,
        at: &str,
    ) -> Result<Confirmation, Error> {
        self.complete(proof, roster, Binding::Named(rev), summary, at)
    }

    fn complete(
        &self,
        proof: Option<&Proof>,
        roster: &Roster,
        binding: Binding<'_>,
        summary: &str,
        at: &str,
    ) -> Result<Confirmation, Error> {
        let summary = summary_line(summary)?;
        let assignment = self.bind(proof, roster, binding)?;
        let id = &proof.ok_or(Error::Authority)?.id;
        let key = (id.clone(), assignment.rev.clone());
        if let Some(first) = self.hist.get(&key).and_then(|h| h.done.as_ref()) {
            return Ok(Confirmation {
                goal: assignment.clone(),
                first: first.clone(),
                delta: Delta::Unchanged,
            });
        }
        if self.owed.len() >= 32 {
            return Err(Error::Full);
        }
        let seq = self.next_seq()?;
        let sender = roster
            .members
            .iter()
            .find(|a| a.id == *id)
            .ok_or(Error::Authority)?;
        let done = Done {
            summary: summary.into(),
            at: at.into(),
        };
        let report = Report::freeze(&self.team, &roster.leader, sender, assignment, &done, seq);
        let mut next = self.clone();
        next.seq = seq;
        next.hist.entry(key).or_default().done = Some(done.clone());
        next.owed.push(report);
        Ok(Confirmation {
            goal: assignment.clone(),
            first: done,
            delta: Delta::Changed(Box::new(next)),
        })
    }
}

impl Goals {
    /// A pending offer counts even if its output was lost. Completion neither consumes nor acknowledges it.
    pub fn complete_offered(
        &self,
        proof: Option<&Proof>,
        roster: &Roster,
        entry: &Witness,
        locked: &Offered,
        summary: &str,
        at: &str,
    ) -> Result<Confirmation, Error> {
        self.complete(proof, roster, Binding::Bare { entry, locked }, summary, at)
    }
}
