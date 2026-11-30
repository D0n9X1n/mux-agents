//! The guarded pane commands (spec B decision 3, the plan's R3): a refresh or a kill of a pane runs inside the
//! multiplexer only when the pane is the board's own (the guard: its whole reported start command and its token), in
//! one `if-shell -F` command, so nothing can take the pane between the check and the action. Never a window or a
//! session. This module builds the argument lists; the caller runs them through the multiplexer.

use crate::session::quote;

/// `respawn-pane -k` of `pane` with `next` (a launch string the board made), only while `pane` is the board's pane
/// launched as `launched` with `nonce`. None when the guard cannot be made.
pub fn refresh(pane: &str, launched: &str, nonce: &str, next: &str) -> Option<Vec<String>> {
    if !pane_id(pane) {
        return None;
    }
    let guard = quote::guard(launched, nonce)?;
    Some(vec![
        "if-shell".into(),
        "-F".into(),
        "-t".into(),
        pane.into(),
        guard,
        format!("respawn-pane -k -t {pane} {}", quoted_command(next)?),
    ])
}

/// How long after a refresh the one retry waits (macOS tmux can fail a respawn's fork: `Device not configured`).
pub const RETRY_MS: u64 = 300;

/// The single retry of a refresh to `launched`: `respawn-pane -k` with the same launch again, only while the pane
/// shows the board's own launch string and token and has no process (`#{pane_dead}`, which tmux and rmux both set;
/// their `#{pane_pid}` differs). A pane running anything, the board's program included, is left alone.
pub fn retry(pane: &str, launched: &str, nonce: &str) -> Option<Vec<String>> {
    if !pane_id(pane) {
        return None;
    }
    let guard = quote::guard(launched, nonce)?;
    Some(vec![
        "if-shell".into(),
        "-F".into(),
        "-t".into(),
        pane.into(),
        format!("#{{&&:{guard},#{{pane_dead}}}}"),
        format!("respawn-pane -k -t {pane} {}", quoted_command(launched)?),
    ])
}

/// `kill-pane` of `pane`, only while it is the board's pane launched as `launched` with `nonce`.
pub fn kill(pane: &str, launched: &str, nonce: &str) -> Option<Vec<String>> {
    let guard = quote::guard(launched, nonce)?;
    pane_id(pane).then(|| {
        vec![
            "if-shell".into(),
            "-F".into(),
            "-t".into(),
            pane.into(),
            guard,
            format!("kill-pane -t {pane}"),
        ]
    })
}

/// A pane id: `%` and digits, the only target these commands take (never a window or a session).
pub fn pane_id(pane: &str) -> bool {
    pane.strip_prefix('%')
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

// A launch string as one argument of a command inside `if-shell`: in single quotes, which the launch string never
// holds (its values come from the allowlist).
fn quoted_command(launched: &str) -> Option<String> {
    (!launched.contains('\'')).then(|| format!("'{launched}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nonce() -> String {
        format!("swn-{}", "e".repeat(32))
    }

    #[test]
    fn a_refresh_and_a_kill_run_only_under_the_guard() {
        let n = nonce();
        let launched = quote::command(&["/x/agent", "mark", &n, "/s/specs/a.json"], false).unwrap();
        let next = quote::command(&["/x/agent", "mark", &n, "/s/specs/b.json"], false).unwrap();
        let guard = quote::guard(&launched, &n).unwrap();
        assert_eq!(
            refresh("%3", &launched, &n, &next).unwrap(),
            [
                "if-shell",
                "-F",
                "-t",
                "%3",
                guard.as_str(),
                &format!("respawn-pane -k -t %3 '{next}'")
            ]
        );
        assert_eq!(
            kill("%3", &launched, &n).unwrap(),
            [
                "if-shell",
                "-F",
                "-t",
                "%3",
                guard.as_str(),
                "kill-pane -t %3"
            ]
        );
        assert_eq!(refresh("%3", &launched, "swn-bad", &next), None);
    }

    #[test]
    fn the_retry_needs_the_guard_and_a_pane_with_no_process() {
        let n = nonce();
        let launched = quote::command(&["/x/agent", "mark", &n], false).unwrap();
        let guard = quote::guard(&launched, &n).unwrap();
        assert_eq!(
            retry("%5", &launched, &n).unwrap(),
            [
                "if-shell",
                "-F",
                "-t",
                "%5",
                &format!("#{{&&:{guard},#{{pane_dead}}}}"),
                &format!("respawn-pane -k -t %5 '{launched}'")
            ]
        );
        assert_eq!(retry("t:0", &launched, &n), None);
    }

    #[test]
    fn only_a_pane_is_ever_a_target() {
        assert!(pane_id("%0") && pane_id("%12"));
        for bad in ["", "%", "3", "%3a", "t:0", "=t", "%3;kill-server"] {
            assert!(!pane_id(bad), "{bad}");
        }
        let n = nonce();
        let launched = quote::command(&["/x/agent", "mark", &n], false).unwrap();
        assert_eq!(kill("t:0", &launched, &n), None);
    }
}
