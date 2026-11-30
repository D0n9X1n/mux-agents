//! A Claude Code background session: the client runs under Claude Code's daemon (`claude daemon run`, then
//! `claude --bg-pty-host <socket> <cols> <rows> -- <client> ...`, then the session), not in a tmux or rmux pane. The
//! person views it through a `claude` viewer in some pane, but the session's processes are never below that pane, so
//! nothing can be placed for it.

use std::path::Path;

use super::End;
use crate::ctx::Ctx;
use crate::error::Refusal;
use crate::parse::Client;
use crate::proc::Row;

/// The verbs that place or move a pane: an hc terminal proof that fails for them is asked about a background session.
const PLACING: [&str; 4] = ["sidebar", "spawn", "placement", "focus"];

/// Proven a background session, once the pane proof failed. `walked` is what that failed pane walk read and how it
/// ended; with none, the rows are read here, as that walk reads them (`super::climb`).
/// - A Claude Code pty host among the rows proves it: every row from the caller up to it was read and ordered.
/// - Else the job folder Claude Code's daemon gives the session proves it, only when the rows were read whole, to the
///   top of the tree, and hold no pane: a walk that stopped at a row it could not read proves nothing, so the pane
///   proof's own refusal stays.
/// - CLAUDE_CODE_CHILD_SESSION proves nothing: Claude Code sets it in every tool shell, a foreground session's too.
pub(crate) fn proven(ctx: &Ctx, walked: Option<(Vec<Row>, End)>) -> bool {
    let (rows, end) = walked.unwrap_or_else(|| super::climb(ctx, None));
    let job = ctx
        .env
        .get("CLAUDE_JOB_DIR")
        .is_some_and(|dir| !dir.is_empty());
    crossed(ctx, &rows) || (job && end == End::Top)
}

/// Whether any of `rows` is a Claude Code pty host.
pub(crate) fn crossed(ctx: &Ctx, rows: &[Row]) -> bool {
    rows.iter().any(|row| pty_host(ctx, row))
}

/// For a failed hc terminal proof (`herdr`) of a placing verb: `background` when the session is proven one, so a stale
/// HC_TERMINAL_ID the daemon passed on never hides it; any other refusal or verb is kept.
pub(crate) fn instead_of_herdr(ctx: &Ctx, verb: &str, refusal: Refusal) -> Refusal {
    if refusal.check == "herdr" && PLACING.contains(&verb) && proven(ctx, None) {
        return self::refusal(ctx);
    }
    refusal
}

/// A Claude client started exactly as Claude Code 2.1.326 starts its pty host:
/// `<claude> --bg-pty-host <socket> <cols> <rows> -- <client> ...`, the flag first (Claude Code reads it there only),
/// a socket that is no option, two decimal sizes and `--`. Any other shape, an unreadable command line or a process
/// that is no Claude client is none, so the old refusal stays.
fn pty_host(ctx: &Ctx, row: &Row) -> bool {
    row.argv.as_deref().is_some_and(pty_host_form) && ctx.os.client_of(row) == Some(Client::Claude)
}

/// The command line alone in the pty host's exact form (`pty_host`).
pub(crate) fn pty_host_form(argv: &[String]) -> bool {
    let size = |arg: &str| (1..=5).contains(&arg.len()) && arg.bytes().all(|b| b.is_ascii_digit());
    argv.len() > 6
        && argv[1] == "--bg-pty-host"
        && !argv[2].is_empty()
        && !argv[2].starts_with('-')
        && size(&argv[3])
        && size(&argv[4])
        && argv[5] == "--"
}

/// 1 `background`: names the cause and the step that gets the person a bar where they view the session.
pub(crate) fn refusal(ctx: &Ctx) -> Refusal {
    Refusal {
        code: 1,
        check: "background",
        message: message(&ctx.exe),
        reason: None,
        leftover: None,
        details: Default::default(),
    }
}

/// The cause, the command for a shell pane of the viewer's window quoted as that shell reads it (POSIX single
/// quotes; PowerShell's call operator and single quotes on Windows), and, last, the step from a chat.
pub(crate) fn message(exe: &Path) -> String {
    let path = exe.display().to_string();
    let step = if cfg!(windows) {
        format!(
            "run & '{}' sidebar from a PowerShell pane there",
            path.replace('\'', "''")
        )
    } else {
        format!(
            "run '{}' sidebar from a shell pane there",
            path.replace('\'', r"'\''")
        )
    };
    format!(
        "this Claude Code session runs in the background under its daemon, not in a tmux or rmux pane, so mux-agents \
         cannot place anything here. For the side bar in the window where you view this session, {step}, or run \
         /mux-agents:sidebar from a Claude session started in a tmux or rmux pane"
    )
}
