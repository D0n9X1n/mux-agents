//! The caller: its pane, its server's identity and its nearest Claude or Copilot client (MuxAgents.ps1:357-421).

use crate::ctx::Ctx;
use crate::error::{Refusal, Res};
use crate::parse::Client;
use crate::proc::Row;

#[path = "caller_bg.rs"]
mod bg;
#[path = "caller_hc.rs"]
pub(crate) mod hc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Agent,
    Human,
}

/// The caller's client process: its start read through an open handle, after the walk listed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub pid: u32,
    pub start: i64,
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub kind: Kind,
    pub client: Option<Client>,
    pub agent: Option<Agent>,
    /// The walked rows, caller first and pane or core terminal process last; argv stays in memory.
    pub chain: Vec<Row>,
    pub pane: String,
    pub window: String,
    pub session: String,
    pub server_pid: u32,
    pub server_start: i64,
    pub socket: String,
    pub server_key: String,
    pub agent_tag: String,
    /// The member id proven through the caller's own hc terminal (its `mux.id`, labels, generation and life), none
    /// for a caller proven by its pane. Such a member is itself whichever pane shows it (phase 1c).
    pub member: Option<String>,
    /// A terminal identity whose D1 proof failed: never `member`; only `resolve_tree` returns it.
    pub candidate: Option<String>,
    /// The caller's view, `(pane, window)`: a pane caller's own; a proven member's only while its active
    /// generation's view is presented and its multiplexer server is live (proof-0b K2). None: views are down.
    pub presentation: Option<(String, String)>,
    /// reentry-6a E0: the team anchor this caller's state lives at (set by `scope::admit` for a person in a team's
    /// proven view, by `scope::present` for a member). `None` keeps the caller's own server key and session.
    pub anchor: Option<Anchor>,
}

/// reentry-6a E0: a team's anchor, the server key and session its state stays at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    pub key: String,
    pub session: String,
}

const PROBE: &str = "#{pid}|#{pane_pid}|#{session_id}|#{window_id}|#{@agent-id}";
// Rows above the caller the walk may read before it gives up on reaching the pane.
const MAX_PARENTS: usize = 64;

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// `^%\d+$`; `$` also allowed one final LF in .NET, but a pane id never ends in one, so it is refused.
fn pane_id(pane: &str) -> bool {
    pane.strip_prefix('%').is_some_and(digits)
}

struct Probe<'a> {
    server_pid: &'a str,
    pane_pid: u32,
    session: &'a str,
    window: &'a str,
    tag: &'a str,
}

/// `^(\d+)\|(\d+)\|(\$\d+)\|(@\d+)\|(.*)$` after trailing CR and LF are cut: the tag runs to the end and may
/// hold bars but no LF.
fn probe_row(stdout: &str) -> Option<Probe<'_>> {
    let line = stdout.trim_end_matches(['\r', '\n']);
    let mut parts = line.splitn(5, '|');
    let (server_pid, pane_pid, session, window, tag) = (
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
    );
    let marked = |text: &str, mark: char| text.strip_prefix(mark).is_some_and(digits);
    if !digits(server_pid)
        || !digits(pane_pid)
        || !marked(session, '$')
        || !marked(window, '@')
        || tag.contains('\n')
    {
        return None;
    }
    Some(Probe {
        server_pid,
        pane_pid: pane_pid.parse().ok()?,
        session,
        window,
        tag,
    })
}

fn endpoint_refusal(message: &str) -> Refusal {
    Refusal {
        code: 1,
        check: "endpoint",
        message: message.into(),
        reason: None,
        leftover: None,
        details: Default::default(),
    }
}

fn caller_refusal(code: u8, message: &str) -> Refusal {
    Refusal {
        code,
        check: "caller",
        message: message.into(),
        reason: None,
        leftover: None,
        details: Default::default(),
    }
}

/// Every verb but the tree verbs, on every resolution: a candidate refuses 2 `tagged`, so no handler ever falls back to
/// pane identity for it (view.rs `own_agent`, mailbox reads).
pub fn resolve(ctx: &Ctx) -> Res<Caller> {
    resolve_as(ctx, false)
}

/// Refuses 1 `endpoint` for an unusable endpoint, pane or probe, 1 `caller` when the caller is not below its pane
/// or its agent's start is unreadable or changed, and 2 `caller` for a non-shell in between.
pub fn resolve_tree(ctx: &Ctx) -> Res<Caller> {
    resolve_as(ctx, true)
}

/// reentry-6a E2: `up` needs only person proof, never the index.
pub fn resolve_person(ctx: &Ctx) -> Res<Caller> {
    unadmitted(ctx, false)
}

/// Every resolution but `up`'s admits a person through the team indexes (reentry-6a E2).
fn resolve_as(ctx: &Ctx, tree: bool) -> Res<Caller> {
    let mut c = unadmitted(ctx, tree)?;
    crate::agents::scope::admit(ctx, &mut c)?;
    Ok(c)
}

