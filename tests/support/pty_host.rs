//! Whether a test process runs under a Claude Code pty host (`claude --bg-pty-host <socket> <cols> <rows> -- ...`).
//! Run from a background session, every verb that needs a pane refuses `background`, not `endpoint`, and removing a
//! variable cannot remove an ancestor; a test that is not about a background session accepts that answer only there.
//! Included by the entry tests through `#[path]`.
#![allow(dead_code)] // each crate that includes it uses part of it
use mux_agent::proc::Row;

// Rows above the test process read before giving up, as the binary's own walk caps its read.
const MAX_PARENTS: usize = 64;

/// Whether a row above `pid` in the table `row` answers (`pid` itself included) is a Claude client, by the product's
/// own recognizer, with the pty host's exact command line. The walk ends, unproven, at a row it cannot read, at a
/// parent that started after its child (a reused pid) and at the top of the tree.
pub fn below_pty_host_in(pid: u32, row: impl Fn(u32) -> Option<Row>) -> bool {
    let os = mux_agent::proc::host();
    let mut next = row(pid).filter(|r| r.start.is_some());
    for _ in 0..=MAX_PARENTS {
        let Some(at) = next else { return false };
        let exact = at
            .argv
            .as_deref()
            .is_some_and(mux_agent::caller::pty_host_argv);
        if exact && os.client_of(&at) == Some(mux_agent::parse::Client::Claude) {
            return true;
        }
        next = (at.ppid != 0)
            .then(|| row(at.ppid))
            .flatten()
            .filter(|parent| parent.start.is_some() && parent.start <= at.start);
    }
    false
}

/// What a verb outside any pane replies from this process: `expected` (`endpoint`), or, under a real pty host, the
/// binary's `background` refusal for `verb` exactly as it prints it, `text` for `-Text`. A test compares the actual
/// reply with this, never substitutes it.
pub fn outside_reply(
    expected: (i32, String, String),
    verb: &str,
    text: bool,
    nl: &str,
) -> (i32, String, String) {
    if !below_pty_host() {
        return expected;
    }
    // The binary's own path as it derives it (src/main.rs `exe`): canonical, and plain on Windows.
    let real = std::fs::canonicalize(env!("CARGO_BIN_EXE_mux-agent")).unwrap();
    let plain =
        mux_agent::util::plain_drive_path(real.to_str().unwrap(), mux_agent::state::root::HOST);
    let message = mux_agent::caller::background_message(std::path::Path::new(plain));
    let out = if text {
        format!("code: 1\ncheck: background\nmessage: {message}{nl}")
    } else {
        let reply = serde_json::json!({
            "ok": false, "verb": verb, "code": 1, "check": "background", "message": message
        });
        format!("{}{nl}", mux_agent::json::to_stdout(&reply))
    };
    (1, out, String::new())
}

/// `below_pty_host_in` for this test process, through the binary's own process table.
pub fn below_pty_host() -> bool {
    let os = mux_agent::proc::host();
    below_pty_host_in(std::process::id(), |pid| os.row(pid))
}
