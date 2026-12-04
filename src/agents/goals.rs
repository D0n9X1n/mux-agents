//! Pure standing goals for a team. Callers supply identity and roster evidence.

use std::collections::BTreeMap;

mod complete;
mod list;
pub(crate) mod offer;
use super::receipt::Owner;
pub use complete::*;
pub use list::*;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Usage,
    Authority,
    Target,
    Overflow,
    Stale,
    Mail,
    Full,
    Busy,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Rev {
    epoch: String,
    seq: u64,
}

fn valid_epoch(epoch: &str) -> bool {
    epoch.len() == 32
        && epoch
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Rev {
    pub fn parse(wire: &str) -> Result<Self, Error> {
        let (epoch, digits) = wire.split_once('.').ok_or(Error::Usage)?;
        let seq: u64 = digits.parse().map_err(|_| Error::Usage)?;
        if !valid_epoch(epoch) || seq == 0 || seq.to_string() != digits {
            return Err(Error::Usage);
        }
        Ok(Self {
            epoch: epoch.into(),
            seq,
        })
    }

    pub fn wire(&self) -> String {
        format!("{}.{}", self.epoch, self.seq)
    }
}

fn line(input: &str, limit: usize) -> Result<&str, Error> {
    let value = input
        .strip_suffix("\r\n")
        .or_else(|| input.strip_suffix('\n'))
        .unwrap_or(input);
    if value.len() > limit
        || value.trim().is_empty()
        || value
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(Error::Usage);
    }
    Ok(value)
}

const GOAL_BYTES: usize = 2000;