/// `tree`: a candidate is returned for the tree verbs to prove again under the team lock; otherwise it refuses 2
/// `tagged` before any multiplexer is made or called.
fn unadmitted(ctx: &Ctx, tree: bool) -> Res<Caller> {
    if hc::applies(ctx) {
        let c = hc::resolve(ctx)?;
        if c.candidate.is_some() && !tree {
            return Err(crate::agents::tree::tagged());
        }
        // 4to6 item 1, PM call 9: nothing is built here; a verb that needs the multiplexer reaches exactly this server.
        *ctx.member_mux.borrow_mut() = match c.presentation {
            Some(_) => crate::mux::MemberMux::Live(
                crate::mux::Endpoint {
                    socket: c.socket.clone(),
                    server_pid: c.server_pid,
                },
                c.server_start,
            ),
            None => crate::mux::MemberMux::Down,
        };
        return Ok(c);
    }
    // Unproven below a pane, a Claude Code background session is named as one: its pane variables, if any, are
    // stale or not its own.
    let Proof {
        endpoint,
        pane,
        window,
        session,
        tag,
        server_start,
        chain,
    } = pane_proof(ctx).map_err(|failed| {
        let (refusal, walked) = *failed;
        if bg::proven(ctx, walked) {
            bg::refusal(ctx)
        } else {
            refusal
        }
    })?;
    let server_key = crate::util::sha256_hex(format!(
        "{}|{}|{server_start}",
        endpoint.socket, endpoint.server_pid
    ))[..16]
        .to_string();
    // The nearest row above the caller that is a client is the agent; only shells may run in between (for a
    // human, up to and including the pane).
    let found = chain
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(index, row)| ctx.os.client_of(row).map(|client| (index, client)));
    let last = found.map_or(chain.len() - 1, |(index, _)| index - 1);
    if !chain[1..=last].iter().all(|row| ctx.os.is_shell(row)) {
        return Err(caller_refusal(2, "caller runs under a non-shell process"));
    }
    let agent = match found {
        None => None,
        Some((index, _)) => {
            let row = &chain[index];
            let opened = ctx
                .os
                .open(row.pid)
                .ok_or_else(|| caller_refusal(1, "agent start is unreadable"))?;
            // A start other than the listed one is a pid reused after the walk read it.
            if !row
                .start
                .is_some_and(|listed| ctx.os.same_start(opened.start, listed))
            {
                return Err(caller_refusal(1, "agent process changed"));
            }
            Some(Agent {
                pid: row.pid,
                start: opened.start,
                path: row.path.clone(),
            })
        }
    };
    Ok(Caller {
        kind: if agent.is_some() {
            Kind::Agent
        } else {
            Kind::Human
        },
        client: found.map(|(_, client)| client),
        agent,
        chain,
        presentation: Some((pane.clone(), window.clone())),
        pane,
        window,
        session,
        server_pid: endpoint.server_pid,
        server_start,
        socket: endpoint.socket,
        server_key,
        agent_tag: tag,
        member: None,
        candidate: None,
        anchor: None,
    })
}

/// What proves a caller below its pane: its endpoint, the probe's answer, the server's start and the walk.
struct Proof {
    endpoint: crate::mux::Endpoint,
    pane: String,
    window: String,
    session: String,
    tag: String,
    server_start: i64,
    chain: Vec<Row>,
}

/// Refuses 1 `endpoint` for an unusable endpoint, pane or probe and 1 `caller` when the caller is not below its pane;
/// a walk that ran and failed gives back the rows it read and how it ended, so nothing reads them again.
fn pane_proof(ctx: &Ctx) -> Result<Proof, Unproven> {
    let unwalked = |refusal| Box::new((refusal, None));
    let not_inside = || endpoint_refusal(&crate::mux::not_inside(crate::mux::env_kind(&ctx.env)));
    let endpoint = crate::mux::endpoint(&ctx.env, crate::state::root::HOST)
        .ok_or_else(not_inside)
        .map_err(unwalked)?;
    let pane = ctx.env.get("TMUX_PANE").unwrap_or("");
    if !pane_id(pane) {
        return Err(unwalked(not_inside()));
    }
    // rmux 0.10.0 answers a probe of a gone pane with exit 0 and empty fields, so the row itself is validated.
    // A typed refusal from connecting or a timeout keeps its own message.
    let out = crate::mux::native(ctx, &["display-message", "-p", "-t", pane, PROBE], true)
        .map_err(unwalked)?;
    let probe = (out.code == 0)
        .then(|| probe_row(&out.stdout))
        .flatten()
        .ok_or_else(|| {
            let name = crate::mux::in_use(ctx);
            unwalked(endpoint_refusal(&format!("{name} endpoint did not answer")))
        })?;
    // Compared as numbers: the endpoint's pid is already a number, and leading zeros name the same process.
    let name = crate::mux::in_use(ctx);
    if probe.server_pid.parse::<u32>().ok() != Some(endpoint.server_pid) {
        return Err(unwalked(endpoint_refusal(&format!(
            "{name} server changed"
        ))));
    }
    // A restarted server can reuse the socket and pid, so the key includes its exact start.
    let server_start = ctx
        .os
        .open(endpoint.server_pid)
        .map(|opened| opened.start)
        .ok_or_else(|| {
            unwalked(endpoint_refusal(&format!(
                "{name} server start is unreadable"
            )))
        })?;
    let (chain, end) = climb(ctx, Some(probe.pane_pid));
    // A pane proof needs every row up to the pane read whole, none of them a pty host in any form: a daemon started
    // from that pane's shell has the pane above it too. A row that is not plain ends as a walk that is lost.
    let end = match end == End::Pane && !chain.iter().all(bg::plain) {
        true => End::Lost,
        false => end,
    };
    if end != End::Pane {
        let refusal = caller_refusal(1, &format!("caller is not below its {name} pane"));
        return Err(Box::new((refusal, Some((chain, end)))));
    }
    Ok(Proof {
        pane: pane.to_string(),
        window: probe.window.to_string(),
        session: probe.session.to_string(),
        tag: probe.tag.to_string(),
        endpoint,
        server_start,
        chain,
    })
}

/// The caller's own row, then up to 64 parents, one row read each, ending at the pane. A parent that started
/// after its child is a reused pid and ends the walk, as does a missing row or one without a start (it cannot be
/// ordered); a cycle ends at the cap.
fn walk(ctx: &Ctx, pane_pid: u32) -> Res<Vec<Row>> {
    let (chain, end) = climb(ctx, Some(pane_pid));
    if end == End::Pane {
        return Ok(chain);
    }
    let name = crate::mux::in_use(ctx);
    Err(caller_refusal(
        1,
        &format!("caller is not below its {name} pane"),
    ))
}

/// A failed pane proof: its refusal, and the rows a walk that ran read with how it ended (none when no walk ran).
type Unproven = Box<(Refusal, Option<(Vec<Row>, End)>)>;

/// How a climb ended: at the pane, at the top of the process tree (a row with no parent, every row up to it read and
/// ordered), or lost (a row missing, unreadable or started after its child, or the cap reached).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Pane,
    Top,
    Lost,
}

/// `walk`'s rows and how they ended; with no pane, every row it can order, up to the cap.
fn climb(ctx: &Ctx, pane_pid: Option<u32>) -> (Vec<Row>, End) {
    let mut chain = Vec::new();
    let mut next = ctx.os.row(ctx.pid).filter(|row| row.start.is_some());
    while let Some(row) = next {
        let (pid, ppid, start) = (row.pid, row.ppid, row.start);
        chain.push(row);
        if Some(pid) == pane_pid {
            return (chain, End::Pane);
        }
        if ppid == 0 {
            return (chain, End::Top);
        }
        if chain.len() > MAX_PARENTS {
            break;
        }
        // Both starts are known here, so the comparison is between numbers.
        next = ctx
            .os
            .row(ppid)
            .filter(|parent| parent.start.is_some() && parent.start <= start);
    }
    (chain, End::Lost)
}

