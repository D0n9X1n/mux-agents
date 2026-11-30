//! The goal keeper (R11, as the parent bounded it): one per core by lock; it follows its core's events and nudges
//! idle agents toward their goals. It never starts a core: it reaches the core only by a raw connect to its socket
//! (a stopped core refuses it and starts nothing, measured), never through `hc server status|start|events`, which
//! start one. It ends when no goals remain and when its core is gone.

/// How the keeper may reach its core: the argv of every hc CLI call it makes. None may start a core.
pub fn starts_a_core(argv: &[&str]) -> bool {
    // Measured (hc 0.1.22): `server start`, `server status` and `events` start a core when none runs; `run` starts
    // a terminal in one. Only calls on a terminal of a running core (`send`, `get`, `read`) are safe.
    !matches!(argv.first(), Some(&("send" | "get" | "read")))
}

/// Whether the keeper keeps running: goals remain and its core answers (or answered within the grace).
pub fn keeps_running(goals_left: bool, core_answers: bool, down_ms: u64, grace_ms: u64) -> bool {
    goals_left && (core_answers || down_ms < grace_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_the_keeper_runs_may_start_a_core() {
        for argv in [
            &["server", "start"][..],
            &["server", "status", "--json"],
            &["events", "--json"],
            &["run", "--", "x"],
        ] {
            assert!(starts_a_core(argv), "{argv:?} may start a core");
        }
        for argv in [
            &["send", "t1", "/goal x", "--json"][..],
            &["get", "t1", "--json"],
        ] {
            assert!(!starts_a_core(argv), "{argv:?}");
        }
    }

    #[test]
    fn the_keeper_ends_with_its_goals_or_its_core() {
        assert!(keeps_running(true, true, 0, 30_000));
        assert!(
            !keeps_running(false, true, 0, 30_000),
            "no goals left: it ends"
        );
        assert!(
            keeps_running(true, false, 10_000, 30_000),
            "the core is down: it waits, it starts nothing"
        );
        assert!(
            !keeps_running(true, false, 30_000, 30_000),
            "the core is gone: it ends"
        );
    }
}