fn goal_line(input: &str) -> Result<&str, Error> {
    line(input, GOAL_BYTES)
}
fn summary_line(input: &str) -> Result<&str, Error> {
    line(input, 1000)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Leader,
    Member,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Proof {
    pub team: String,
    pub id: String,
    pub generation: String,
    pub session: String,
    pub role: Role,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Addr {
    pub id: String,
    pub name: String,
    pub mailbox: String,
    pub pane: String,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Roster {
    pub team: String,
    pub leader: Addr,
    pub members: Vec<Addr>,
}

fn authority<'a>(
    proof: Option<&'a Proof>,
    roster: &Roster,
    role: Role,
) -> Result<&'a Proof, Error> {
    proof
        .filter(|p| {
            p.team == roster.team
                && p.role == role
                && match role {
                    Role::Leader => p.id == roster.leader.id,
                    Role::Member => {
                        p.id != roster.leader.id && roster.members.iter().any(|a| a.id == p.id)
                    }
                }
        })
        .ok_or(Error::Authority)
}

fn recheck(entry: &Proof, locked: &Proof) -> Result<(), Error> {
    if entry == locked {
        Ok(())
    } else {
        Err(Error::Authority)
    }
}

impl Roster {
    fn target(&self, token: &str, clear: bool, retained_id: bool) -> Result<String, Error> {
        if token == self.leader.id {
            return Err(Error::Target);
        }
        if self.members.iter().any(|a| a.id == token) {
            return Ok(token.into());
        }
        // A successor's name cannot claim the stable ID of a retained predecessor.
        if retained_id {
            return if clear {
                Ok(token.into())
            } else {
                Err(Error::Target)
            };
        }
        if token == self.leader.name {
            return Err(Error::Target);
        }
        let mut matches = self.members.iter().filter(|a| a.name == token);
        let member = matches.next().ok_or(Error::Target)?;
        if matches.next().is_some() {
            Err(Error::Target)
        } else {
            Ok(member.id.clone())
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Assignment {
    /// None identifies the team default; an override always records the resolved stable member ID.
    pub member: Option<String>,
    pub rev: Rev,
    pub text: String,
    pub set_at: String,
    pub setter: String,
}
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Source {
    change: u64,
    assignment: Option<Assignment>,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Goals {
    team: String,
    epoch: String,
    seq: u64,
    team_source: Source,
    own: BTreeMap<String, Source>,
    hist: BTreeMap<(String, Rev), History>,
    owed: Vec<Report>,
}
#[derive(Debug, Eq, PartialEq)]
pub enum Delta {
    Changed(Box<Goals>),
    Unchanged,
}

impl Goals {
    pub fn new(team: &str, epoch: &str) -> Result<Self, Error> {
        if !valid_epoch(epoch) {
            return Err(Error::Usage);
        }
        Ok(Self {
            team: team.into(),
            epoch: epoch.into(),
            seq: 0,
            team_source: Source::default(),
            own: BTreeMap::new(),
            hist: BTreeMap::new(),
            owed: Vec::new(),
        })
    }

    fn authorized<'a>(
        &self,
        proof: Option<&'a Proof>,
        roster: &Roster,
        role: Role,
    ) -> Result<&'a Proof, Error> {
        if self.team != roster.team {
            return Err(Error::Authority);
        }
        authority(proof, roster, role)
    }

    fn next_seq(&self) -> Result<u64, Error> {
        self.seq.checked_add(1).ok_or(Error::Overflow)
    }

    /// No target edits the team default; no text clears a source, without opting out of the default.
    pub fn edit(
        &self,
        proof: Option<&Proof>,
        roster: &Roster,
        target: Option<&str>,
        text: Option<&str>,
        at: &str,
    ) -> Result<Delta, Error> {
        let text = text.map(goal_line).transpose()?;
        let leader = self.authorized(proof, roster, Role::Leader)?;
        let id = target
            .map(|t| roster.target(t, text.is_none(), self.retained_ids().any(|id| id == t)))
            .transpose()?;
        let old = match &id {
            Some(id) => self.own.get(id),
            None => Some(&self.team_source),
        };
        if old
            .and_then(|s| s.assignment.as_ref())
            .map(|a| a.text.as_str())
            == text
        {
            return Ok(Delta::Unchanged);
        }
        let seq = self.next_seq()?;
        let mut next = self.clone();
        if let Some(retired) = old.and_then(|s| s.assignment.as_ref()) {
            next.hist.retain(|(_, rev), _| *rev != retired.rev);
        }
        let source = Source {
            change: seq,
            assignment: text.map(|text| Assignment {
                member: id.clone(),
                rev: Rev {
                    epoch: self.epoch.clone(),
                    seq,
                },
                text: text.into(),
                set_at: at.into(),
                setter: leader.id.clone(),
            }),
        };
        match id {
            Some(id) => {
                next.own.insert(id, source);
            }
            None => next.team_source = source,
        }
        next.seq = seq;
        Ok(Delta::Changed(Box::new(next)))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Effective<'a> {
    pub transition: u64,
    pub assignment: Option<&'a Assignment>,
}
impl Effective<'_> {
    /// A clear is not a notification for a member who never acknowledged an assignment.
    pub fn clear_due(self, last_acked: Option<&Rev>) -> bool {
        self.assignment.is_none() && self.transition != 0 && last_acked.is_some()
    }
}
impl Goals {
    pub fn effective(&self, roster: &Roster, id: &str) -> Result<Effective<'_>, Error> {
        if self.team != roster.team {
            return Err(Error::Authority);
        }
        if roster.leader.id == id {
            return Ok(Effective {
                transition: 0,
                assignment: None,
            });
        }
        let own = self.own.get(id);
        if let Some(source) = own
            && source.assignment.is_some()
        {
            return Ok(Effective {
                transition: source.change,
                assignment: source.assignment.as_ref(),
            });
        }
        Ok(Effective {
            transition: self.team_source.change.max(own.map_or(0, |s| s.change)),
            assignment: self.team_source.assignment.as_ref(),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Done {
    pub summary: String,
    pub at: String,
}
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct History {
    pub count: u64,
    pub done: Option<Done>,
}

/// The publisher must measure the actual encoding and reserve for clears, wider sequences and delivery metadata.
pub fn fits(encoded: usize, reserved: usize) -> bool {
    encoded
        .checked_add(reserved)
        .is_some_and(|total| total <= 512 * 1024)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Topology {
    Clear,
    Pending,
    Indeterminate,
}

/// Check both supplied identities before probing topology. Waiting for the lock may have changed the caller.
pub fn admit(
    entry: Option<&Proof>,
    locked: Option<&Proof>,
    roster: &Roster,
    role: Role,
    probe: impl FnOnce() -> Topology,
) -> Result<(), Error> {
    let entry = authority(entry, roster, role)?;
    let locked = authority(locked, roster, role)?;
    recheck(entry, locked)?;
    match probe() {
        Topology::Clear => Ok(()),
        Topology::Pending | Topology::Indeterminate => Err(Error::Busy),
    }
}
