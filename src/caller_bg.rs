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

/// The verbs that place or move a pane.
pub(crate) const PLACING: [&str; 4] = ["sidebar", "spawn", "placement", "focus"];

/// Proven a background session, once the pane proof failed. `walked` is what that failed pane walk read and how it
/// ended; with none (no walk had a pane to look for), the rows are read here as that walk reads them, up to the pane
/// the pane variables name (`before_pane`).
/// - A Claude Code pty host in its exact form among the rows proves it.
/// - Else the job folder Claude Code's daemon gives the session proves it, only for a walk that had the pane and read
///   every row to the top of the tree, each one plain, without meeting it. Any other walk proves nothing, so the pane
///   proof's own refusal stays.
/// - CLAUDE_CODE_CHILD_SESSION proves nothing: Claude Code sets it in every tool shell, a foreground session's too.
pub(crate) fn proven(ctx: &Ctx, walked: Option<(Vec<Row>, End)>) -> bool {
    let Some((rows, end)) = walked else {
        return crossed(ctx, &before_pane(ctx));
    };
    let job = ctx
        .env
        .get("CLAUDE_JOB_DIR")
        .is_some_and(|dir| !dir.is_empty());
    crossed(ctx, &rows) || (job && end == End::Top && rows.iter().all(plain))
}

/// The caller's row and its parents, read as the pane walk reads them, up to and including the first child of the
/// server the pane variables name (that server's pane process): a caller in a pane is never judged by what runs above
/// that pane. With no such server, every row up to the cap or the top of the tree.
fn before_pane(ctx: &Ctx) -> Vec<Row> {
    let mut rows = super::climb(ctx, None).0;
    let server = crate::mux::endpoint(&ctx.env, crate::state::root::HOST).map(|e| e.server_pid);
    if let Some(at) = rows.iter().position(|row| Some(row.ppid) == server) {
        rows.truncate(at + 1);
    }
    rows
}

/// Whether any of `rows` is a Claude Code pty host.
fn crossed(ctx: &Ctx, rows: &[Row]) -> bool {
    rows.iter().any(|row| pty_host(ctx, row))
}

/// A row whose command line was read and holds no `--bg-pty-host` in any position or form. Read means at least one
/// word that is not empty, whatever the OS reader answered: an empty command line (Windows answers one for a
/// zero-length line) or one of only empty strings (Linux for a lone NUL, Windows for a line of blanks) says nothing
/// about what runs, so it is unreadable. A foreground command line that only holds that flag is not plain either: the
/// cost of never proving a pane through an unknown host.
pub(crate) fn plain(row: &Row) -> bool {
    row.argv
        .as_deref()
        .filter(|argv| argv.iter().any(|arg| !arg.is_empty()))
        .is_some_and(|argv| {
            !argv
                .iter()
                .any(|arg| arg == "--bg-pty-host" || arg.starts_with("--bg-pty-host="))
        })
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

/// `text` as one PowerShell single-quoted string. PowerShell ends such a string at any of five marks, ' and the
/// typographic ‘ ’ ‚ ‛, so each one inside is doubled.
pub(crate) fn powershell_quoted(text: &str) -> String {
    const MARKS: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'];
    let mut out = String::from("'");
    for ch in text.chars() {
        out.push(ch);
        if MARKS.contains(&ch) {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// The cause, the command for a shell pane of the viewer's window quoted as that shell reads it (POSIX single
/// quotes; PowerShell's call operator and single quotes on Windows), and, last, the step from a chat.
pub(crate) fn message(exe: &Path) -> String {
    let path = exe.display().to_string();
    let step = if cfg!(windows) {
        format!(
            "run & {} sidebar from a PowerShell pane there",
            powershell_quoted(&path)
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
