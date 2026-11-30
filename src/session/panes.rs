//! The guarded pane commands (spec B decision 3, the plan's R3): a refresh or a kill of a pane runs inside the
//! multiplexer only when the pane is the board's own (the guard: its whole reported start command and its token), in
//! one `if-shell -F` command, so nothing can take the pane between the check and the action. Never a window or a
//! session. This module builds the argument lists; the caller runs them through the multiplexer.

use crate::session::quote;

/// Why a guarded command was not built. Windows comes first and by name: until the guard is measured on Windows
/// rmux, no guarded command is built there at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    NotMeasuredOnWindows,
    NotAPane,
    NotAToken,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refused::NotMeasuredOnWindows => quote::NOT_MEASURED_ON_WINDOWS,
            Refused::NotAPane => "the target is not a pane id",
            Refused::NotAToken => "the pane token is not one",
        })
    }
}

/// What a pane the board starts runs, as its argv: each value allowlisted and its own double-quoted argument. The
/// only way a launch string is made, so no builder below takes a raw string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch(String);

impl Launch {
    pub fn new<S: AsRef<str>>(argv: &[S], windows: bool) -> Result<Launch, String> {
        if argv.is_empty() {
            return Err("a launch needs a program".into());
        }
        quote::command(argv, windows).map(Launch)
    }

    /// The launch string, as the multiplexer is given it.
    pub fn line(&self) -> &str {
        &self.0
    }
}

/// `respawn-pane -k` of `pane` with `next`, only while `pane` is the board's pane launched as `launched` with `nonce`.
/// Refused on Windows rmux (not measured yet), for a target that is not a pane, or a token that is not one.
pub fn refresh(
    pane: &str,
    launched: &Launch,
    nonce: &str,
    next: &Launch,
    windows: bool,
) -> Result<Vec<String>, Refused> {
    guarded(
        pane,
        launched,
        nonce,
        windows,
        "",
        &format!("respawn-pane -k -t {pane} '{}'", next.line()),
    )
}

/// How long after a refresh the one retry waits (macOS tmux can fail a respawn's fork: `Device not configured`).
pub const RETRY_MS: u64 = 300;

/// The single retry of a refresh to `launched`: `respawn-pane -k` with the same launch again, only while the pane
/// shows the board's own launch string and token and has no process (`#{pane_dead}`, which tmux and rmux both set;
/// their `#{pane_pid}` differs). A pane running anything, the board's program included, is left alone. When it may
/// run is `Retry`'s to say.
pub fn retry(
    pane: &str,
    launched: &Launch,
    nonce: &str,
    windows: bool,
) -> Result<Vec<String>, Refused> {
    guarded(
        pane,
        launched,
        nonce,
        windows,
        "#{pane_dead}",
        &format!("respawn-pane -k -t {pane} '{}'", launched.line()),
    )
}

/// `kill-pane` of `pane`, only while it is the board's pane launched as `launched` with `nonce`.
pub fn kill(
    pane: &str,
    launched: &Launch,
    nonce: &str,
    windows: bool,
) -> Result<Vec<String>, Refused> {
    guarded(
        pane,
        launched,
        nonce,
        windows,
        "",
        &format!("kill-pane -t {pane}"),
    )
}

// One `if-shell -F` on a pane: the guard (and `extra` too, when given), then `action`. A launch string holds no `'`
// (the allowlist), so it is one argument in single quotes.
fn guarded(
    pane: &str,
    launched: &Launch,
    nonce: &str,
    windows: bool,
    extra: &str,
    action: &str,
) -> Result<Vec<String>, Refused> {
    // A Windows build refuses whatever the caller says; elsewhere `windows` names a Windows rmux.
    if quote::guard_measured(windows || cfg!(windows)).is_err() {
        return Err(Refused::NotMeasuredOnWindows);
    }
    if !pane_id(pane) {
        return Err(Refused::NotAPane);
    }
    let guard = quote::guard(launched.line(), nonce).ok_or(Refused::NotAToken)?;
    let condition = if extra.is_empty() {
        guard
    } else {
        format!("#{{&&:{guard},{extra}}}")
    };
    Ok(vec![
        "if-shell".into(),
        "-F".into(),
        "-t".into(),
        pane.into(),
        condition,
        action.into(),
    ])
}

