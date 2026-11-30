//! Agent and session goals (R11, issue 222): one goals record per hc core, written only through team_state under
//! the state lock. An agent's own goal wins over its session's. The keeper's nudge rule is pure here; the keeper
//! process and delivery come later.

pub mod nudge;

use serde_json::{Value, json};

/// A goal: its text and when it was set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Goal {
    pub text: String,
    pub set_ms: u64,
}

/// The goals of one hc core: the session goal, and agent goals by terminal address.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Goals {
    pub core_id: String,
    pub session: Option<Goal>,
    pub agents: std::collections::BTreeMap<String, Goal>,
}

/// What one change did, for the reply and for delivery: the goal an agent had before and has now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub address: Option<String>,
    pub before: Option<String>,
    pub after: Option<String>,
}

impl Goals {
    pub fn new(core_id: &str) -> Goals {
        Goals {
            core_id: core_id.to_string(),
            ..Goals::default()
        }
    }

    /// Sets or replaces `address`'s goal (`None`: the session goal).
    pub fn set(
        &mut self,
        address: Option<&str>,
        text: &str,
        now_ms: u64,
    ) -> Result<Change, &'static str> {
        let _ = (address, text, now_ms);
        todo!("R11: set")
    }

    /// Ends `address`'s goal (`None`: the session goal and every agent goal).
    pub fn clear(&mut self, address: Option<&str>) -> Vec<Change> {
        let _ = address;
        todo!("R11: clear")
    }

    /// The goal `address` works toward: its own, else its session's.
    pub fn effective(&self, address: &str) -> Option<&Goal> {
        let _ = address;
        todo!("R11: effective")
    }

    pub fn is_empty(&self) -> bool {
        self.session.is_none() && self.agents.is_empty()
    }

    pub fn to_json(&self) -> Value {
        json!({})
    }

    pub fn from_json(v: &Value) -> Option<Goals> {
        let _ = v;
        None
    }
}

/// The longest goal text: Claude Code's own limit for `/goal` (measured, 2.1.326).
pub const MAX_TEXT: usize = 4000;

#[cfg(test)]
mod tests;
