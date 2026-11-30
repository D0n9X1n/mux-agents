//! Starting the keeper (R11 keeper): after `goal` records a change, it makes sure its core's keeper runs. The keeper
//! is a hidden hc terminal of its own core, started over the raw API (`terminal.run`), never the hc CLI. It has no
//! pane, no `herdr.space`, no parent, and outlives its starter. It is unique by name (`goal-keeper-<core>`) and by the
//! keeper's own lock: a second start is refused by hc (the name is taken) or ends at once (the lock is held).

use serde_json::{Value, json};

use crate::goals::keeper_spec::lock_key;

/// The label every keeper carries, and its value.
pub const ROLE: (&str, &str) = ("mux.role", "goal-keeper");

/// The verb the keeper's terminal runs: `mux-agent goal-keeper <canonical core id>`.
pub const VERB: &str = "goal-keeper";

/// The `terminal.run` request that starts the keeper of `core_id`, running `exe`.
pub fn run_request(id: u64, exe: &str, core_id: &str, cwd: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "terminal.run",
        "params": {
            "argv": [exe, VERB, core_id],
            "name": lock_key(core_id),
            "labels": {ROLE.0: ROLE.1},
            "cwd": cwd,
            "no_parent": true,
            "outlive_parent": true,
            "no_notify": true,
            "rm": true,
        }
    })
}

/// What one start attempt came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Started {
    /// A new keeper, at this address.
    New(String),
    /// One was already running (its name is taken).
    Running,
    /// No answer, or another refusal: the change stays recorded and the next `goal` tries again.
    No,
}

/// Reads `terminal.run`'s response line.
pub fn started(reply: &Value) -> Started {
    if let Some(a) = reply["result"]["address"].as_str() {
        return Started::New(a.to_string());
    }
    // Measured (hc 0.1.22): a live terminal of that name answers error.data.kind "name_taken".
    if reply["error"]["data"]["kind"] == "name_taken" {
        Started::Running
    } else {
        Started::No
    }
}

/// The keeper's own arguments: `goal-keeper <core id>`, the id already canonical. None for anything else.
pub fn args(argv: &[String]) -> Option<&str> {
    match argv {
        [verb, core] if verb == VERB => crate::agents::team_state::canonical_core_id(core)
            .ok()
            .filter(|c| c == core)
            .map(|_| core.as_str()),
        _ => None,
    }
}

/// The flags an agent started with a goal (`up -Goal`) adds, by client. Claude Code gets its goal as `/goal` once it is
/// ready (the keeper's delivery), so it needs no flag. Copilot has no goal mode; it starts in autopilot, which keeps it
/// working toward the goal text the keeper sends as a plain message. An agent whose flags already pick a mode keeps
/// its own choice.
pub fn goal_flags(client: crate::parse::Client, flags: &[String]) -> Vec<String> {
    match client {
        crate::parse::Client::Claude => Vec::new(),
        crate::parse::Client::Copilot => {
            let chose = flags
                .iter()
                .any(|f| f == "--autopilot" || f == "--mode" || f.starts_with("--mode="));
            if chose {
                Vec::new()
            } else {
                vec!["--mode".into(), "autopilot".into()]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CORE: &str = "aaaa1111bbbb2222";

    #[test]
    fn the_keeper_starts_hidden_unique_and_outlives_its_starter() {
        let r = run_request(3, "/x/mux-agent", CORE, "/home/u");
        assert_eq!(r["method"], "terminal.run");
        let p = &r["params"];
        assert_eq!(p["argv"], json!(["/x/mux-agent", "goal-keeper", CORE]));
        assert_eq!(
            p["name"],
            lock_key(CORE),
            "unique by name, the same as its lock"
        );
        assert_eq!(p["labels"], json!({"mux.role": "goal-keeper"}));
        assert!(
            p["labels"].get("herdr.space").is_none(),
            "never shown in the window"
        );
        assert_eq!(p["no_parent"], true);
        assert_eq!(p["outlive_parent"], true);
        assert_eq!(p["no_notify"], true);
        assert!(
            p.get("keep").is_none(),
            "a keeper that ends is not replaced by a shell"
        );
        assert!(p.get("line").is_none(), "argv, never a shell line");
    }

    #[test]
    fn a_start_is_new_already_running_or_not_made() {
        assert_eq!(
            started(&json!({"jsonrpc": "2.0", "id": 3, "result": {"address": "t7"}})),
            Started::New("t7".into())
        );
        assert_eq!(
            started(&json!({"jsonrpc": "2.0", "id": 3, "error": {"code": -32000,
                "data": {"hint": "pick another name, or kill the one holding it", "kind": "name_taken"},
                "message": "a live terminal is already named \"goal-keeper-abc\""}})),
            Started::Running,
            "measured, hc 0.1.22"
        );
        assert_eq!(
            started(
                &json!({"jsonrpc": "2.0", "id": 3, "error": {"code": -32000, "data": {"kind": "not_found"},
                "message": "a live terminal is already named, in its words only"}})
            ),
            Started::No
        );
        assert_eq!(started(&json!({})), Started::No);
    }

    #[test]
    fn the_keeper_takes_only_a_canonical_core_id() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(args(&a(&["goal-keeper", CORE])), Some(CORE));
        assert_eq!(args(&a(&["goal-keeper", "Core-A"])), None, "not canonical");
        assert_eq!(args(&a(&["goal-keeper", "con"])), None);
        assert_eq!(args(&a(&["goal-keeper"])), None);
        assert_eq!(args(&a(&["goal-keeper", CORE, "x"])), None);
        assert_eq!(args(&a(&["goal", CORE])), None);
    }
    #[test]
    fn a_goal_start_puts_copilot_in_autopilot_and_leaves_claude_alone() {
        use crate::parse::Client;
        let f = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(
            goal_flags(Client::Claude, &[]).is_empty(),
            "Claude gets /goal, not a flag"
        );
        assert_eq!(goal_flags(Client::Copilot, &[]), ["--mode", "autopilot"]);
        assert_eq!(
            goal_flags(Client::Copilot, &f(&["--model", "x"])),
            ["--mode", "autopilot"]
        );
        for own in [
            &["--autopilot"][..],
            &["--mode", "plan"],
            &["--mode=interactive"],
        ] {
            assert!(
                goal_flags(Client::Copilot, &f(own)).is_empty(),
                "{own:?} keeps its own mode"
            );
        }
    }
}
