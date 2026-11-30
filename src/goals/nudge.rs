//! The keeper's nudge rule (R11): while a goal is active and the agent has sat idle at its prompt for the idle
//! time, one "continue toward your goal" nudge. Never while it is blocked or working, never over a person's draft,
//! at most one per idle period: an idle period is (turn, idle start), recorded once nudged.

/// What hc says of the agent now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Working,
    Blocked,
    Idle,
    Done,
}

/// One idle period: the turn the agent is at and when its idle state began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    pub turn: u64,
    pub idle_since_ms: u64,
}

/// The default idle time before a nudge: 5 minutes.
pub const IDLE_MS: u64 = 5 * 60 * 1000;

/// Whether to nudge now: `status` and `period` from hc, `draft` whether a person has typed at the prompt,
/// `nudged` the period last nudged (from the record), `goal` whether a goal is active.
pub fn due(
    goal: bool,
    status: Status,
    period: Period,
    now_ms: u64,
    idle_ms: u64,
    draft: bool,
    nudged: Option<Period>,
) -> bool {
    goal && matches!(status, Status::Idle | Status::Done)
        && !draft
        && nudged != Some(period)
        && now_ms.saturating_sub(period.idle_since_ms) >= idle_ms
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: Period = Period {
        turn: 3,
        idle_since_ms: 1_000,
    };

    fn at(ms: u64) -> u64 {
        P.idle_since_ms + ms
    }

    #[test]
    fn one_nudge_once_the_agent_has_sat_idle_long_enough() {
        assert!(!due(
            true,
            Status::Idle,
            P,
            at(IDLE_MS - 1),
            IDLE_MS,
            false,
            None
        ));
        assert!(due(
            true,
            Status::Idle,
            P,
            at(IDLE_MS),
            IDLE_MS,
            false,
            None
        ));
        assert!(
            due(true, Status::Done, P, at(IDLE_MS), IDLE_MS, false, None),
            "done is idle at the prompt"
        );
    }

    #[test]
    fn never_while_working_or_blocked_or_without_a_goal() {
        for status in [Status::Working, Status::Blocked] {
            assert!(
                !due(true, status, P, at(IDLE_MS * 3), IDLE_MS, false, None),
                "{status:?}"
            );
        }
        assert!(!due(
            false,
            Status::Idle,
            P,
            at(IDLE_MS * 3),
            IDLE_MS,
            false,
            None
        ));
    }

    #[test]
    fn never_over_a_persons_draft() {
        assert!(!due(
            true,
            Status::Idle,
            P,
            at(IDLE_MS * 3),
            IDLE_MS,
            true,
            None
        ));
    }

    #[test]
    fn at_most_one_per_idle_period() {
        assert!(
            !due(
                true,
                Status::Idle,
                P,
                at(IDLE_MS * 9),
                IDLE_MS,
                false,
                Some(P)
            ),
            "already nudged in this period"
        );
        // A new turn, or the same turn idle again later, is a new period.
        let next_turn = Period {
            turn: 4,
            idle_since_ms: 9_000_000,
        };
        assert!(due(
            true,
            Status::Idle,
            next_turn,
            next_turn.idle_since_ms + IDLE_MS,
            IDLE_MS,
            false,
            Some(P)
        ));
        let idle_again = Period {
            turn: 3,
            idle_since_ms: 9_000_000,
        };
        assert!(due(
            true,
            Status::Idle,
            idle_again,
            idle_again.idle_since_ms + IDLE_MS,
            IDLE_MS,
            false,
            Some(P)
        ));
    }

    #[test]
    fn a_configured_idle_time_is_used() {
        assert!(due(true, Status::Idle, P, at(60_000), 60_000, false, None));
        assert!(!due(true, Status::Idle, P, at(59_999), 60_000, false, None));
    }
}
