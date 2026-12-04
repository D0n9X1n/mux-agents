use super::*;
use std::collections::BTreeSet;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Row {
    pub id: String,
    pub active: bool,
    pub assignment: Option<Assignment>,
    pub history: History,
}

impl Goals {
    pub(super) fn retained_ids(&self) -> impl Iterator<Item = &str> {
        self.own
            .keys()
            .chain(self.hist.keys().map(|(id, _)| id))
            .map(String::as_str)
    }

    /// Inactive members have no current address. Keep their stable IDs separate from any successor in the slot.
    pub fn list(&self, roster: &Roster) -> Result<Vec<Row>, Error> {
        let mut retained: BTreeSet<_> = self.retained_ids().collect();
        let mut rows = Vec::new();
        let row = |id: &str, active| {
            let effective = self.effective(roster, id)?;
            let history = effective
                .assignment
                .and_then(|a| self.hist.get(&(id.into(), a.rev.clone())))
                .cloned()
                .unwrap_or_default();
            Ok(Row {
                id: id.into(),
                active,
                assignment: effective.assignment.cloned(),
                history,
            })
        };
        for addr in std::iter::once(&roster.leader).chain(&roster.members) {
            retained.remove(addr.id.as_str());
            rows.push(row(&addr.id, true)?);
        }
        for id in retained {
            rows.push(row(id, false)?);
        }
        Ok(rows)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    None,
    Open,
    Stalled,
    Done,
}
impl Row {
    pub fn status(&self) -> Status {
        if self.assignment.is_none() {
            Status::None
        } else if self.history.done.is_some() {
            Status::Done
        } else if self.history.count >= 3 {
            Status::Stalled
        } else {
            Status::Open
        }
    }
}