/// The text of the `background` refusal for the binary at `exe`: the tests that run the entry from a Claude Code
/// background session expect it.
pub fn background_message(exe: &std::path::Path) -> String {
    bg::message(exe)
}

/// Whether `argv` is in the exact form Claude Code starts its pty host with; the entry tests use it to tell whether they
/// themselves run under one.
pub fn pty_host_argv(argv: &[String]) -> bool {
    bg::pty_host_form(argv)
}

/// For `sidebar`, `spawn`, `placement` and `focus`: 1 `background` when the caller's own rows, read from the process
/// table alone, reach a Claude Code pty host. The entry asks before an hc terminal proof and in place of a sandbox
/// refusal, so a stale HC_TERMINAL_ID or a leaked SANDBOX_RUNTIME never hides the step.
pub(crate) fn background_first(ctx: &Ctx, verb: &str) -> Res<()> {
    match bg::PLACING.contains(&verb) && bg::proven(ctx, None) {
        true => Err(bg::refusal(ctx)),
        false => Ok(()),
    }
}

/// A failed hc terminal proof (`herdr`) of a placing verb, or `background` in its place (`background_first`).
pub(crate) fn instead_of_herdr(ctx: &Ctx, verb: &str, refusal: Refusal) -> Refusal {
    match refusal.check == "herdr" {
        true => background_first(ctx, verb).err().unwrap_or(refusal),
        false => refusal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctx::Env;
    use crate::testing::{self, Fakes};

    // The fakes' own pid is the caller.
    const CALLER: u32 = 4242;
    const SHELL: u32 = 170;
    const CLAUDE: u32 = 150;
    const PANE: u32 = 100;
    const SERVER: u32 = 900;
    const SERVER_START: i64 = 123_456_789;

    fn socket() -> &'static str {
        if cfg!(windows) {
            r"\\.\pipe\rmux-me"
        } else {
            "/tmp/rmux-501/main"
        }
    }

    fn human() -> Fakes {
        human_with_probe(0, "900|100|$3|@1|\n")
    }

    // caller 4242 > shell 170 > claude 150 > pane 100.
    fn agent() -> Fakes {
        let fakes = Fakes::default();
        fakes.process(testing::row(SERVER, 1, SERVER_START));
        fakes.process(testing::row(PANE, SERVER, 1000));
        fakes.process(testing::row(CLAUDE, PANE, 1500));
        fakes.process(testing::row(SHELL, CLAUDE, 1700));
        fakes.process(testing::row(CALLER, SHELL, 2000));
        fakes.shell(PANE);
        fakes.shell(SHELL);
        fakes.client(CLAUDE, Client::Claude);
        fakes.mux_rule("display-message", 0, "900|100|$3|@1|tag-7\r\n", "");
        fakes
    }

    fn env(pane: &str) -> Env {
        Env::from_pairs([
            ("TMUX", format!("{},{SERVER},0", socket())),
            ("TMUX_PANE", pane.to_string()),
        ])
    }

    fn run(fakes: &Fakes) -> Res<Caller> {
        let mut ctx = fakes.ctx();
        ctx.env = env("%1");
        resolve(&ctx)
    }

    fn outcome(result: Res<Caller>) -> String {
        match result {
            Ok(caller) => format!("{:?}", caller.kind),
            Err(r) => format!("{} {} {}", r.code, r.check, r.message),
        }
    }

    fn chain(caller: &Caller) -> Vec<u32> {
        caller.chain.iter().map(|row| row.pid).collect()
    }

    #[test]
    fn pane_not_percent_n_refuses_endpoint() {
        for pane in ["", "1", "%", "%1a", "%-1", " %1", "%1\n", "$1"] {
            let fakes = human();
            let mut ctx = fakes.ctx();
            ctx.env = env(pane);
            assert_eq!(
                outcome(resolve(&ctx)),
                "1 endpoint not inside a tmux pane",
                "{pane:?}"
            );
            assert!(fakes.mux_calls().is_empty(), "{pane:?}");
        }
        // The variable the endpoint came from names the multiplexer; no endpoint at all names both.
        for (var, value, name) in [
            ("RMUX", format!("{},{SERVER},0", socket()), "an rmux"),
            ("RMUX", "relative,1,0".into(), "an rmux"),
            ("TMUX", "relative,1,0".into(), "a tmux"),
            ("TMUX", String::new(), "a tmux or rmux"),
        ] {
            let fakes = human();
            let mut ctx = fakes.ctx();
            ctx.env = Env::from_pairs([(var, value.clone()), ("TMUX_PANE", "x".into())]);
            assert_eq!(
                outcome(resolve(&ctx)),
                format!("1 endpoint not inside {name} pane"),
                "{var}={value:?}"
            );
        }
        let fakes = human();
        let mut ctx = fakes.ctx();
        ctx.env = Env::from_pairs([("TMUX_PANE", "%1")]);
        assert_eq!(
            outcome(resolve(&ctx)),
            "1 endpoint not inside a tmux or rmux pane"
        );
    }

    #[test]
    fn refusals_name_the_connected_mux() {
        // The multiplexer that answered, not the variable: rmux under TMUX is rmux.
        let failed = human_with_probe(1, "900|100|$3|@1|\n");
        failed.mux_kind(crate::mux::Kind::Rmux);
        assert_eq!(
            outcome(run(&failed)),
            "1 endpoint rmux endpoint did not answer"
        );
        let other_pane = human_with_probe(0, "900|50|$3|@1|\n");
        other_pane.mux_kind(crate::mux::Kind::Rmux);
        assert_eq!(
            outcome(run(&other_pane)),
            "1 caller caller is not below its rmux pane"
        );
        let changed = human_with_probe(0, "901|100|$3|@1|\n");
        changed.mux_kind(crate::mux::Kind::Rmux);
        assert_eq!(outcome(run(&changed)), "1 endpoint rmux server changed");
        let unreadable = human();
        unreadable.opens(SERVER, &[None]);
        unreadable.mux_kind(crate::mux::Kind::Rmux);
        assert_eq!(
            outcome(run(&unreadable)),
            "1 endpoint rmux server start is unreadable"
        );
    }

    #[test]
    fn probe_bad_row_refuses_endpoint() {
        // rmux 0.10.0 answers a probe of a gone pane with exit 0 and empty fields (Tests.ps1:529-555).
        for row in [
            "",
            "\n",
            "||||\n",
            "900||||\n",
            "900|||@1|\n",
            "900|100|3|@1|",
            "900|100|$|@1|",
            "900|100|$3|1|",
            "900|100|$3|@|",
            "900|x|$3|@1|",
            "900||$3|@1|",
            "|100|$3|@1|",
            "x900|100|$3|@1|",
            "900|100|$3|@1",
            "900|100|$3|@1|\nextra",
            "900|99999999999|$3|@1|",
        ] {
            let fakes = human_with_probe(0, row);
            assert_eq!(
                outcome(run(&fakes)),
                "1 endpoint tmux endpoint did not answer",
                "{row:?}"
            );
        }
        let failed = human_with_probe(1, "900|100|$3|@1|\n");
        assert_eq!(
            outcome(run(&failed)),
            "1 endpoint tmux endpoint did not answer"
        );
        // The probe is the one pinned call, and a tag keeps everything after the fourth bar.
        let fakes = human_with_probe(0, "900|100|$3|@1|a|b\n");
        let caller = run(&fakes).unwrap();
        assert_eq!(caller.agent_tag, "a|b");
        assert_eq!(
            fakes.mux_calls(),
            [vec![
                "-N",
                "display-message",
                "-p",
                "-t",
                "%1",
                "#{pid}|#{pane_pid}|#{session_id}|#{window_id}|#{@agent-id}"
            ]]
        );
    }

    // caller 4242 > shell 170 > pane 100 (a shell), served by 900; the probe of pane %1 answers `stdout`.
    fn human_with_probe(code: i32, stdout: &str) -> Fakes {
        let fakes = Fakes::default();
        fakes.process(testing::row(SERVER, 1, SERVER_START));
        fakes.process(testing::row(PANE, SERVER, 1000));
        fakes.process(testing::row(SHELL, PANE, 1700));
        fakes.process(testing::row(CALLER, SHELL, 2000));
        fakes.shell(PANE);
        fakes.shell(SHELL);
        fakes.mux_rule("display-message", code, stdout, "");
        fakes
    }

    #[test]
    fn server_pid_changed_refuses() {
        let fakes = human_with_probe(0, "901|100|$3|@1|\n");
        assert_eq!(outcome(run(&fakes)), "1 endpoint tmux server changed");
    }

    #[test]
    fn server_start_unreadable_refuses() {
        let fakes = human();
        fakes.opens(SERVER, &[None]);
        assert_eq!(
            outcome(run(&fakes)),
            "1 endpoint tmux server start is unreadable"
        );
    }

    #[test]
    fn server_key_matches_0_1_0_vector() {
        // Independent sha256 (shasum -a 256) of "<socket>|900|123456789".
        let want = if cfg!(windows) {
            "41983d1a5c820c41"
        } else {
            "f939c567531fd0d4"
        };
        let caller = run(&human()).unwrap();
        assert_eq!(caller.server_key, want);
        assert_eq!(
            (
                caller.server_pid,
                caller.server_start,
                caller.socket.as_str()
            ),
            (SERVER, SERVER_START, socket())
        );
    }

    #[test]
    fn not_below_pane_refuses_caller_1() {
        // The pane's row missing, the caller's own row missing, or a pane that is not an ancestor.
        let no_pane = Fakes::default();
        no_pane.process(testing::row(SERVER, 1, SERVER_START));
        no_pane.process(testing::row(SHELL, PANE, 1700));
        no_pane.process(testing::row(CALLER, SHELL, 2000));
        no_pane.shell(SHELL);
        no_pane.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        let no_caller = Fakes::default();
        no_caller.process(testing::row(SERVER, 1, SERVER_START));
        no_caller.process(testing::row(PANE, SERVER, 1000));
        no_caller.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        let other_pane = human_with_probe(0, "900|50|$3|@1|\n");
        other_pane.process(testing::row(50, 4, 500));
        for fakes in [no_pane, no_caller, other_pane] {
            assert_eq!(
                outcome(run(&fakes)),
                "1 caller caller is not below its tmux pane"
            );
        }
    }

    #[test]
    fn non_shell_between_refuses_caller_2() {
        let not_shell = "2 caller caller runs under a non-shell process";
        // A non-shell between a human caller and its pane, or the pane itself.
        let fakes = Fakes::default();
        fakes.process(testing::row(SERVER, 1, SERVER_START));
        fakes.process(testing::row(PANE, SERVER, 1000));
        fakes.process(testing::row(SHELL, PANE, 1700));
        fakes.process(testing::row(CALLER, SHELL, 2000));
        fakes.shell(PANE);
        fakes.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        assert_eq!(outcome(run(&fakes)), not_shell);
        let pane_not_shell = Fakes::default();
        pane_not_shell.process(testing::row(SERVER, 1, SERVER_START));
        pane_not_shell.process(testing::row(PANE, SERVER, 1000));
        pane_not_shell.process(testing::row(SHELL, PANE, 1700));
        pane_not_shell.process(testing::row(CALLER, SHELL, 2000));
        pane_not_shell.shell(SHELL);
        pane_not_shell.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        assert_eq!(outcome(run(&pane_not_shell)), not_shell);
        // Between the caller and its agent only shells may run; above the agent anything may.
        let fakes = Fakes::default();
        fakes.process(testing::row(SERVER, 1, SERVER_START));
        fakes.process(testing::row(PANE, SERVER, 1000));
        fakes.process(testing::row(CLAUDE, PANE, 1500));
        fakes.process(testing::row(SHELL, CLAUDE, 1700));
        fakes.process(testing::row(CALLER, SHELL, 2000));
        fakes.client(CLAUDE, Client::Claude);
        fakes.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        assert_eq!(outcome(run(&fakes)), not_shell);
        fakes.shell(SHELL);
        let caller = run(&fakes).unwrap();
        assert_eq!(
            (caller.kind, caller.client, chain(&caller)),
            (
                Kind::Agent,
                Some(Client::Claude),
                vec![CALLER, SHELL, CLAUDE, PANE]
            )
        );
        // The caller's own row is neither checked nor an agent.
        let fakes = human();
        fakes.client(CALLER, Client::Copilot);
        assert_eq!(outcome(run(&fakes)), "Human");
    }

    #[test]
    fn walk_stops_at_reused_parent() {
        // A parent that started after its child is a reused pid; one that started in the same tick is the parent.
        let later = Fakes::default();
        later.process(testing::row(SERVER, 1, SERVER_START));
        later.process(testing::row(PANE, SERVER, 1701));
        later.process(testing::row(SHELL, PANE, 1700));
        later.process(testing::row(CALLER, SHELL, 2000));
        later.shell(PANE);
        later.shell(SHELL);
        later.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        assert_eq!(
            outcome(run(&later)),
            "1 caller caller is not below its tmux pane"
        );
        let same = Fakes::default();
        same.process(testing::row(SERVER, 1, SERVER_START));
        same.process(testing::row(PANE, SERVER, 1700));
        same.process(testing::row(SHELL, PANE, 1700));
        same.process(testing::row(CALLER, SHELL, 2000));
        same.shell(PANE);
        same.shell(SHELL);
        same.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        assert_eq!(outcome(run(&same)), "Human");
    }

    #[test]
    fn walk_unknown_start_is_unreadable() {
        // A row listed without a start cannot be ordered against its child, so it ends the walk like a missing one.
        let shell = human();
        shell.process(testing::unknown_start(SHELL, PANE));
        let own = human();
        own.process(testing::unknown_start(CALLER, SHELL));
        let pane = human();
        pane.process(testing::unknown_start(PANE, SERVER));
        // The fakes answer the first listed row of a pid, so the unknown one goes first.
        for fakes in [shell, own, pane] {
            fakes.prefer_last();
            assert_eq!(
                outcome(run(&fakes)),
                "1 caller caller is not below its tmux pane"
            );
        }
    }

    #[test]
    fn walk_stops_at_reused_intermediate_parent() {
        // caller > 171 > shell 170 > pane: a shell that started after its child 171 is a reused pid, even though it
        // is not the pane.
        let build = |shell_start: i64| {
            let fakes = Fakes::default();
            fakes.process(testing::row(SERVER, 1, SERVER_START));
            fakes.process(testing::row(PANE, SERVER, 1000));
            fakes.process(testing::row(SHELL, PANE, shell_start));
            fakes.process(testing::row(171, SHELL, 1800));
            fakes.process(testing::row(CALLER, 171, 2000));
            for pid in [PANE, SHELL, 171] {
                fakes.shell(pid);
            }
            fakes.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
            fakes
        };
        assert_eq!(
            outcome(run(&build(1801))),
            "1 caller caller is not below its tmux pane"
        );
        assert_eq!(outcome(run(&build(1800))), "Human");
    }

    #[test]
    fn nearest_client_is_the_agent() {
        // caller > shell > claude 150 > copilot 120 > pane: the nearest client is the agent; above it anything may run.
        let fakes = Fakes::default();
        fakes.process(testing::row(SERVER, 1, SERVER_START));
        fakes.process(testing::row(PANE, SERVER, 1000));
        fakes.process(testing::row(120, PANE, 1200));
        fakes.process(testing::row(CLAUDE, 120, 1500));
        fakes.process(testing::row(SHELL, CLAUDE, 1700));
        fakes.process(testing::row(CALLER, SHELL, 2000));
        fakes.shell(SHELL);
        fakes.client(CLAUDE, Client::Claude);
        fakes.client(120, Client::Copilot);
        fakes.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        let caller = run(&fakes).unwrap();
        assert_eq!(
            (caller.client, caller.agent.as_ref().map(|a| a.pid)),
            (Some(Client::Claude), Some(CLAUDE))
        );
        assert_eq!(chain(&caller), [CALLER, SHELL, CLAUDE, 120, PANE]);
    }

    // caller > `hops` shells > pane.
    fn tall(hops: u32) -> Fakes {
        let fakes = Fakes::default();
        fakes.process(testing::row(SERVER, 1, SERVER_START));
        fakes.process(testing::row(PANE, SERVER, 1000));
        fakes.shell(PANE);
        let mut parent = PANE;
        for index in 1..=hops {
            fakes.process(testing::row(1000 + index, parent, 1000 + i64::from(index)));
            fakes.shell(1000 + index);
            parent = 1000 + index;
        }
        fakes.process(testing::row(CALLER, parent, 5000));
        fakes.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        fakes
    }

    #[test]
    fn walk_stops_after_64_parents_refuses_caller_1() {
        // Tests.ps1:593: 64 rows above the caller reach the pane; 65 do not.
        assert_eq!(outcome(run(&tall(63))), "Human");
        let fakes = tall(64);
        assert_eq!(
            outcome(run(&fakes)),
            "1 caller caller is not below its tmux pane"
        );
        // One row per ancestor and never the whole table.
        let calls = fakes.os_calls();
        assert!(!calls.iter().any(|c| c == "table"), "{calls:?}");
        let rows = calls.iter().filter(|c| c.starts_with("row ")).count();
        assert!(rows <= 66, "{rows} row reads");
    }

    #[test]
    fn walk_cycle_terminates_refuses_caller_1() {
        // Tests.ps1:607: two rows that are each other's parent, started in the same tick.
        let fakes = Fakes::default();
        fakes.process(testing::row(SERVER, 1, SERVER_START));
        fakes.process(testing::row(PANE, SERVER, 1000));
        fakes.process(testing::row(300, 301, 2000));
        fakes.process(testing::row(301, 300, 2000));
        fakes.process(testing::row(CALLER, 300, 2000));
        fakes.shell(300);
        fakes.shell(301);
        fakes.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        assert_eq!(
            outcome(run(&fakes)),
            "1 caller caller is not below its tmux pane"
        );
    }

    #[test]
    fn agent_start_changed_refuses() {
        let fakes = agent();
        let caller = run(&fakes).unwrap();
        assert_eq!(
            caller.agent,
            Some(Agent {
                pid: CLAUDE,
                start: 1500,
                path: None
            })
        );
        assert_eq!(caller.agent_tag, "tag-7");
        let changed = agent();
        changed.opens(CLAUDE, &[Some(1501)]);
        assert_eq!(outcome(run(&changed)), "1 caller agent process changed");
        let unreadable = agent();
        unreadable.opens(CLAUDE, &[None]);
        assert_eq!(
            outcome(run(&unreadable)),
            "1 caller agent start is unreadable"
        );
    }

    const DAEMON: u32 = 154;
    const PTY_HOST: u32 = 155;
    const BG_CLAUDE: u32 = 160;

    // As Claude Code 2.1.326 runs a background session: caller 4242 > shell 170 > `claude --session-id` 160 >
    // `claude --bg-pty-host <sock> <cols> <rows> -- claude ...` 155 > `claude daemon run` 154 > launchd. The tmux
    // server 900 and its pane 100 (the person's viewer) are listed too, but the caller is not below them.
    fn background() -> Fakes {
        background_with(host(PTY_ARGV), true)
    }

    // The pty host's command line exactly as Claude Code 2.1.326 starts it (read from a running daemon's child).
    const PTY_ARGV: &[&str] = &[
        "/opt/claude/claude",
        "--bg-pty-host",
        "/tmp/cc-daemon/pty/a.sock",
        "100",
        "48",
        "--",
        "/opt/claude/claude",
        "--session-id",
        "95a04bfa-29dc-4709-b58a-39a904ebcdd5",
    ];

    fn host(args: &[&str]) -> Option<Vec<String>> {
        Some(args.iter().map(|a| a.to_string()).collect())
    }

    // `background` with the pty host's command line as given, and a Claude client only when `claude`.
    fn background_with(argv: Option<Vec<String>>, claude: bool) -> Fakes {
        let fakes = Fakes::default();
        fakes.process(testing::row(SERVER, 1, SERVER_START));
        fakes.process(testing::row(PANE, SERVER, 1000));
        fakes.process(testing::row(DAEMON, 1, 500));
        fakes.process(Row {
            argv,
            ..testing::row(PTY_HOST, DAEMON, 600)
        });
        fakes.process(testing::row(BG_CLAUDE, PTY_HOST, 700));
        fakes.process(testing::row(SHELL, BG_CLAUDE, 1700));
        fakes.process(testing::row(CALLER, SHELL, 2000));
        fakes.shell(PANE);
        fakes.shell(SHELL);
        if claude {
            fakes.client(PTY_HOST, Client::Claude);
        }
        fakes.client(BG_CLAUDE, Client::Claude);
        fakes.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        fakes
    }

    fn resolve_in(fakes: &Fakes, pairs: &[(&str, &str)]) -> Res<Caller> {
        let mut ctx = fakes.ctx();
        ctx.env = Env::from_pairs(pairs.iter().map(|(k, v)| (*k, v.to_string())));
        resolve(&ctx)
    }

    // The exact text: the viewer's own window first, with the command as that window's shell reads it, then the next
    // step from a chat, the message's last words.
    fn background_text() -> String {
        let step = if cfg!(windows) {
            "run & '/bin/mux-agent' sidebar from a PowerShell pane there"
        } else {
            "run '/bin/mux-agent' sidebar from a shell pane there"
        };
        format!(
            "1 background this Claude Code session runs in the background under its daemon, not in a tmux or rmux \
             pane, so mux-agents cannot place anything here. For the side bar in the window where you view this \
             session, {step}, or run /mux-agents:sidebar from a Claude session started in a tmux or rmux pane"
        )
    }

    #[test]
    fn background_session_refuses_background() {
        // No endpoint at all (the session's own environment), a TMUX set by hand to the viewer's live pane, or a stale
        // TMUX naming a server that is gone: never the bare endpoint or caller message, and never a pane.
        let tmux = format!("{},{SERVER},0", socket());
        let stale = format!("{},31337,0", socket());
        for pairs in [
            vec![],
            vec![("TMUX", tmux.as_str()), ("TMUX_PANE", "%1")],
            vec![("TMUX", stale.as_str()), ("TMUX_PANE", "%1")],
        ] {
            let fakes = background();
            if pairs.iter().any(|(_, v)| *v == stale) {
                fakes.mux_first("display-message", 1, "", "no server running");
            }
            assert_eq!(
                outcome(resolve_in(&fakes, &pairs)),
                background_text(),
                "{pairs:?}"
            );
        }
        // No endpoint: the multiplexer is never called.
        let fakes = background();
        resolve_in(&fakes, &[]).unwrap_err();
        assert!(fakes.mux_calls().is_empty());
    }

    // caller 4242 > shell 170 > claude 150 > launchd 1, the top of the tree: every row read, no pane on the way.
    fn read_to_the_top() -> Fakes {
        let fakes = Fakes::default();
        fakes.process(testing::row(1, 0, 1));
        fakes.process(testing::row(CLAUDE, 1, 1500));
        fakes.process(testing::row(SHELL, CLAUDE, 1700));
        fakes.process(testing::row(CALLER, SHELL, 2000));
        fakes.shell(SHELL);
        fakes.client(CLAUDE, Client::Claude);
        fakes
    }

    #[test]
    fn background_job_env_refuses_background() {
        // The job folder Claude Code's daemon gives a background session names it where a walk had the pane its
        // variables name and, read whole to the top of the tree, never met it.
        let job = [("CLAUDE_JOB_DIR", "/jobs/95a04bfa")];
        let elsewhere = read_to_the_top();
        elsewhere.process(testing::row(SERVER, 1, 900));
        elsewhere.process(testing::row(PANE, SERVER, 1000));
        elsewhere.opens(SERVER, &[Some(SERVER_START)]);
        elsewhere.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        let mut vars = pane_vars();
        vars.push(("CLAUDE_JOB_DIR", "/jobs/95a04bfa".into()));
        assert_eq!(outcome(resolve_vars(&elsewhere, &vars)), background_text());
        // No pane variables, so no walk had a pane to miss: the job folder alone proves nothing.
        assert_eq!(
            outcome(resolve_in(&read_to_the_top(), &job)),
            "1 endpoint not inside a tmux or rmux pane"
        );
        // Every Claude Code tool shell has CLAUDE_CODE_CHILD_SESSION=1, a foreground one too: it names no background.
        let not_inside = "1 endpoint not inside a tmux or rmux pane";
        let child = [("CLAUDE_CODE_CHILD_SESSION", "1")];
        assert_eq!(outcome(resolve_in(&read_to_the_top(), &child)), not_inside);
        let empty = [("CLAUDE_JOB_DIR", "")];
        assert_eq!(outcome(resolve_in(&read_to_the_top(), &empty)), not_inside);
        // An ancestry that ends at a row it cannot order (the pane's server listed as started after it) is unknown:
        // the job folder alone proves nothing there.
        assert_eq!(outcome(resolve_in(&human(), &job)), not_inside);
    }

    #[test]
    fn an_unreadable_row_keeps_the_caller_refusal_with_a_job_dir() {
        // The pane walk failed on a row it could not read, not because the pane is elsewhere: the old refusal stays.
        let fakes = human();
        fakes.deny(SHELL);
        let tmux = format!("{},{SERVER},0", socket());
        let pairs = [
            ("TMUX", tmux.as_str()),
            ("TMUX_PANE", "%1"),
            ("CLAUDE_JOB_DIR", "/jobs/95a04bfa"),
        ];
        assert_eq!(
            outcome(resolve_in(&fakes, &pairs)),
            "1 caller caller is not below its tmux pane"
        );
    }

    // A daemon started from a pane's shell: caller > shell > session claude > pty host > daemon > that pane, the pty
    // host's command line `argv` and a Claude client only when `claude`. Every other row's command line is readable.
    fn through_a_pane(argv: Option<Vec<String>>, claude: bool) -> Fakes {
        let fakes = Fakes::default();
        let plain = |pid, ppid, start, name: &str| Row {
            argv: host(&[name]),
            ..testing::row(pid, ppid, start)
        };
        fakes.process(plain(SERVER, 1, 900, "tmux"));
        fakes.process(plain(PANE, SERVER, 1000, "-zsh"));
        fakes.process(plain(DAEMON, PANE, 1100, "claude"));
        fakes.process(Row {
            argv,
            ..testing::row(PTY_HOST, DAEMON, 1200)
        });
        fakes.process(plain(BG_CLAUDE, PTY_HOST, 1300, "claude"));
        fakes.process(plain(SHELL, BG_CLAUDE, 1700, "/bin/zsh"));
        fakes.process(plain(CALLER, SHELL, 2000, "mux-agent"));
        fakes.shell(PANE);
        fakes.shell(SHELL);
        if claude {
            fakes.client(PTY_HOST, Client::Claude);
        }
        fakes.client(BG_CLAUDE, Client::Claude);
        fakes.opens(SERVER, &[Some(SERVER_START)]);
        fakes.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        fakes
    }

    fn pane_vars() -> Vec<(&'static str, String)> {
        vec![
            ("TMUX", format!("{},{SERVER},0", socket())),
            ("TMUX_PANE", "%1".into()),
        ]
    }

    fn resolve_vars(fakes: &Fakes, vars: &[(&'static str, String)]) -> Res<Caller> {
        let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
        resolve_in(fakes, &pairs)
    }

    #[test]
    fn a_pane_reached_through_a_pty_host_is_background() {
        // The walk reaches the pane its leaked variables name, but through the pty host, so the session is not in it.
        let fakes = through_a_pane(host(PTY_ARGV), true);
        assert_eq!(
            outcome(resolve_vars(&fakes, &pane_vars())),
            background_text()
        );
    }

    #[test]
    fn a_pane_reached_through_an_unknown_row_is_no_pane_proof() {
        // Every row between the caller and its pane must be read and carry no `--bg-pty-host`: one that cannot be read,
        // or the flag in any other form (Claude Code run by node with its script first, or the flag as an option's
        // value), gives the old refusal, never a pane.
        let not_below = "1 caller caller is not below its tmux pane";
        for (argv, claude) in [
            (None, true),
            (
                host(&[
                    "node",
                    "/opt/cli.js",
                    "--bg-pty-host",
                    "/s",
                    "100",
                    "48",
                    "--",
                    "claude",
                ]),
                false,
            ),
            (
                host(&[
                    "/opt/claude",
                    "--append-system-prompt",
                    "--bg-pty-host",
                    "/s",
                    "1",
                    "1",
                    "--",
                ]),
                true,
            ),
            (host(&["/opt/claude", "--bg-pty-host=/s"]), true),
        ] {
            let fakes = through_a_pane(argv.clone(), claude);
            assert_eq!(
                outcome(resolve_vars(&fakes, &pane_vars())),
                not_below,
                "{argv:?}"
            );
        }
    }

    #[test]
    fn a_job_dir_without_a_walk_keeps_the_old_refusal() {
        // A foreground shell in a real pane, its ancestry ordered through the server to the top of the tree, with a
        // leaked CLAUDE_JOB_DIR: the server's start cannot be read, so no walk ran and none had the pane to miss.
        let fakes = Fakes::default();
        fakes.process(testing::row(1, 0, 1));
        fakes.process(testing::row(SERVER, 1, 900));
        fakes.process(testing::row(PANE, SERVER, 1000));
        fakes.process(testing::row(SHELL, PANE, 1700));
        fakes.process(testing::row(CALLER, SHELL, 2000));
        fakes.shell(PANE);
        fakes.shell(SHELL);
        fakes.opens(SERVER, &[None]);
        fakes.mux_rule("display-message", 0, "900|100|$3|@1|\n", "");
        let mut vars = pane_vars();
        vars.push(("CLAUDE_JOB_DIR", "/jobs/95a04bfa".into()));
        assert_eq!(
            outcome(resolve_vars(&fakes, &vars)),
            "1 endpoint tmux server start is unreadable"
        );
    }

    // PowerShell reads a single-quoted string to the first of its five single-quote marks that is not doubled: ', and
    // the typographic ‘ ’ ‚ ‛. The oracle reads the printed form that way and must get the path back, then ` sidebar`.
    fn powershell_read(printed: &str) -> Option<(String, &str)> {
        const MARKS: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'];
        let mut chars = printed.strip_prefix("& ")?.char_indices().peekable();
        let (_, open) = chars.next()?;
        if !MARKS.contains(&open) {
            return None;
        }
        let mut value = String::new();
        while let Some((at, ch)) = chars.next() {
            if !MARKS.contains(&ch) {
                value.push(ch);
                continue;
            }
            match chars.peek() {
                Some((_, next)) if MARKS.contains(next) => {
                    value.push(*next);
                    chars.next();
                }
                _ => return Some((value, &printed[2 + at + ch.len_utf8()..])),
            }
        }
        None
    }

    #[test]
    fn the_powershell_command_keeps_every_single_quote_mark() {
        for path in [
            r"C:\Team\u{2019}s Tools\mux-agent.exe",
            r"C:\it's\mux-agent.exe",
            "C:\\a\u{2018}b\u{201A}c\u{201B}d\\mux-agent.exe",
        ] {
            let printed = format!("& {} sidebar", bg::powershell_quoted(path));
            assert_eq!(
                powershell_read(&printed),
                Some((path.to_string(), " sidebar")),
                "{printed}"
            );
        }
        assert_eq!(
            bg::powershell_quoted("C:\\Team\u{2019}s Tools\\mux-agent.exe"),
            "'C:\\Team\u{2019}\u{2019}s Tools\\mux-agent.exe'"
        );
    }

    #[test]
    fn the_refusal_ends_with_the_next_step() {
        let refusal = resolve_in(&background(), &[]).unwrap_err();
        assert!(
            refusal.message.ends_with(
                "run /mux-agents:sidebar from a Claude session started in a tmux or rmux pane"
            ),
            "{}",
            refusal.message
        );
    }

    // The command the refusal prints for the viewer's shell pane works as typed: run through `sh -c` exactly as
    // printed, from a folder whose name holds a space, a `$` and a `'`, it runs that binary with `sidebar`.
    #[cfg(unix)]
    #[test]
    fn the_printed_viewer_command_runs_as_typed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testing::TempDir::new();
        let folder = dir.path().join("a $HOME 'b");
        std::fs::create_dir(&folder).unwrap();
        let exe = folder.join("mux-agent");
        std::fs::write(&exe, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.args\"\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fakes = background();
        let mut ctx = fakes.ctx();
        ctx.exe = exe.clone();
        let message = resolve(&ctx).unwrap_err().message;
        let command = message
            .split_once("this session, run ")
            .and_then(|(_, rest)| rest.split_once(" from a shell pane there"))
            .map(|(command, _)| command.to_string())
            .unwrap_or_else(|| panic!("no command in {message:?}"));
        let ran = std::process::Command::new("sh")
            .arg("-c")
            .arg(&command)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(ran.success(), "{command}");
        let args = std::fs::read_to_string(folder.join("mux-agent.args")).unwrap();
        assert_eq!(args, "sidebar\n", "{command}");
    }

    #[test]
    fn a_pane_caller_is_never_background() {
        // The job variable, leaked into a pane, changes nothing for a caller the walk proves below its pane.
        let fakes = human();
        let tmux = format!("{},{SERVER},0", socket());
        let pairs = [
            ("TMUX", tmux.as_str()),
            ("TMUX_PANE", "%1"),
            ("CLAUDE_JOB_DIR", "/jobs/95a04bfa"),
        ];
        assert_eq!(outcome(resolve_in(&fakes, &pairs)), "Human");
        // A server started without detaching inside a background session: its pane is reached before the pty host.
        let fakes = background();
        fakes.forget(PANE);
        fakes.forget(SERVER);
        fakes.process(testing::row(SERVER, BG_CLAUDE, 800));
        fakes.process(testing::row(PANE, SERVER, 1000));
        fakes.forget(SHELL);
        fakes.process(testing::row(SHELL, PANE, 1700));
        assert_eq!(outcome(resolve_in(&fakes, &pairs[..2])), "Human");
    }

    #[test]
    fn unknown_ancestry_keeps_the_old_refusal() {
        // A row the walk cannot read (the caller's own, or one between it and the pty host), a pty host whose command
        // line or client identity cannot be read: nothing is proven, so the refusal is today's, and nothing is placed.
        let not_inside = "1 endpoint not inside a tmux or rmux pane";
        for unreadable in [CALLER, SHELL, BG_CLAUDE, PTY_HOST] {
            let fakes = background();
            fakes.deny(unreadable);
            assert_eq!(outcome(resolve_in(&fakes, &[])), not_inside, "{unreadable}");
        }
        // A pty host whose command line cannot be read; a non-Claude process in the exact shape; and Claude command
        // lines not in that shape: the flag as another option's value, after `--`, without its socket, size and `--`,
        // or with a size that is no number.
        let mut other = PTY_ARGV.to_vec();
        other[0] = "/bin/other";
        for (argv, claude) in [
            (None, true),
            (host(&other), false),
            (
                host(&[
                    "/opt/claude",
                    "--append-system-prompt",
                    "--bg-pty-host",
                    "/s",
                    "1",
                    "1",
                    "--",
                    "x",
                ]),
                true,
            ),
            (
                host(&[
                    "/opt/claude",
                    "--",
                    "--bg-pty-host",
                    "/s",
                    "1",
                    "1",
                    "--",
                    "x",
                ]),
                true,
            ),
            (host(&["/opt/claude", "--bg-pty-host", "/s"]), true),
            (
                host(&["/opt/claude", "--bg-pty-host", "/s", "1", "x", "--", "x"]),
                true,
            ),
            (
                host(&["/opt/claude", "--bg-pty-host", "/s", "1", "1", "--"]),
                true,
            ),
        ] {
            let fakes = background_with(argv.clone(), claude);
            assert_eq!(outcome(resolve_in(&fakes, &[])), not_inside, "{argv:?}");
        }
        // The same with TMUX set by hand: the caller refusal stays.
        let fakes = background();
        fakes.deny(BG_CLAUDE);
        let tmux = format!("{},{SERVER},0", socket());
        assert_eq!(
            outcome(resolve_in(
                &fakes,
                &[("TMUX", tmux.as_str()), ("TMUX_PANE", "%1")]
            )),
            "1 caller caller is not below its tmux pane"
        );
    }

    #[test]
    fn human_kind_when_no_client() {
        let fakes = human();
        let caller = run(&fakes).unwrap();
        assert_eq!(
            (caller.kind, caller.client, caller.agent.clone()),
            (Kind::Human, None, None)
        );
        assert_eq!(chain(&caller), [CALLER, SHELL, PANE]);
        assert_eq!(
            (
                caller.pane.as_str(),
                caller.window.as_str(),
                caller.session.as_str(),
                caller.agent_tag.as_str()
            ),
            ("%1", "@1", "$3", "")
        );
        assert_eq!(
            caller.presentation,
            Some(("%1".to_string(), "@1".to_string())),
            "a pane caller is presented"
        );
        // A caller that is the pane process has a one-row chain.
        let fakes = human_with_probe(0, &format!("900|{CALLER}|$3|@1|\n"));
        let caller = run(&fakes).unwrap();
        assert_eq!((caller.kind, chain(&caller)), (Kind::Human, vec![CALLER]));
    }
}