/// When the one retry may run: once, and only at least `RETRY_MS` after the refresh.
#[derive(Debug, Default)]
pub struct Retry {
    refreshed_ms: Option<u64>,
    done: bool,
}

impl Retry {
    pub fn refreshed(&mut self, now_ms: u64) {
        self.refreshed_ms = Some(now_ms);
        self.done = false;
    }

    /// Whether the retry is due now; true at most once per refresh.
    pub fn due(&mut self, now_ms: u64) -> bool {
        let due = !self.done
            && self
                .refreshed_ms
                .is_some_and(|at| now_ms.saturating_sub(at) >= RETRY_MS);
        if due {
            self.done = true;
        }
        due
    }
}

/// A pane id: `%` and digits, the only target these commands take (never a window or a session).
pub fn pane_id(pane: &str) -> bool {
    pane.strip_prefix('%')
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    fn n() -> String {
        format!("swn-{}", "f".repeat(32))
    }

    // A launch is built from argv values only: each is allowlisted and its own quoted argument, a path with a space
    // or a comma included; anything else is refused before any command exists.
    #[test]
    fn a_launch_is_its_values_quoted() {
        let l = Launch::new(&["/opt/tools,local/my agent", "mark", &n()], false).unwrap();
        assert_eq!(
            l.line(),
            format!("\"/opt/tools,local/my agent\" \"mark\" \"{}\"", n())
        );
        assert!(Launch::new(&["/x/a;rm", "mark"], false).is_err());
        assert!(Launch::new::<&str>(&[], false).is_err());
    }

    // A brace never reaches the guard's format: the allowlist refuses it in any value, so only a comma (and the `"`
    // and `\` of the report) is ever escaped there.
    #[test]
    fn a_brace_in_any_value_is_refused_by_the_allowlist() {
        for windows in [false, true] {
            for bad in ["/opt/a}b/agent", "/opt/a{b/agent", "#{pane_id}", "}"] {
                assert!(
                    Launch::new(&[bad, "mark", &n()], windows).is_err(),
                    "{bad:?} on windows={windows}"
                );
                assert!(Launch::new(&["/x/agent", bad], windows).is_err(), "{bad:?}");
            }
        }
    }

    // A comma in a path is escaped in the guard, never refused: the board's pane under such a path is still its own.
    #[cfg(not(windows))]
    #[test]
    fn a_comma_in_a_path_still_guards() {
        let l = Launch::new(&["/opt/tools,local/agent", "mark", &n()], false).unwrap();
        let args = kill("%3", &l, &n(), false).unwrap();
        assert!(args[4].contains("tools#,local"), "{}", args[4]);
    }

    // The one retry: never before RETRY_MS after the refresh, and once.
    #[test]
    fn the_retry_is_due_once_after_its_delay() {
        let mut r = Retry::default();
        assert!(!r.due(10_000), "no refresh yet");
        r.refreshed(1_000);
        assert!(!r.due(1_000 + RETRY_MS - 1));
        assert!(r.due(1_000 + RETRY_MS));
        assert!(!r.due(1_000 + RETRY_MS * 5), "a second retry");
        r.refreshed(9_000);
        assert!(r.due(9_000 + RETRY_MS), "a new refresh allows one again");
    }

    // Every guarded command is refused on Windows rmux until measured, by name: the builders themselves refuse, and
    // the refusal says why, so a caller cannot mistake it for a pane that is not the board's.
    #[test]
    fn every_guarded_command_is_refused_on_windows_by_name() {
        let l = Launch::new(&["/x/agent", "mark", &n()], false).unwrap();
        assert_eq!(
            refresh("%3", &l, &n(), &l, true),
            Err(Refused::NotMeasuredOnWindows)
        );
        assert_eq!(
            retry("%3", &l, &n(), true),
            Err(Refused::NotMeasuredOnWindows)
        );
        assert_eq!(
            kill("%3", &l, &n(), true),
            Err(Refused::NotMeasuredOnWindows)
        );
        assert_eq!(
            Refused::NotMeasuredOnWindows.to_string(),
            "guarded pane commands are not measured on Windows rmux yet"
        );
        // Windows is named first, whatever else is wrong.
        assert_eq!(
            kill("t:0", &l, "bad", true),
            Err(Refused::NotMeasuredOnWindows)
        );
        #[cfg(not(windows))]
        assert!(refresh("%3", &l, &n(), &l, false).is_ok());
    }

    // A Windows build refuses every guarded command whatever its caller says: the refusal never rests on a flag.
    #[cfg(windows)]
    #[test]
    fn a_windows_build_refuses_even_when_told_it_is_not_windows() {
        let l = Launch::new(&["/x/agent", "mark", &n()], false).unwrap();
        assert_eq!(
            kill("%3", &l, &n(), false),
            Err(Refused::NotMeasuredOnWindows)
        );
        assert_eq!(
            refresh("%3", &l, &n(), &l, false),
            Err(Refused::NotMeasuredOnWindows)
        );
        assert_eq!(
            retry("%3", &l, &n(), false),
            Err(Refused::NotMeasuredOnWindows)
        );
    }
}

