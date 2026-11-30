//! A Claude Code background session: the client runs under Claude Code's daemon (`claude daemon run`, then
//! `claude --bg-pty-host <socket>`, then the session), not in a tmux or rmux pane. The person views it through a
//! `claude` viewer in some pane, but the session's processes are never below that pane, so nothing can be placed
//! for it. Only asked once the pane proof failed, so a caller proven below its pane is never one.

use crate::ctx::Ctx;
use crate::error::Refusal;
use crate::parse::Client;
use crate::proc::Row;

/// Proven a background session: the job folder Claude Code's daemon gives the session is set, or the caller's own
/// ancestry reaches a Claude Code pty host. `walked` is what a failed pane walk already read; with none, the rows are
/// read here, as that walk reads them (`super::climb`). A row that cannot be read ends the ancestry unproven, so an
/// unreadable table keeps the pane proof's own refusal. CLAUDE_CODE_CHILD_SESSION names no background: Claude Code
/// sets it in every tool shell, a foreground session's too.
pub(crate) fn proven(ctx: &Ctx, walked: Option<Vec<Row>>) -> bool {
    if ctx
        .env
        .get("CLAUDE_JOB_DIR")
        .is_some_and(|dir| !dir.is_empty())
    {
        return true;
    }
    let rows = walked.unwrap_or_else(|| super::climb(ctx, None).0);
    rows.iter().any(|row| pty_host(ctx, row))
}

/// A Claude client whose own arguments, before any `--`, hold `--bg-pty-host`. An unreadable command line is none.
fn pty_host(ctx: &Ctx, row: &Row) -> bool {
    let flagged = row.argv.as_ref().is_some_and(|argv| {
        argv.iter()
            .skip(1)
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "--bg-pty-host")
    });
    flagged && ctx.os.client_of(row) == Some(Client::Claude)
}

/// 1 `background`: names the cause, the step that gets the person a bar where they view the session, and, last, the
/// next step from a chat: `/mux-agents:sidebar` from a Claude session started in a pane.
pub(crate) fn refusal(ctx: &Ctx) -> Refusal {
    Refusal {
        code: 1,
        check: "background",
        message: format!(
            "this Claude Code session runs in the background under its daemon, not in a tmux or rmux pane, so \
             mux-agents cannot place anything here. For the side bar in the window where you view this session, run \
             `\"{}\" sidebar` from a shell pane there. Otherwise, run `/mux-agents:sidebar` from a Claude session \
             started in a tmux or rmux pane.",
            ctx.exe.display()
        ),
        reason: None,
        leftover: None,
        details: Default::default(),
    }
}
