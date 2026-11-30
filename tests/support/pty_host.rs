//! Whether a test process runs under a Claude Code pty host (`claude --bg-pty-host <socket> <cols> <rows> -- ...`).
//! Run from a background session, every verb that needs a pane refuses `background`, not `endpoint`, and removing a
//! variable cannot remove an ancestor; a test that is not about a background session accepts that answer only there.
//! Included by the entry tests through `#[path]`.
#![allow(dead_code)] // each crate that includes it uses part of it
use mux_agent::proc::Row;

// Rows above the test process read before giving up, as the binary's own walk caps its read.
const MAX_PARENTS: usize = 64;

/// Whether a row above `pid` in the table `row` answers (`pid` itself included) is in the pty host's exact form.
/// The walk ends, unproven, at a row it cannot read and at the top of the tree.
pub fn below_pty_host_in(pid: u32, row: impl Fn(u32) -> Option<Row>) -> bool {
    let mut next = row(pid);
    for _ in 0..=MAX_PARENTS {
        let Some(at) = next else { return false };
        if at
            .argv
            .as_deref()
            .is_some_and(mux_agent::caller::pty_host_argv)
        {
            return true;
        }
        next = (at.ppid != 0).then(|| row(at.ppid)).flatten();
    }
    false
}

/// `below_pty_host_in` for this test process, through the binary's own process table.
pub fn below_pty_host() -> bool {
    let os = mux_agent::proc::host();
    below_pty_host_in(std::process::id(), |pid| os.row(pid))
}