// The commands as built where the guard is measured: never on a Windows build, which refuses them all.
#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    fn nonce() -> String {
        format!("swn-{}", "e".repeat(32))
    }

    fn launch(v: &[&str]) -> Launch {
        Launch::new(v, false).unwrap()
    }

    #[test]
    fn a_refresh_and_a_kill_run_only_under_the_guard() {
        let n = nonce();
        let launched = launch(&["/x/agent", "mark", &n, "/s/specs/a.json"]);
        let next = launch(&["/x/agent", "mark", &n, "/s/specs/b.json"]);
        let guard = quote::guard(launched.line(), &n).unwrap();
        assert_eq!(
            refresh("%3", &launched, &n, &next, false).unwrap(),
            [
                "if-shell",
                "-F",
                "-t",
                "%3",
                guard.as_str(),
                &format!("respawn-pane -k -t %3 '{}'", next.line())
            ]
        );
        assert_eq!(
            kill("%3", &launched, &n, false).unwrap(),
            [
                "if-shell",
                "-F",
                "-t",
                "%3",
                guard.as_str(),
                "kill-pane -t %3"
            ]
        );
        assert_eq!(
            refresh("%3", &launched, "swn-bad", &next, false),
            Err(Refused::NotAToken)
        );
    }

    #[test]
    fn the_retry_needs_the_guard_and_a_pane_with_no_process() {
        let n = nonce();
        let launched = launch(&["/x/agent", "mark", &n]);
        let guard = quote::guard(launched.line(), &n).unwrap();
        assert_eq!(
            retry("%5", &launched, &n, false).unwrap(),
            [
                "if-shell",
                "-F",
                "-t",
                "%5",
                &format!("#{{&&:{guard},#{{pane_dead}}}}"),
                &format!("respawn-pane -k -t %5 '{}'", launched.line())
            ]
        );
        assert_eq!(retry("t:0", &launched, &n, false), Err(Refused::NotAPane));
        assert_eq!(
            retry("%5", &launched, "swn-x", false),
            Err(Refused::NotAToken)
        );
    }

    #[test]
    fn only_a_pane_is_ever_a_target() {
        assert!(pane_id("%0") && pane_id("%12"));
        for bad in ["", "%", "3", "%3a", "t:0", "=t", "%3;kill-server"] {
            assert!(!pane_id(bad), "{bad}");
        }
        let n = nonce();
        assert_eq!(
            kill("t:0", &launch(&["/x/agent", "mark", &n]), &n, false),
            Err(Refused::NotAPane)
        );
    }
}
