//! The verb table, the argument parser and the dispatcher (MuxAgents.ps1:14-103, 1673-1681).

use std::borrow::Borrow;
use std::panic::{self, AssertUnwindSafe};

use serde_json::{Map, Value};

use crate::ctx::Ctx;
use crate::error::{Refusal, Res, refuse};
use crate::json;

/// One parsed call. Flag names are the table's spelling, whatever case the caller typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub verb: &'static str,
    pub values: Vec<(&'static str, String)>,
    pub switches: Vec<&'static str>,
    pub positional: Vec<String>,
    pub text: bool,
    /// `up` only: every token after `--`, the client's flags, byte for byte.
    pub rest: Vec<String>,
}

impl Request {
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn switch(&self, name: &str) -> bool {
        self.switches.contains(&name)
    }
}

/// A verb's reply fields after `ok` and `verb`, computed against the call's providers.
pub type Handler = fn(&Ctx, &Request) -> Res<Map<String, Value>>;

/// A successful reply as `-Text` lines, with SGR color when the second argument says so (S2.7); a refusal is always
/// `json::lines`, plain.
pub type Text = fn(&Map<String, Value>, bool) -> String;

pub struct VerbDef {
    pub name: &'static str,
    pub values: &'static [&'static str],
    pub switches: &'static [&'static str],
    pub min: usize,
    pub max: usize,
    pub usage: &'static str,
    pub handler: Handler,
    pub text: Text,
}

pub static VERBS: &[VerbDef] = &[
    VerbDef {
        name: "spawn",
        values: &[
            "Client",
            "Task",
            "TaskFile",
            "BriefFile",
            "Name",
            "Model",
            "Split",
            "Context",
            "Effort",
            "Role",
        ],
        switches: &["NoFork", "Tab"],
        min: 0,
        max: 0,
        usage: "usage: mux-agent spawn -Client <claude|copilot> [-Task <text>] [-TaskFile <path>] [-BriefFile <path>] [-Name <name>] [-Model <model>] [-Split <value>] [-Tab] [-NoFork] [-Context <fork|brief>] [-Effort <low|medium|high>] [-Role <name>] [-Text]",
        handler: crate::agents::spawn::spawn,
        text: crate::agents::spawn::spawn_text,
    },
    VerbDef {
        name: "placement",
        values: &[],
        switches: &[],
        min: 0,
        max: 1,
        usage: "usage: mux-agent placement [tab|h|v] [-Text]",
        handler: crate::agents::placement::placement,
        text: crate::agents::placement::placement_text,
    },
    VerbDef {
        name: "goal",
        values: &[],
        switches: &["Session", "Clear", "List", "All"],
        min: 0,
        max: 2,
        usage: crate::goals::USAGE,
        handler: crate::goals::verb::goal,
        text: crate::goals::verb::goal_text,
    },
    VerbDef {
        name: "list",
        values: &[],
        switches: &["All"],
        min: 0,
        max: 0,
        usage: "usage: mux-agent list [-All] [-Text]",
        handler: crate::agents::view::list,
        text: crate::agents::view::list_text,
    },
    VerbDef {
        name: "focus",
        values: &[],
        switches: &["Next", "Prev"],
        min: 0,
        max: 1,
        usage: "usage: mux-agent focus (<name> | -Next | -Prev) [-Text]",
        handler: crate::agents::view::focus,
        text: json::lines,
    },
    VerbDef {
        name: "send",
        values: &["Body", "BodyFile", "Re", "Id"],
        switches: &[],
        min: 1,
        max: 1,
        usage: "usage: mux-agent send <name|parent|leader|children|team|%pane> (-Body <text> | -BodyFile <path>) [-Re <id>] [-Id <id>] [-Text]",
        handler: crate::agents::message::send,
        text: json::lines,
    },
    VerbDef {
        name: "read",
        values: &["Wait", "Lines", "Ack", "Id"],
        switches: &["Deliver", "Count", "Cancel"],
        min: 0,
        max: 1,
        usage: "usage: mux-agent read [-Wait <seconds> | -Deliver | -Id <id> | -Count | -Cancel] [-Ack <batch>] | read <name> [-Lines <n>] [-Text]",
        handler: crate::agents::message::read,
        text: json::lines,
    },
    VerbDef {
        name: "note",
        values: &["Title", "Body", "BodyFile", "Id"],
        switches: &[],
        min: 0,
        max: 0,
        usage: "usage: mux-agent note -Title <title> (-Body <text> | -BodyFile <path>) [-Id <id>] [-Text]",
        handler: crate::agents::notebook::note,
        text: json::lines,
    },
    VerbDef {
        name: "notes",
        values: &["Since", "Lines"],
        switches: &[],
        min: 0,
        max: 1,
        usage: "usage: mux-agent notes [-Since <id>] [-Lines <n>] | notes <id> [-Text]",
        handler: crate::agents::notebook::notes,
        text: json::lines,
    },
    VerbDef {
        name: "peek",
        values: &["Lines"],
        switches: &[],
        min: 1,
        max: 1,
        usage: "usage: mux-agent peek <name> [-Lines <n>] [-Text]",
        handler: crate::agents::message::peek,
        text: json::lines,
    },
    VerbDef {
        name: "stop",
        values: &[],
        switches: &["Generation"],
        min: 1,
        max: 1,
        usage: "usage: mux-agent stop <name> [-Generation] [-Text]",
        handler: crate::agents::message::stop_hc,
        text: json::lines,
    },
    VerbDef {
        name: "drop",
        values: &[],
        switches: &[],
        min: 1,
        max: 1,
        usage: "usage: mux-agent drop <name|id> [-Text]",
        handler: crate::agents::message::drop_member,
        text: json::lines,
    },
    VerbDef {
        name: "resume",
        values: &[],
        switches: &["Fresh", "Tab"],
        min: 1,
        max: 1,
        usage: "usage: mux-agent resume <name|id> [-Fresh] [-Tab] [-Text]",
        handler: crate::agents::resume::resume,
        text: json::lines,
    },
    VerbDef {
        name: "restore",
        values: &[],
        switches: &[],
        min: 0,
        max: 0,
        usage: "usage: mux-agent restore [-Text]",
        handler: crate::agents::reconcile::restore,
        text: json::lines,
    },
    VerbDef {
        name: "up",
        values: &["Client", "Name", "Goal"],
        switches: &[],
        min: 0,
        max: 0,
        usage: "usage: mux-agent up -Client <claude|copilot> [-Name <name>] [-Goal <text>] [-Text] [-- <client flags>]",
        handler: crate::agents::up::up,
        text: json::lines,
    },
    VerbDef {
        name: "status",
        values: &["Body", "BodyFile"],
        switches: &[],
        min: 0,
        max: 0,
        usage: "usage: mux-agent status (-Body <text> | -BodyFile <path>) [-Text]",
        handler: crate::agents::view::status,
        text: json::lines,
    },
    VerbDef {
        name: "report",
        values: &["Kind", "Source"],
        switches: &["Quiet", "Session", "Stdin"],
        min: 1,
        max: 1,
        usage: "usage: mux-agent report <working|blocked|idle|done> [-Kind <permission|question>] [-Quiet] [-Text] | report -Session (<sessionId> [-Source <word>] | -Stdin) [-Quiet]",
        handler: crate::agents::view::report,
        text: json::lines,
    },
    VerbDef {
        name: "ping",
        values: &[],
        switches: &[],
        min: 1,
        max: 1,
        usage: "usage: mux-agent ping <name> [-Text]",
        handler: crate::agents::ping::ping,
        text: json::lines,
    },
    VerbDef {
        name: "answer",
        values: &["BodyFile"],
        switches: &[],
        min: 1,
        max: 1,
        usage: "usage: mux-agent answer <pingId> -BodyFile <path> [-Text]",
        handler: crate::agents::ping::answer,
        text: json::lines,
    },
    VerbDef {
        name: "notify",
        values: &[],
        switches: &["On", "Off"],
        min: 0,
        max: 0,
        usage: "usage: mux-agent notify (-On | -Off) [-Text]",
        handler: crate::agents::message::notify,
        text: json::lines,
    },
    VerbDef {
        name: "sidebar",
        values: &["Source"],
        switches: &["Auto", "Close", "Quiet", "Stdin", "Toggle"],
        min: 0,
        max: 0,
        usage: "usage: mux-agent sidebar [-Close | -Toggle] [-Text] | sidebar -Auto (-Source <word> | -Stdin) [-Quiet]",
        handler: crate::sidebar::sidebar,
        text: json::lines,
    },
    VerbDef {
        name: "watch",
        // `-Managed <key>` is passed only by the bar's own split (`sidebar::open`), never by a person, so the usage
        // leaves it out: the key is the split's state root's (`sidebar::root_key`).
        values: &["Managed"],
        switches: &[],
        min: 0,
        max: 0,
        usage: "usage: mux-agent watch [-Text]",
        handler: crate::sidebar::watch,
        text: json::lines,
    },
    VerbDef {
        name: "board",
        // Hidden: what a board carries across a takeover (`board::run::Resume`); a person passes none.
        values: &["Select", "Seen", "Back", "Core", "Notice", "Session"],
        switches: &[],
        min: 0,
        max: 1,
        usage: "usage: mux-agent board [<name>]",
        handler: crate::board::board,
        text: json::lines,
    },
    VerbDef {
        name: "version",
        values: &[],
        switches: &[],
        min: 0,
        max: 0,
        usage: "usage: mux-agent version [-Text]",
        handler: version,
        text: version_text,
    },
    VerbDef {
        name: "kept",
        values: &["Close"],
        switches: &[],
        min: 0,
        max: 0,
        usage: "usage: mux-agent kept [-Close <address>] [-Text]",
        handler: crate::agents::kept::kept,
        text: json::lines,
    },
    VerbDef {
        name: "open",
        values: &["Cwd", "Socket"],
        switches: &["List"],
        min: 0,
        max: 1,
        usage: crate::session::verb::USAGE,
        handler: crate::session::verb::open,
        text: crate::session::verb::open_text,
    },
];

/// This binary's version. `run` answers it before any provider is built, so it reads no multiplexer, state root or
/// caller and passes no sandbox check; the handler serves the table's shape only.
fn version(_: &Ctx, _: &Request) -> Res<Map<String, Value>> {
    Ok(version_data())
}

/// How this binary was built, as bytes it always carries: `MUXAGENT-BUILD:debug=<0|1>;live=<0|1>;test-panic=<0|1>;`.
/// package.sh reads them from each packaged file (`check_build`) and refuses one that is not a release build.
pub static BUILD_MARKER: [u8; 43] = build_marker();

const fn build_marker() -> [u8; 43] {
    let mut b = *b"MUXAGENT-BUILD:debug=0;live=0;test-panic=0;";
    if cfg!(debug_assertions) {
        b[21] = b'1';
    }
    if cfg!(feature = "live") {
        b[28] = b'1';
    }
    if cfg!(feature = "test-panic") {
        b[41] = b'1';
    }
    b
}

/// The build the marker records: whether debug assertions are on, and the test features, in name order.
fn build_info() -> (bool, Vec<&'static str>) {
    // Read at run time, so the marker stays in the binary whatever the optimizer folds.
    let b = std::hint::black_box(&BUILD_MARKER);
    let on = |at: usize| b[at] == b'1';
    let features = [(on(28), "live"), (on(41), "test-panic")]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
    (on(21), features)
}

fn version_data() -> Map<String, Value> {
    let mut data = Map::new();
    data.insert("version".into(), env!("CARGO_PKG_VERSION").into());
    let (debug, features) = build_info();
    data.insert("debugAssertions".into(), debug.into());
    data.insert("features".into(), features.into());
    data
}

fn version_text(reply: &Map<String, Value>, _color: bool) -> String {
    format!("version {}", reply["version"].as_str().unwrap_or_default())
}

/// The verb the first token names, in any case; `--version` is `version`.
fn named(args: &[String]) -> Option<&'static VerbDef> {
    let first = args.first()?;
    let name = if first.eq_ignore_ascii_case("--version") {
        "version"
    } else {
        first
    };
    VERBS.iter().find(|d| d.name.eq_ignore_ascii_case(name))
}

fn flag<'a>(names: &[&'a str], token: &str) -> Option<&'a str> {
    let name = token.strip_prefix('-')?;
    names.iter().copied().find(|n| n.eq_ignore_ascii_case(name))
}

/// `<verb>`, then `-Value <next token, whatever it looks like>`, `-Switch` and positionals; `-Text` is a
/// switch of every verb.
pub fn parse(args: &[String]) -> Res<(&'static VerbDef, Request)> {
    let Some(def) = named(args) else {
        let mut names: Vec<_> = VERBS.iter().map(|d| d.name).collect();
        names.sort_unstable();
        return refuse(
            2,
            "usage",
            format!("usage: mux-agent <{}> ...", names.join("|")),
        );
    };
    let mut request = Request {
        verb: def.name,
        values: Vec::new(),
        switches: Vec::new(),
        positional: Vec::new(),
        text: false,
        rest: Vec::new(),
    };
    let mut tokens = args[1..].iter();
    while let Some(token) = tokens.next() {
        if let Some(name) = flag(def.values, token) {
            match tokens.next() {
                Some(value) if request.value(name).is_none() => {
                    request.values.push((name, value.clone()))
                }
                _ => return refuse(2, "usage", def.usage),
            }
        } else if let Some(name) = flag(def.switches, token) {
            if !request.switch(name) {
                request.switches.push(name);
            } else if def.name == "goal" {
                // A goal switch said twice is a mistake, never the same form again (`-Clear -Clear -Session`).
                return refuse(2, "usage", def.usage);
            }
        } else if flag(&["Text"], token).is_some() {
            if request.text && def.name == "goal" {
                // `-Text` too: every goal switch said twice is a mistake (`-Clear -Session -Text -Text`).
                return refuse(2, "usage", def.usage);
            }
            request.text = true;
        } else if def.name == "goal" && token == "--" {
            // After `--`, every token is an address or a goal text, a text that starts with `-` included. `--` ends
            // the switches, so with nothing after it the call is a usage error, never the form without it.
            let rest: Vec<String> = tokens.by_ref().cloned().collect();
            if rest.is_empty() {
                return refuse(2, "usage", def.usage);
            }
            request.positional.extend(rest);
        } else if def.name == "up" && token == "--" {
            request.rest = tokens.by_ref().cloned().collect(); // `up` only: every later token is the client's, byte for byte
        } else if token.starts_with('-') {
            return refuse(2, "usage", def.usage);
        } else {
            request.positional.push(token.clone());
        }
    }
    // `report -Session -Stdin` alone takes no positional; `report_form` keeps the two forms apart.
    let min = if def.name == "report" && request.switch("Stdin") {
        0
    } else {
        def.min
    };
    if request.positional.len() < min
        || request.positional.len() > def.max
        || !report_form(&request)
    {
        return refuse(2, "usage", def.usage);
    }
    Ok((def, request))
}

/// `report`'s two forms: `<state> [-Kind]`, or `-Session (<sessionId> [-Source] | -Stdin)`. Nothing mixes them.
fn report_form(r: &Request) -> bool {
    if r.verb != "report" {
        return true;
    }
    let (stdin, source) = (r.switch("Stdin"), r.value("Source").is_some());
    if !r.switch("Session") {
        return !stdin && !source;
    }
    r.value("Kind").is_none()
        && if stdin {
            r.positional.is_empty() && !source
        } else {
            r.positional.len() == 1
        }
}

/// Whether `tokens` ask for `-Text` as `parse` reads them: a value flag's next token is its value (a body of
/// `-Text` is a body), and a token `parse` would refuse is passed over so a later `-Text` still counts.
fn wants_text(def: &VerbDef, tokens: &[String]) -> bool {
    let mut tokens = tokens.iter();
    while let Some(token) = tokens.next() {
        if matches!(def.name, "up" | "goal") && token == "--" {
            // As `parse`: every later token is the client's (`up`) or an address or goal text (`goal`).
            return false;
        } else if flag(def.values, token).is_some() {
            tokens.next();
        } else if flag(&["Text"], token).is_some() {
            return true;
        }
    }
    false
}

fn failure(verb: Option<&str>, refusal: &Refusal) -> Map<String, Value> {
    let mut reply = Map::new();
    reply.insert("ok".into(), false.into());
    reply.insert("verb".into(), verb.map_or(Value::Null, Value::from));
    reply.insert("code".into(), refusal.code.into());
    reply.insert("check".into(), refusal.check.into());
    reply.insert("message".into(), refusal.message.clone().into());
    if let Some(reason) = refusal.reason {
        reply.insert("reason".into(), reason.into());
    }
    if let Some(session) = &refusal.leftover {
        reply.insert("leftoverSession".into(), session.clone().into());
    }
    for (key, value) in refusal.details.iter() {
        reply.insert(key.clone(), value.clone());
    }
    reply
}

/// An unproven herdr terminal refuses: herdr runs and coordinates its own agents.
pub(crate) const HERDR: &str =
    "this terminal is herdr's: use herdr's own skills (hc --skill), not mux-agents";

/// K2: the refusal of a view verb, and of any multiplexer call, for a member whose views are down.
pub(crate) const VIEWS_DOWN: &str = "the team's views are down; run up";

/// proof-0b K2, ambiguity 10: the verbs that open, select or place a view.
const VIEW_VERBS: &[&str] = &["focus", "spawn", "resume", "sidebar", "watch", "placement"];

/// K2 (W3): a proven member whose views are down still sends, reads and reports; a view verb needs `up` first.
pub(crate) fn views_required(verb: &str, caller: &crate::caller::Caller) -> Res<()> {
    if VIEW_VERBS.contains(&verb) && caller.member.is_some() && caller.presentation.is_none() {
        return refuse(1, "views", VIEWS_DOWN);
    }
    Ok(())
}

/// a3c call 47: a view verb's prerequisite against the handler's own proof (dispatch proved the caller once already;
/// the handler proves it again, and its effects use that second proof). A proven member's multiplexer is built here,
/// from that proof: views down (`MemberMux::Down`) or a server gone or restarted since refuse 1 `views` before the
/// verb spends a budget, opens a transaction or runs anything. A pane caller is unchanged.
pub(crate) fn member_views(ctx: &Ctx, caller: &crate::caller::Caller) -> Res<()> {
    if caller.member.is_some() {
        crate::mux::ensure(ctx)?;
    }
    Ok(())
}

fn dispatch(def: &VerbDef, request: &Request, ctx: &Ctx) -> Res<Map<String, Value>> {
    #[cfg(feature = "test-panic")]
    if ctx.env.get("MUX_AGENTS_TEST_PANIC") == Some("dispatch") {
        panic!("PANIC-PAYLOAD-7f3a");
    }
    // K3a: a session report proves no member and grants nothing: the sandbox check, then the verb; no caller proof.
    if def.name == "report" && request.switch("Session") {
        crate::sandbox::assert_unsandboxed(ctx)?;
        let data = crate::agents::session_report::run(ctx, request)?;
        return Ok(success(def, data));
    }
    // The board reads the default core and writes nothing: it proves no member and needs no team, so it runs in any
    // terminal, a herdr one included.
    if def.name == "board" {
        crate::sandbox::assert_unsandboxed(ctx)?;
        return Ok(success(def, (def.handler)(ctx, request)?));
    }
    // `open` proves its caller a person from the process table alone, and reaches hc only through its session's own
    // environment: dispatched before any member resolution, which would run hc with the inherited environment.
    if def.name == "open" {
        crate::sandbox::assert_unsandboxed(ctx)?;
        return Ok(success(def, (def.handler)(ctx, request)?));
    }
    // `goal`: its form first (a wrong one is a usage refusal, before any caller proof), then the sandbox check; the
    // handler proves the caller is a person before it changes anything. Listing needs no team, so any terminal may.
    if def.name == "goal" {
        if let Err(why) = crate::goals::verb::form(request) {
            return refuse(2, "usage", why);
        }
        crate::sandbox::assert_unsandboxed(ctx)?;
        return Ok(success(def, (def.handler)(ctx, request)?));
    }
    // Non-mux herdr terminals stand down; committed mux workers use their member identity.
    let mut prechecked = None;
    if crate::caller::hc::applies(ctx) {
        // A placing verb in a background session names it before any hc proof can refuse it another way.
        crate::caller::background_first(ctx, def.name)?;
        // A member's `spawn -Role` refuses a role it cannot use from local files, before the hc calls that prove it;
        // the snapshot it read goes to spawn, which never reads the role file again.
        if def.name == "spawn" {
            prechecked = crate::agents::spawn::role_precheck(ctx, request)?;
        }
        let caller = crate::caller::hc::resolve(ctx)?;
        if caller.candidate.is_some() && !crate::agents::tree::candidate_verb(def.name, request) {
            return Err(crate::agents::tree::tagged());
        }
        views_required(def.name, &caller)?;
    }
    // Every public verb refuses a sandboxed caller before any multiplexer call (MuxAgents.ps1:94); a placing verb in
    // a background session is refused with the background step in its place.
    crate::sandbox::assert_unsandboxed(ctx).map_err(|sandboxed| {
        crate::caller::background_first(ctx, def.name)
            .err()
            .unwrap_or(sandboxed)
    })?;
    let data = match prechecked {
        Some(role) => crate::agents::spawn::spawn_with(ctx, request, Some(role))?,
        None => (def.handler)(ctx, request)?,
    };
    Ok(success(def, data))
}

fn success(def: &VerbDef, data: Map<String, Value>) -> Map<String, Value> {
    let mut reply = Map::new();
    reply.insert("ok".into(), true.into());
    reply.insert("verb".into(), def.name.into());
    reply.extend(data);
    reply
}

/// Build the providers, parse, run the verb and map the outcome to exit code 0, 1 or 2 and the reply text, never
/// echoing an error's own text. The providers come first, as in the reference's entry (mux-agent.ps1): one that
/// cannot be built replies as JSON with no verb, whatever the arguments. `version` alone reads nothing they build, so
/// it is answered without them. A usage refusal of a known verb names it and honours a `-Text` switch anywhere among
/// the tokens (`wants_text`); an unknown verb has neither. A panic in the verb is 1 `internal`; unwinding has already
/// released its locks.
pub fn run<C: Borrow<Ctx>>(args: &[String], ctx: impl FnOnce() -> Res<C>) -> (u8, String) {
    // The goal keeper's process (`goal-keeper <core id>`, started hidden by `goal`): no reply, only its exit code.
    if args.first().map(String::as_str) == Some(crate::goals::start::VERB) {
        let code = match ctx() {
            Ok(c) => crate::goals::keeper::main(c.borrow(), args),
            Err(_) => 1,
        };
        return (code, String::new());
    }
    // `report -Quiet` or `sidebar -Auto -Quiet` (a client's hook): nothing printed and success whatever happens, so no hook needs a shell
    // to discard its output or its exit code.
    let outcome = answer(args, ctx);
    if quiet(args) {
        return (0, String::new());
    }
    outcome
}

/// `run` before `-Quiet`: the exit code and the reply text.
fn answer<C: Borrow<Ctx>>(args: &[String], ctx: impl FnOnce() -> Res<C>) -> (u8, String) {
    let verb = named(args);
    let refused = |refusal| {
        let text = verb.is_some_and(|def| wants_text(def, &args[1..]));
        (verb, text, false, Err(refusal))
    };
    let (def, text, color, outcome) = match (verb, parse(args)) {
        (Some(def), Ok((_, request))) if def.name == "version" => (
            Some(def),
            request.text,
            false,
            Ok(success(def, version_data())),
        ),
        (Some(def), Err(refusal)) if def.name == "version" => refused(refusal),
        (_, parsed) => match ctx() {
            Err(refusal) => (None, false, false, Err(refusal)),
            Ok(ctx) => match parsed {
                Err(refusal) => refused(refusal),
                Ok((def, request)) => {
                    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                        dispatch(def, &request, ctx.borrow())
                    }))
                    .unwrap_or_else(|_| refuse(1, "internal", "unexpected error (panic)"));
                    let ctx = ctx.borrow();
                    let color = crate::paint::color_on(&ctx.env, ctx.tty);
                    (Some(def), request.text, color, outcome)
                }
            },
        },
    };
    let (code, reply, lines, color): (u8, _, Text, bool) = match outcome {
        Ok(reply) => (0, reply, def.map_or(json::lines, |d| d.text), color),
        Err(refusal) => (
            refusal.code,
            failure(def.map(|d| d.name), &refusal),
            json::lines,
            false,
        ),
    };
    let out = if text {
        lines(&reply, color)
    } else {
        json::to_stdout(&Value::Object(reply))
    };
    (code, out)
}

/// `report` with `-Quiet` among its tokens, in any case (the token a `-Kind` takes as its value excepted).
fn quiet(args: &[String]) -> bool {
    let Some(def) = named(args).filter(|d| d.name == "report" || d.name == "sidebar") else {
        return false;
    };
    let mut tokens = args[1..].iter();
    while let Some(token) = tokens.next() {
        if flag(def.values, token).is_some() {
            tokens.next();
        } else if flag(&["Quiet"], token).is_some() {
            return true;
        }
    }
    false
}

/// `__life <verb> <id> <n>` (live tests only), under `team_state::open` for the caller's scope.
#[cfg(feature = "live")]
pub fn run_life(args: &[String], ctx: impl FnOnce() -> Res<Ctx>) -> (u8, String) {
    let go = || -> Res<Value> {
        let [_, verb, id, n] = args else {
            return Err(Refusal::internal("usage: __life <verb> <id> <n>"));
        };
        let n =
            crate::agents::gens::plain_gen(n).ok_or_else(|| Refusal::internal("bad generation"))?;
        if !crate::agents::gens::plain_id(id) {
            return Err(Refusal::internal("bad id"));
        }
        let ctx = ctx()?;
        let scope = crate::agents::team_state::Scope::of(&crate::caller::resolve(&ctx)?);
        crate::agents::team_state::open(&ctx, &scope, |tx| {
            crate::agents::release::live(tx, verb, id, n)
        })
    };
    match go() {
        Ok(v) => (0, v.to_string()),
        Err(e) => (
            e.code,
            serde_json::json!({"ok": false, "check": e.check, "message": e.message}).to_string(),
        ),
    }
}

/// The spec of the hidden `launcher <spec> --state-root <abs> --path <value>` call an agent's hc terminal runs; not a
/// verb, so absent from the usage text.
pub fn launcher_spec(args: &[String]) -> Option<&str> {
    crate::launcher_scope::spec(args)
}

/// The pane's process: the launcher's exit code, or the providers' refusal as JSON with its code. No sandbox check:
/// the pane was spawned by a call that passed it, and the launcher runs no verb.
pub fn run_launcher(spec: &str, ctx: impl FnOnce() -> Res<Ctx>) -> (i32, Option<String>) {
    match ctx() {
        Err(refusal) => (
            refusal.code.into(),
            Some(json::to_stdout(&Value::Object(failure(None, &refusal)))),
        ),
        Ok(ctx) => {
            // A panic still ends the pane with the launcher's own failure code.
            let code =
                panic::catch_unwind(AssertUnwindSafe(|| crate::launcher::launcher(&ctx, spec)))
                    .unwrap_or(1);
            (code, None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Fakes;

    fn args(tokens: &[&str]) -> Vec<String> {
        tokens.iter().map(|t| t.to_string()).collect()
    }

    fn parsed(tokens: &[&str]) -> Request {
        parse(&args(tokens)).unwrap().1
    }

    // proof-0b K2, ambiguity 10: only the view verbs need a presented view, and only a proven member can lack one.
    #[test]
    fn only_view_verbs_need_a_presented_view() {
        let w = crate::agents::fixture::World::human("");
        let mut c = w.caller();
        c.member = Some(crate::agents::fixture::ID.into());
        c.presentation = None;
        for verb in ["focus", "spawn", "resume", "sidebar", "watch", "placement"] {
            let e = views_required(verb, &c).unwrap_err();
            assert_eq!(
                (e.code, e.check, e.message.as_str()),
                (1, "views", VIEWS_DOWN),
                "{verb}"
            );
        }
        for verb in ["send", "read", "report", "status", "list", "stop", "notify"] {
            assert!(views_required(verb, &c).is_ok(), "{verb}");
        }
        c.presentation = Some(("%1".into(), "@1".into()));
        assert!(views_required("focus", &c).is_ok(), "a presented member");
        (c.member, c.presentation) = (None, None);
        assert!(
            views_required("focus", &c).is_ok(),
            "only a member is refused here"
        );
        assert_eq!(VIEWS_DOWN, "the team's views are down; run up");
    }

    fn usage_of(tokens: &[&str]) -> (u8, &'static str) {
        match parse(&args(tokens)) {
            Ok((_, request)) => panic!("parsed: {request:?}"),
            Err(refusal) => (refusal.code, refusal.check),
        }
    }

    #[test]
    fn send_takes_id_and_re() {
        let args = |v: &[&str]| v.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let p = parse(&args(&[
            "send",
            "leader",
            "-Body",
            "x",
            "-Id",
            "0123456789abcdef",
        ]));
        assert!(p.is_ok(), "send takes -Id: {:?}", p.as_ref().err());
        assert_eq!(p.unwrap().1.value("Id"), Some("0123456789abcdef"));
        let p = parse(&args(&[
            "send",
            "leader",
            "-Body",
            "x",
            "-Re",
            "0123456789abcdef",
        ]));
        assert!(p.is_ok(), "send takes -Re: {:?}", p.as_ref().err());
        assert_eq!(p.unwrap().1.value("Re"), Some("0123456789abcdef"));
    }

    #[test]
    fn failure_merges_refusal_details() {
        let r = crate::error::refuse::<()>(2, "quota", "m")
            .unwrap_err()
            .with("retryAt", "2026-01-01T01:00:00.0000000Z")
            .with("delivered", serde_json::json!(["a"]));
        assert_eq!(
            serde_json::Value::Object(failure(Some("send"), &r)),
            serde_json::json!({"ok": false, "verb": "send", "code": 2, "check": "quota", "message": "m",
                "retryAt": "2026-01-01T01:00:00.0000000Z", "delivered": ["a"]})
        );
    }

    fn probe(ctx: &Ctx, request: &Request) -> Res<Map<String, Value>> {
        let mut data = Map::new();
        data.insert("alive".into(), ctx.os.row(42).is_some().into());
        data.insert("pid".into(), ctx.pid.into());
        data.insert("args".into(), request.positional.len().into());
        Ok(data)
    }

    #[test]
    fn handler_receives_ctx() {
        let fakes = Fakes::default();
        fakes.process(crate::testing::row(42, 1, 4200));
        let ctx = fakes.ctx();
        let def = VerbDef {
            name: "probe",
            values: &[],
            switches: &[],
            min: 0,
            max: 1,
            usage: "usage: probe",
            handler: probe,
            text: json::lines,
        };
        let request = Request {
            verb: "probe",
            values: Vec::new(),
            switches: Vec::new(),
            positional: vec!["x".into()],
            text: false,
            rest: Vec::new(),
        };
        let reply = dispatch(&def, &request, &ctx).unwrap();
        assert_eq!(
            Value::Object(reply).to_string(),
            r#"{"ok":true,"verb":"probe","alive":true,"pid":4242,"args":1}"#
        );
        // The sandbox check runs before the handler.
        assert_eq!(fakes.os_calls(), ["sandbox", "row 42"]);
    }

    #[test]
    fn matched_switches_take_canonical_names() {
        let list = parsed(&["LIST", "-all", "-TEXT"]);
        assert_eq!(
            (list.verb, list.switches.as_slice(), list.text),
            ("list", &["All"][..], true)
        );
        let spawn = parsed(&["spawn", "-client", "claude", "-NOFORK"]);
        assert_eq!(spawn.verb, "spawn");
        assert_eq!(spawn.values, [("Client", "claude".to_string())]);
        assert_eq!(spawn.switches, ["NoFork"]);
        assert!(spawn.switch("NoFork") && !spawn.text);
        let sidebar = parsed(&["Sidebar", "-close"]);
        assert_eq!(
            (sidebar.verb, sidebar.switches.as_slice()),
            ("sidebar", &["Close"][..])
        );
    }

    #[test]
    fn value_flag_takes_next_token_whatever_it_looks_like() {
        let spawn = parsed(&["spawn", "-Client", "claude", "-Task", "-Text"]);
        assert_eq!(
            spawn.values,
            [
                ("Client", "claude".to_string()),
                ("Task", "-Text".to_string())
            ]
        );
        assert_eq!(spawn.value("Task"), Some("-Text"));
        assert!(!spawn.text);
        assert!(spawn.positional.is_empty());
    }

    // A valid argv for each verb, positionals at the verb's minimum.
    fn valid(verb: &str) -> Vec<&'static str> {
        match verb {
            "focus" | "send" | "stop" | "drop" | "resume" | "report" | "peek" | "ping"
            | "answer" => {
                vec!["a"]
            }
            _ => vec![],
        }
    }

    #[test]
    fn text_is_accepted_by_every_verb() {
        let names: Vec<_> = VERBS.iter().map(|d| d.name).collect();
        assert_eq!(
            names,
            [
                "spawn",
                "placement",
                "goal",
                "list",
                "focus",
                "send",
                "read",
                "note",
                "notes",
                "peek",
                "stop",
                "drop",
                "resume",
                "restore",
                "up",
                "status",
                "report",
                "ping",
                "answer",
                "notify",
                "sidebar",
                "watch",
                "board",
                "version",
                "kept",
                "open"
            ]
        );
        for name in names {
            let mut tokens = vec![name];
            tokens.extend(valid(name));
            assert!(!parsed(&tokens).text, "{name}");
            tokens.push("-Text");
            let request = parsed(&tokens);
            assert_eq!((request.verb, request.text), (name, true), "{name}");
        }
    }

    #[test]
    fn positional_bounds_of_every_verb() {
        // MuxAgents.ps1:1673-1681.
        let bounds = [
            ("spawn", 0, 0),
            ("placement", 0, 1),
            ("list", 0, 0),
            ("focus", 0, 1),
            ("send", 1, 1),
            ("read", 0, 1),
            ("note", 0, 0),
            ("notes", 0, 1),
            ("peek", 1, 1),
            ("stop", 1, 1),
            ("drop", 1, 1),
            ("resume", 1, 1),
            ("restore", 0, 0),
            ("up", 0, 0),
            ("status", 0, 0),
            ("report", 1, 1),
            ("ping", 1, 1),
            ("answer", 1, 1),
            ("notify", 0, 0),
            ("sidebar", 0, 0),
            ("watch", 0, 0),
            ("board", 0, 1),
            ("version", 0, 0),
            ("kept", 0, 0),
            ("goal", 0, 2),
            ("open", 0, 1),
        ];
        assert_eq!(bounds.len(), VERBS.len());
        let pos = ["p1", "p2", "p3"];
        for (name, min, max) in bounds {
            let def = VERBS.iter().find(|d| d.name == name).unwrap();
            assert_eq!((def.min, def.max), (min, max), "{name}");
            let call = |n: usize| {
                let mut tokens = vec![name];
                tokens.extend(&pos[..n]);
                tokens
            };
            if min > 0 {
                assert_eq!(usage_of(&call(min - 1)), (2, "usage"), "{name} below");
            }
            assert_eq!(usage_of(&call(max + 1)), (2, "usage"), "{name} above");
            for n in min..=max {
                assert_eq!(parsed(&call(n)).positional, &pos[..n], "{name} {n}");
            }
        }
    }

    #[test]
    fn only_up_passes_client_flags_after_a_double_dash() {
        let up = parsed(&[
            "up", "-Client", "claude", "--", "--model", "a b", "-Text", "--",
        ]);
        assert_eq!(
            (up.rest.as_slice(), up.text),
            (
                &["--model", "a b", "-Text", "--"].map(String::from)[..],
                false
            )
        );
        let Err(e) = parse(&args(&["spawn", "-Client", "claude", "--", "x"])) else {
            panic!("spawn must refuse --") // VerbDef is not Debug
        };
        assert_eq!(e.check, "usage");
        let def = VERBS.iter().find(|d| d.name == "up").unwrap();
        assert!(!wants_text(
            def,
            &args(&["-Client", "claude", "--", "-Text"])
        ));
        assert!(wants_text(
            def,
            &args(&["-Text", "-Client", "claude", "--", "x"])
        ));
    }

    #[test]
    fn report_forms_parse() {
        let r = parsed(&["report", "-Session", "x", "-Source", "startup"]);
        assert_eq!(
            (
                r.switch("Session"),
                r.value("Source"),
                r.positional.as_slice()
            ),
            (true, Some("startup"), &["x".to_string()][..])
        );
        let r = parsed(&["report", "-Session", "-Stdin", "-Quiet"]);
        assert!(r.switch("Stdin") && r.switch("Quiet") && r.positional.is_empty());
        assert_eq!(
            parsed(&["report", "idle", "-Kind", "question"]).positional,
            ["idle"]
        );
        let bad: [&[&str]; 7] = [
            &["report", "-Session"],
            &["report", "-Session", "-Stdin", "x"],
            &["report", "-Session", "x", "-Kind", "question"],
            &["report", "-Session", "-Stdin", "-Source", "a"],
            &["report", "idle", "-Source", "a"],
            &["report", "idle", "-Stdin"],
            &["report", "-Stdin"],
        ];
        for tokens in bad {
            assert_eq!(usage_of(tokens), (2, "usage"), "{tokens:?}");
        }
    }

    use crate::agents::fixture::{CLAUDE, ID, World, list_call};
    use crate::mux::Output;
    use crate::proc::Signals;
    use crate::testing::TempDir;
    use serde_json::json;

    // One call through the entry's dispatcher against the world's fakes.
    fn call(w: &World, tokens: &[&str]) -> (u8, String) {
        run(&args(tokens), || Ok(&w.ctx))
    }

    // A valid argv for each public verb.
    fn valid_call(verb: &str) -> Vec<&'static str> {
        match verb {
            "spawn" => vec!["spawn", "-Client", "claude", "-Task", "hi"],
            "placement" => vec!["placement", "h"],
            "goal" => vec!["goal", "-List"],
            "list" => vec!["list"],
            "focus" => vec!["focus", "worker"],
            "send" => vec!["send", "worker", "-Body", "hi"],
            "read" => vec!["read"],
            "note" => vec!["note", "-Title", "t", "-Body", "b"],
            "notes" => vec!["notes"],
            "peek" => vec!["peek", "worker"],
            "stop" => vec!["stop", "worker"],
            "drop" => vec!["drop", "worker"],
            "resume" => vec!["resume", "worker"],
            "restore" => vec!["restore"],
            "up" => vec!["up", "-Client", "claude"],
            "status" => vec!["status", "-BodyFile", "s.md"],
            "report" => vec!["report", "idle"],
            "ping" => vec!["ping", "worker"],
            "answer" => vec!["answer", "0123456789abcdef", "-BodyFile", "s.md"],
            "notify" => vec!["notify", "-On"],
            "sidebar" => vec!["sidebar"],
            "watch" => vec!["watch"],
            "board" => vec!["board"],
            "version" => vec!["version"],
            "kept" => vec!["kept"],
            "open" => vec!["open", "-List"],
            other => panic!("no valid call for {other}"),
        }
    }

    #[test]
    fn report_quiet_prints_nothing_and_succeeds_whatever_happens() {
        // A hook's command: Copilot reads a hook's output and exit code, so -Quiet answers neither.
        let w = World::human("");
        assert_eq!(
            call(&w, &["report", "working", "-Quiet"]),
            (0, String::new())
        );
        assert_eq!(
            call(&w, &["report", "dreaming", "-Quiet"]),
            (0, String::new())
        );
        assert_eq!(
            call(&w, &["report", "idle", "-Quiet", "-Text"]),
            (0, String::new())
        );
        // Outside a multiplexer too (the providers refuse first).
        assert_eq!(
            run(&args(&["report", "idle", "-Quiet"]), || -> Res<&Ctx> {
                refuse(1, "endpoint", "not inside a tmux pane")
            }),
            (0, String::new())
        );
        // Without -Quiet the refusal is as before.
        assert_eq!(call(&w, &["report", "working"]).0, 2);
        // Only report takes it.
        assert_eq!(call(&w, &["list", "-Quiet"]).0, 2);
    }

    // `sidebar -Toggle -Quiet` (in either order) is as quiet as `-Close -Quiet`: nothing printed, success, whatever it
    // did; without -Quiet the same toggle answers its reply.
    #[test]
    fn sidebar_toggle_quiet_prints_nothing() {
        for order in [
            ["sidebar", "-Toggle", "-Quiet"],
            ["sidebar", "-Quiet", "-Toggle"],
        ] {
            assert_eq!(
                call(&sidebar_world(), &order),
                (0, String::new()),
                "{order:?}"
            );
        }
        let (code, out) = call(&sidebar_world(), &["sidebar", "-Toggle"]);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains(r#""toggled":"opened""#), "{out}");
    }

    // A Claude Code background session: caller 4242 > shell 170 > `claude --session-id` 160 > `claude --bg-pty-host
    // <socket> <cols> <rows> -- claude ...` 155 > `claude daemon run` 154, never below the world's pane %1. `pane` keeps the viewer pane's TMUX and
    // TMUX_PANE (set by hand); otherwise the session's own environment, which has neither.
    fn background_world(pane: bool) -> World {
        let mut w = World::human("");
        w.fakes.forget(crate::agents::fixture::SHELL);
        w.fakes.forget(crate::agents::fixture::CALLER);
        w.fakes.process(crate::testing::row(154, 1, 500));
        w.fakes.process(crate::proc::Row {
            argv: Some(
                [
                    "/opt/claude",
                    "--bg-pty-host",
                    "/s",
                    "100",
                    "48",
                    "--",
                    "/opt/claude",
                ]
                .map(String::from)
                .to_vec(),
            ),
            ..crate::testing::row(155, 154, 600)
        });
        w.fakes.process(crate::testing::row(160, 155, 700));
        w.fakes.process(crate::testing::row(170, 160, 1700));
        w.fakes.process(crate::testing::row(4242, 170, 2000));
        w.fakes.client(155, crate::parse::Client::Claude);
        w.fakes.client(160, crate::parse::Client::Claude);
        if !pane {
            w.ctx.env = crate::ctx::Env::default();
        }
        w
    }

    #[test]
    fn every_placing_verb_refuses_background_in_a_background_session() {
        for pane in [false, true] {
            for verb in ["sidebar", "spawn", "placement", "focus"] {
                let w = background_world(pane);
                let (code, out) = call(&w, &valid_call(verb));
                assert_eq!(code, 1, "{verb} {pane}: {out}");
                assert!(
                    out.contains(r#""check":"background""#)
                        && out.contains("runs in the background under its daemon")
                        && out.ends_with(
                            "run /mux-agents:sidebar from a Claude session started in a tmux or rmux pane\"}"
                        ),
                    "{verb} {pane}: {out}"
                );
                // Nothing placed: no split, window or option write reached the multiplexer.
                let placed = w.fakes.mux_calls().into_iter().any(|argv| {
                    argv.iter()
                        .any(|a| ["split-window", "new-window", "set-option"].contains(&a.as_str()))
                });
                assert!(!placed, "{verb} {pane}");
            }
        }
    }

    // A background session that inherited an hc terminal's address it is not in (a stale HC_TERMINAL_ID, no TMUX or
    // RMUX): the hc proof fails, and the placing verbs name the background session, not `herdr`.
    #[test]
    fn a_stale_hc_terminal_in_a_background_session_refuses_background() {
        for verb in ["sidebar", "spawn", "placement", "focus"] {
            let mut w = background_world(false);
            w.ctx.env = crate::ctx::Env::from_pairs([("HC_TERMINAL_ID", "t7")]);
            let (code, out) = call(&w, &valid_call(verb));
            assert!(
                code == 1 && out.contains(r#""check":"background""#),
                "{verb}: {out}"
            );
            assert!(w.fakes.mux_calls().is_empty(), "{verb}");
        }
    }

    const NEXT_STEP: &str =
        "run /mux-agents:sidebar from a Claude session started in a tmux or rmux pane";

    // A background session that inherited the address of a live hc terminal: the background check runs before any hc
    // proof, so neither `tagged`, `herdr` nor spawn's reproof can hide the step, and hc is never asked.
    #[test]
    fn a_leaked_live_hc_terminal_never_hides_the_background_step() {
        for verb in ["sidebar", "spawn", "placement", "focus"] {
            let mut w = background_world(false);
            w.ctx.env = crate::ctx::Env::from_pairs([("HC_TERMINAL_ID", "t7")]);
            crate::agents::core_fixture::online(&w);
            let (code, out) = call(&w, &valid_call(verb));
            assert!(
                code == 1 && out.contains(r#""check":"background""#) && out.contains(NEXT_STEP),
                "{verb}: {out}"
            );
            assert!(
                w.fakes.hc_calls().is_empty(),
                "{verb}: {:?}",
                w.fakes.hc_calls()
            );
            assert!(w.fakes.mux_calls().is_empty(), "{verb}");
        }
    }

    // caller 4242 > shell 170 > session claude 160 > pty host 155 (its command line `host`) > daemon 154 > the world's
    // pane 100 > server 900: a daemon started from a pane's shell, the pane's variables leaked into the session.
    fn through_a_pane_world(host: Option<Vec<String>>) -> World {
        let w = World::human("");
        w.fakes.forget(crate::agents::fixture::SHELL);
        w.fakes.forget(crate::agents::fixture::CALLER);
        let plain = |pid, ppid, start, name: &str| crate::proc::Row {
            argv: Some(vec![name.to_string()]),
            ..crate::testing::row(pid, ppid, start)
        };
        w.fakes.process(plain(154, 100, 1100, "claude"));
        w.fakes.process(crate::proc::Row {
            argv: host,
            ..crate::testing::row(155, 154, 1200)
        });
        w.fakes.process(plain(160, 155, 1300, "claude"));
        w.fakes.process(plain(170, 160, 1700, "/bin/zsh"));
        w.fakes.process(plain(4242, 170, 2000, "mux-agent"));
        w.fakes.client(155, crate::parse::Client::Claude);
        w.fakes.client(160, crate::parse::Client::Claude);
        w
    }

    // A pane proof needs every row up to the pane read: a command line that cannot be read, or that is empty or only
    // empty strings (a reader can answer each), is not read. `placement h` keeps the old refusal and writes nothing;
    // the pty host in its exact form names the background session.
    #[test]
    fn an_unread_command_line_on_the_way_to_the_pane_places_nothing() {
        let words = |args: &[&str]| Some(args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        let exact = [
            "/opt/claude",
            "--bg-pty-host",
            "/s",
            "100",
            "48",
            "--",
            "/opt/claude",
        ];
        for (host, check) in [
            (None, "caller"),
            (Some(vec![]), "caller"),
            (words(&[""]), "caller"),
            (words(&["", ""]), "caller"),
            (words(&exact), "background"),
        ] {
            let w = through_a_pane_world(host.clone());
            let (code, out) = call(&w, &["placement", "h"]);
            assert!(
                code == 1 && out.contains(&format!(r#""check":"{check}""#)),
                "{host:?}: {out}"
            );
            // Only the probe of the pane reached the multiplexer: no option set, nothing split or opened.
            let calls = w.fakes.mux_calls();
            assert!(
                calls
                    .iter()
                    .all(|c| c.iter().any(|a| a == "display-message")),
                "{host:?}: {calls:?}"
            );
        }
    }

    // A server started inside a background session, the caller in one of its panes: the pane is proven, so a leaked
    // SANDBOX_RUNTIME=1 refuses `sandbox` through the public dispatch, never `background`.
    #[test]
    fn a_sandboxed_caller_in_a_nested_pane_keeps_sandbox() {
        let mut w = background_world(true);
        for pid in [900, 100, 170] {
            w.fakes.forget(pid);
        }
        w.fakes.process(crate::testing::row(900, 160, 800));
        w.fakes.process(crate::testing::row(100, 900, 1000));
        w.fakes.process(crate::testing::row(170, 100, 1700));
        let tmux = w.ctx.env.get("TMUX").unwrap().to_string();
        w.ctx.env = crate::ctx::Env::from_pairs([
            ("TMUX", tmux.as_str()),
            ("TMUX_PANE", "%1"),
            ("SANDBOX_RUNTIME", "1"),
        ]);
        let (code, out) = call(&w, &["sidebar"]);
        assert!(code == 2 && out.contains(r#""check":"sandbox""#), "{out}");
        assert!(w.fakes.mux_calls().is_empty());
    }

    // A background chat's `compact` or `clear` start: `sidebar -Auto` refuses `background` with its step rather than
    // answer `skipped`; the hook's `-Quiet` form stays silent.
    #[test]
    fn a_background_chat_start_refuses_before_skipping_its_source() {
        for source in ["compact", "clear"] {
            let w = background_world(false);
            let (code, out) = call(&w, &["sidebar", "-Auto", "-Source", source]);
            assert!(
                code == 1
                    && out.contains(r#""check":"background""#)
                    && out.ends_with(&format!("{NEXT_STEP}\"}}")),
                "{source}: {out}"
            );
            let w = background_world(false);
            let argv = ["sidebar", "-Auto", "-Source", source, "-Quiet"];
            assert_eq!(call(&w, &argv), (0, String::new()), "{source}");
            assert!(w.fakes.mux_calls().is_empty(), "{source}");
        }
    }

    // A leaked SANDBOX_RUNTIME=1 in a background session: still a refusal, but the one with the step.
    #[test]
    fn a_leaked_sandbox_runtime_never_hides_the_background_step() {
        for verb in ["sidebar", "spawn", "placement", "focus"] {
            let mut w = background_world(false);
            w.ctx.env = crate::ctx::Env::from_pairs([("SANDBOX_RUNTIME", "1")]);
            let (code, out) = call(&w, &valid_call(verb));
            assert!(
                code == 1 && out.contains(r#""check":"background""#) && out.contains(NEXT_STEP),
                "{verb}: {out}"
            );
            assert!(w.fakes.mux_calls().is_empty(), "{verb}");
        }
    }

    // The SessionStart hook's `sidebar -Auto -Quiet` in a background session: nothing printed, exit 0, nothing placed.
    #[test]
    fn the_session_start_bar_is_silent_in_a_background_session() {
        for pane in [false, true] {
            let w = background_world(pane);
            let argv = ["sidebar", "-Auto", "-Source", "startup", "-Quiet"];
            assert_eq!(call(&w, &argv), (0, String::new()), "{pane}");
            let w = background_world(pane);
            let (code, out) = call(&w, &argv[..4]);
            assert!(
                code == 1 && out.contains(r#""check":"background""#),
                "{pane}: {out}"
            );
        }
    }

    #[test]
    fn every_verb_stands_down_in_a_herdr_terminal() {
        // herdr-core gives every terminal it runs its address; there herdr's own skills drive agents.
        for def in VERBS {
            let mut w = World::human("");
            w.ctx.env = crate::ctx::Env::from_pairs([("HC_TERMINAL_ID", "t7")]);
            w.fakes.clear_log();
            let (code, out) = call(&w, &valid_call(def.name));
            if def.name == "version" {
                assert_eq!(code, 0, "{out}");
                continue;
            }
            // The board proves no member and writes nothing: it runs in a herdr terminal too (here it refuses only
            // because the test has no terminal), and never calls the multiplexer.
            if def.name == "board" {
                assert!(!out.contains(r#""check":"herdr""#), "{out}");
                assert!(w.fakes.mux_calls().is_empty());
                continue;
            }
            // `open` proves its caller a person from the process table alone and runs no hc (its own test).
            if def.name == "open" {
                assert!(!out.contains(r#""check":"herdr""#), "{out}");
                assert!(w.fakes.hc_calls().is_empty() && w.fakes.mux_calls().is_empty());
                continue;
            }
            // Listing goals reads the core's record and needs no team: a herdr terminal may list (here it refuses
            // only because the test has no hc). Changing a goal proves the caller a person, which stands down here.
            if def.name == "goal" {
                assert!(!out.contains(r#""check":"herdr""#), "{out}");
                let (code, set) = call(&w, &["goal", "t1", "ship"]);
                assert_eq!(code, 2, "{set}");
                assert!(set.contains(r#""check":"herdr""#), "{set}");
                assert!(w.fakes.mux_calls().is_empty());
                continue;
            }
            let want = format!(
                r#"{{"ok":false,"verb":"{}","code":2,"check":"herdr","message":"{HERDR}"}}"#,
                def.name
            );
            assert_eq!((code, out.as_str()), (2, want.as_str()), "{}", def.name);
            assert!(w.fakes.mux_calls().is_empty(), "{}", def.name);
        }
        // Inside tmux or rmux the pane is the multiplexer's, even with an address a tmux server inherited from the
        // herdr terminal it started in; an empty address is no herdr terminal.
        let w = World::human("");
        let (tmux, pane) = (w.ctx.env.get("TMUX").unwrap_or_default(), "%1");
        for pairs in [
            [
                ("TMUX", tmux),
                ("TMUX_PANE", pane),
                ("HC_TERMINAL_ID", "t7"),
            ],
            [
                ("RMUX", "/tmp/rmux-501/main,900,0"),
                ("TMUX_PANE", pane),
                ("HC_TERMINAL_ID", "t7"),
            ],
            [("TMUX", tmux), ("TMUX_PANE", pane), ("HC_TERMINAL_ID", "")],
        ] {
            let mut w = World::human("");
            w.ctx.env = crate::ctx::Env::from_pairs(pairs);
            assert!(
                !call(&w, &["list"]).1.contains(r#""check":"herdr""#),
                "{pairs:?}"
            );
        }
    }

    #[test]
    fn board_needs_a_terminal_and_touches_nothing_without_one() {
        let w = World::human("");
        w.fakes.clear_log();
        let (code, out) = call(&w, &["board"]);
        assert_eq!(code, 2, "{out}");
        assert!(
            out.contains(r#""check":"usage""#) && out.contains("board needs a terminal"),
            "{out}"
        );
        assert!(w.fakes.mux_calls().is_empty());
        assert!(w.fakes.hc_calls().is_empty());
    }

    // `open`: its forms (a name, or `-List` with nothing but `-Socket`), and only a person runs it: an agent is refused
    // inside a pane (as `up` refuses one) and outside (a client above the caller), before any multiplexer call.
    #[test]
    fn open_takes_its_forms_and_only_a_person() {
        for bad in [
            &["open", "a", "b"][..],
            &["open", "-List", "eng"],
            &["open", "-List", "-Cwd", "/x"],
            &["open", "-Bogus"],
            &["open", "-Cwd"],
        ] {
            let w = World::human("");
            let (code, out) = call(&w, bad);
            assert_eq!(code, 2, "{bad:?}: {out}");
            assert!(out.contains(r#""check":"usage""#), "{bad:?}: {out}");
            assert!(w.fakes.mux_calls().is_empty(), "{bad:?}");
        }
        let w = World::agent("");
        w.fakes.clear_log();
        let (code, out) = call(&w, &["open", "-List"]);
        assert_eq!(code, 2, "{out}");
        assert!(out.contains(r#""check":"tagged""#), "{out}");
        // Outside any pane: the agent is the client above the caller.
        let mut w = World::agent("");
        w.ctx.env = crate::ctx::Env::default();
        w.fakes.clear_log();
        let (code, out) = call(&w, &["open", "-List"]);
        assert_eq!(code, 2, "{out}");
        assert!(out.contains(r#""check":"tagged""#), "{out}");
        assert!(w.fakes.mux_calls().is_empty());
        // A person outside a pane gets past the check, to the multiplexer (none on this test's PATH).
        let mut w = World::human("");
        w.ctx.env = crate::ctx::Env::default();
        let (code, out) = call(&w, &["open", "-List"]);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains(r#""check":"endpoint""#), "{out}");
        // A pane of one server cannot open a session on another.
        let w = World::human("");
        let (code, out) = call(&w, &["open", "-Socket", "/elsewhere/s"]);
        assert_eq!(code, 2, "{out}");
        assert!(out.contains("another server"), "{out}");
    }

    // `open` is dispatched before any member resolution: in a herdr terminal outside a pane it never runs the hc CLI
    // with the inherited environment (an inherited HC_SOCKET could name any core), and calls no multiplexer.
    #[test]
    fn open_runs_no_hc_and_no_member_resolution_in_a_herdr_terminal() {
        let mut w = World::human("");
        w.ctx.env = crate::ctx::Env::from_pairs([
            ("HC_TERMINAL_ID", "t7"),
            ("HC_SOCKET", "/elsewhere/h.sock"),
        ]);
        w.fakes.clear_log();
        let (_, out) = call(&w, &["open", "-List"]);
        assert!(!out.contains(r#""check":"herdr""#), "{out}");
        assert!(w.fakes.hc_calls().is_empty(), "{:?}", w.fakes.hc_calls());
        assert!(w.fakes.mux_calls().is_empty());
    }

    // Item 3: inside a pane whose endpoint cannot be read (a socket path `mux::endpoint` cannot hold, or a pane that is
    // not a pane id), `open` refuses; it never takes the caller as outside and reaches the default server.
    #[test]
    fn open_in_a_pane_with_an_unreadable_endpoint_refuses() {
        for pairs in [
            [("TMUX", "/tmp/a,b/s,900,0"), ("TMUX_PANE", "%1")],
            [("TMUX", "relative/s,900,0"), ("TMUX_PANE", "%1")],
            [("TMUX", "/tmp/tmux-501/s,900,0"), ("TMUX_PANE", "x")],
            [("RMUX", "/tmp/a,b/s,900,0"), ("TMUX_PANE", "%1")],
        ] {
            let mut w = World::human("");
            w.ctx.env = crate::ctx::Env::from_pairs(pairs);
            w.fakes.clear_log();
            let (code, out) = call(&w, &["open", "-List"]);
            assert_eq!(code, 1, "{pairs:?}: {out}");
            assert!(out.contains(r#""check":"endpoint""#), "{pairs:?}: {out}");
            assert!(out.contains("cannot be read"), "{pairs:?}: {out}");
            assert!(w.fakes.mux_calls().is_empty(), "{pairs:?}");
        }
    }

    // Item 5: inside a pane the person check reads only the process table: no multiplexer call comes before the core
    // check (here `open` stops at the binary lookup, with nothing asked of any server).
    #[test]
    fn open_proves_a_person_in_a_pane_without_the_multiplexer() {
        let w = World::human("");
        w.fakes.clear_log();
        let (code, out) = call(&w, &["open", "-List"]);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains(r#""check":"endpoint""#), "{out}");
        assert!(w.fakes.mux_calls().is_empty(), "{:?}", w.fakes.mux_calls());
    }

    // `goal`: a repeated switch is a usage refusal, never a second reading of the first; a text that starts with `-`
    // after its address is the text; a wrong form is refused before any caller proof.
    #[test]
    fn goal_forms_are_exact_at_the_command_line() {
        let w = World::human("");
        let (code, out) = call(&w, &["goal", "-Clear", "-Clear", "-Session"]);
        assert_eq!(code, 2, "{out}");
        assert!(out.contains(r#""check":"usage""#), "{out}");
        assert!(
            w.fakes.hc_calls().is_empty(),
            "a repeated -Clear reached hc"
        );
        let (code, out) = call(&w, &["goal", "-Session"]);
        assert_eq!(code, 2, "{out}");
        assert!(out.contains(r#""check":"usage""#), "{out}");
        assert!(
            w.fakes.mux_calls().is_empty(),
            "a usage error proved the caller first"
        );
        // A goal text that begins with a dash, after `--`, is the text.
        let parsed = parse(&args(&["goal", "t1", "--", "- finish the parser"]))
            .unwrap()
            .1;
        assert_eq!(parsed.positional, ["t1", "- finish the parser"]);
        // `--` ends the switches; with nothing after it, it is a usage error, never a clear.
        for tokens in [
            &["goal", "-Clear", "-Session", "--"][..],
            &["goal", "-Clear", "-All", "--"],
            &["goal", "t1", "ship", "--"],
        ] {
            assert_eq!(usage_of(tokens), (2, "usage"), "{tokens:?}");
        }
    }

    // `goal`: every switch said twice, `-Text` included and in any case, is the usage refusal; the record is never
    // read or changed.
    #[test]
    fn every_goal_switch_said_twice_is_a_usage_error() {
        for tokens in [
            &["goal", "-Clear", "-Session", "-Text", "-Text"][..],
            &["goal", "-Clear", "-Session", "-text", "-TEXT"],
            &["goal", "-List", "-Text", "-Text"],
            &["goal", "t1", "ship", "-Text", "-Text"],
            &["goal", "-Session", "-Session", "ship"],
            &["goal", "-Clear", "-Clear", "t1"],
            &["goal", "-List", "-List"],
            &["goal", "-Clear", "-All", "-All"],
            &["goal", "-Clear", "-all", "-ALL"],
        ] {
            assert_eq!(usage_of(tokens), (2, "usage"), "{tokens:?}");
            let w = World::human("");
            let (code, _) = call(&w, tokens);
            assert_eq!(code, 2, "{tokens:?}");
            assert!(w.fakes.hc_calls().is_empty(), "{tokens:?} reached hc");
        }
    }

    // `goal`'s usage refusal reads `--` as `parse` does: a goal text after it is never the `-Text` switch, so the
    // refusal is JSON.
    #[test]
    fn a_goal_usage_refusal_honours_a_double_dash() {
        let w = World::human("");
        let (code, out) = call(&w, &["goal", "t1", "--", "-Text", "extra"]);
        assert_eq!(code, 2, "{out}");
        assert!(out.starts_with(r#"{"ok":false,"verb":"goal""#), "{out}");
        assert!(out.contains(r#""check":"usage""#), "{out}");
        let def = VERBS.iter().find(|d| d.name == "goal").unwrap();
        assert!(!wants_text(def, &args(&["t1", "--", "-Text"])));
        assert!(wants_text(def, &args(&["-Text", "t1", "--", "x"])));
    }

    #[test]
    fn every_verb_runs_sandbox_check_before_mux() {
        let refused = [
            (Signals::SandboxCheck(1), "sandbox_check reports a sandbox"),
            (Signals::Status(None), "/proc/self/status is unreadable"),
        ];
        for def in VERBS {
            for (signals, message) in &refused {
                let w = World::human("");
                w.fakes.clear_log();
                w.fakes.signals(signals.clone());
                let (code, out) = call(&w, &valid_call(def.name));
                // version reads nothing a sandbox could hide, so it answers before any check.
                if def.name == "version" {
                    assert_eq!(code, 0, "{out}");
                    assert!(w.fakes.events().is_empty(), "{:?}", w.fakes.events());
                    continue;
                }
                let want = format!(
                    r#"{{"ok":false,"verb":"{}","code":2,"check":"sandbox","message":"{message}"}}"#,
                    def.name
                );
                assert_eq!((code, out.as_str()), (2, want.as_str()), "{}", def.name);
                assert!(w.fakes.mux_calls().is_empty(), "{}", def.name);
                // A placing verb then asks whether this is a background session: process rows only.
                let events: Vec<String> = w
                    .fakes
                    .events()
                    .into_iter()
                    .filter(|e| !e.starts_with("row "))
                    .collect();
                assert_eq!(events, ["sandbox"], "{}", def.name);
            }
        }
    }

    // `[<scenario>]` then one line per multiplexer call, as tests/fixtures/mux-argv.txt writes them.
    fn render(w: &World, scenario: &str) -> String {
        let state = w.ctx.state_root.to_str().unwrap().to_string();
        let cwd = w.ctx.cwd.to_str().unwrap().to_string();
        let exe = w.ctx.exe.to_str().unwrap().to_string();
        let calls = w.fakes.mux_calls();
        let hc = w.fakes.hc_calls().first().map(|(path, _, _)| path.clone());
        // The new agent's id, as its tags name it (inside the bound tag command: `@agent-id <id>`).
        let id = calls.iter().flatten().find_map(|t| {
            let rest = &t[t.find("@agent-id ")? + "@agent-id ".len()..];
            rest.get(..12).map(str::to_string)
        });
        let spec = id.as_ref().map(|id| {
            w.ctx
                .state_root
                .join(&w.caller().server_key)
                .join("agents")
                .join(id)
                .join("spec.json")
                .to_str()
                .unwrap()
                .to_string()
        });
        let env = format!("MUX_AGENTS_STATE={state}");
        let mut out = format!("[{scenario}]\n");
        for c in &calls {
            let marker = list_call(c).then(|| c[6][..32].to_string());
            // The root's key follows `-Managed`: whatever the root holds, or a key of the call alone when it holds none.
            let managed = c.iter().position(|t| t == "-Managed").map(|i| i + 1);
            let tokens: Vec<String> = c
                .iter()
                .enumerate()
                .map(|(at, t)| {
                    if hc.as_ref().and_then(|path| path.to_str()) == Some(t.as_str()) {
                        return "<hc>".into();
                    }
                    // A private capture buffer's random name is written `<buffer>`; a LF or CR byte (the side
                    // bar's width options) `\n` or `\r`.
                    let t = &buffer_placeholder(t)
                        .replace('\n', "\\n")
                        .replace('\r', "\\r");
                    // A token with spaces (if-shell's command, the bar's record) is written quoted, its id as <id>.
                    if t.contains(' ') {
                        let t = match &id {
                            Some(id) => t.replace(id.as_str(), "<id>"),
                            None => t.clone(),
                        };
                        return format!("'{t}'");
                    }
                    if Some(t) == spec.as_ref() {
                        "<spec>".into()
                    } else if Some(t) == id.as_ref() {
                        "<id>".into()
                    } else if *t == cwd {
                        "<cwd>".into()
                    } else if *t == exe {
                        "<exe>".into()
                    } else if *t == env {
                        "MUX_AGENTS_STATE=<state>".into()
                    } else if Some(at) == managed {
                        "<root-key>".into()
                    } else if let Some(m) = &marker {
                        t.replace(m.as_str(), "<marker>")
                    } else {
                        t.clone()
                    }
                })
                .collect();
            out.push_str(&tokens.join(" "));
            out.push('\n');
        }
        out
    }

    // `t` with every `mux-agents-<32 hex>` (a read's private buffer) written `<buffer>`.
    fn buffer_placeholder(t: &str) -> String {
        const HEAD: &str = "mux-agents-";
        let mut out = String::new();
        let mut rest = t;
        while let Some(at) = rest.find(HEAD) {
            let after = &rest[at + HEAD.len()..];
            let hex = after
                .get(..32)
                .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
            out.push_str(&rest[..at]);
            match hex {
                Some(_) => {
                    out.push_str("<buffer>");
                    rest = &after[32..];
                }
                None => {
                    out.push_str(HEAD);
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out
    }

    // A human caller in %1 with live agent `worker` (%9) and a committed agent (%8) whose pane is gone from the list.
    // The multiplexer answers each pane live in session $3, shows %9 focused, and takes %9 when a conditional kill
    // names its live launch.
    fn agents_world() -> World {
        let w = World::human("");
        w.agent_record(ID, json!({"name": "worker", "pane": "%9", "window": "@5"}));
        w.agent_record(
            "bbbbbbbbbbbb",
            json!({"name": "gone", "pane": "%8", "window": "@4"}),
        );
        w.panes(&["%9|@5|300|aaaaaaaaaaaa|worker"]);
        w.recipients_live();
        w.fakes.mux_rule("#{window_active}", 0, "%9|1|1|1\n", "");
        let killed = std::rc::Rc::new(std::cell::Cell::new(false));
        let kill = killed.clone();
        w.fakes.mux_script("if-shell", move |argv| {
            if argv.last().is_some_and(|a| a == "kill-pane -t %9") {
                kill.set(true);
            }
            Ok(Output::default())
        });
        w.fakes
            .mux_script("-t %9 #{pane_id}|#{@agent-id}", move |_| {
                let stdout = if killed.get() {
                    "|\n"
                } else {
                    "%9|aaaaaaaaaaaa\n"
                };
                Ok(Output {
                    code: 0,
                    stdout: stdout.into(),
                    stderr: String::new(),
                })
            });
        w.fakes
            .mux_rule("show-buffer", 0, "line one\nline two\n", "");
        w
    }

    // The agent's pane is %12; the side bar's split, the only call running `watch`, answers %13 in the window it
    // targets (the new view's), and the bar's proof answers that window.
    fn spawn_world() -> World {
        let w = World::human("");
        w.launches_hold();
        bar_process(&w);
        w.fakes
            .mux_rule("new-window", 0, "%12|@7|hc attach t1\n", "");
        let bar_window = std::rc::Rc::new(std::cell::RefCell::new("@1".to_string()));
        let at = bar_window.clone();
        w.fakes.mux_script("watch", move |argv| {
            let target = argv.iter().position(|a| a == "-t").unwrap() + 1;
            *at.borrow_mut() = argv[target].clone();
            Ok(Output {
                code: 0,
                stdout: format!("%13|{}|113\n", argv[target]),
                stderr: String::new(),
            })
        });
        w.fakes.mux_script("#{pane_dead}|#{pane_pid}", move |_| {
            Ok(Output {
                code: 0,
                stdout: format!("%13|{}|0|113\n", std::cell::RefCell::borrow(&bar_window)),
                stderr: String::new(),
            })
        });
        w.fakes
            .mux_rule("split-window", 0, "%12|@7|hc attach t1\n", "");
        use crate::agents::core_fixture as cf;
        cf::online(&w);
        cf::listing(&w, &crate::agents::membership::team(&w.caller()), &[]);
        w.fakes.hc_answer(Ok(crate::spawn::Out {
            stdout: r#"{"address":"t1"}"#.into(),
            ..Default::default()
        }));
        w
    }

    // A Claude agent caller in full bypass by its transcript and its pane's mode line.
    fn claude_world(home: &TempDir) -> World {
        const SID: &str = "11111111-2222-4333-8444-555555555555";
        let mut w = World::agent("");
        let mut claude = crate::testing::row(CLAUDE, crate::agents::fixture::PANE, 1500);
        claude.argv = Some(vec!["claude".into()]);
        w.fakes.process(claude);
        w.fakes.prefer_last();
        let project = home.path().join(".claude").join("projects").join("p");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join(format!("{SID}.jsonl")),
            format!("{{\"type\":\"permission-mode\",\"permissionMode\":\"bypassPermissions\",\"sessionId\":\"{SID}\"}}\n"),
        )
        .unwrap();
        w.ctx.home = home.path().to_path_buf();
        let mut env: Vec<(String, String)> = w
            .ctx
            .env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        env.push(("CLAUDE_CODE_SESSION_ID".into(), SID.into()));
        w.ctx.env = crate::ctx::Env::from_pairs(env);
        w.fakes.mux_rule("#{pane_height}", 0, "40\n", "");
        w.fakes.mux_rule(
            "capture-pane",
            0,
            "work\n  \u{23f5}\u{23f5} bypass permissions on (shift+tab to cycle)\n",
            "",
        );
        w.file("t.md", b"build it");
        w.file("b.md", b"the brief");
        w
    }

    fn sidebar_world() -> World {
        let w = World::human("");
        bar_process(&w);
        w.fakes.mux_rule("split-window", 0, "%13|@1|113\n", "");
        w
    }

    // The bar's process: pid 113, `<exe> watch`, start 1130.
    fn bar_process(w: &World) {
        let exe = w.ctx.exe.display().to_string();
        w.fakes.process(crate::proc::Row {
            pid: 113,
            ppid: 900,
            start: Some(1130),
            path: Some(exe.clone()),
            argv: Some(vec![exe, "watch".into()]),
            image: None,
        });
        // The label read back after open's guarded label write.
        w.fakes.mux_rule(
            "display-message -p -t %13 #{@agent-role}",
            0,
            "sidebar\n",
            "",
        );
        // The proof read of the bar: alive, running 113.
        w.fakes
            .mux_rule("#{pane_dead}|#{pane_pid}", 0, "%13|@1|0|113\n", "");
    }

    // The four spawn recordings and eight reply goldens all pin the complete hc run and attachment boundary.
    fn assert_spawn_calls(w: &World, failed: bool) {
        let hc = w.fakes.hc_calls();
        let run = &hc[2].1;
        let id = run.iter().find_map(|s| s.strip_prefix("mux.id=")).unwrap();
        let spec = run.iter().position(|a| a == "launcher").unwrap() + 1;
        // The run's spec is `<member>/gens/0/spec.json`.
        let folder = std::path::Path::new(&run[spec]).ancestors().nth(3).unwrap();
        let record = crate::state::fs::read_json(&folder.join("record.json"))
            .unwrap()
            .unwrap();
        let mut argv: Vec<String> = [
            "run",
            "--bg",
            "--keep",
            "--outlive-parent",
            "--no-notify",
            "--name",
        ]
        .map(String::from)
        .to_vec();
        argv.push(record["hcName"].as_str().unwrap().into());
        for label in [
            "mux.managed=1".into(),
            format!("mux.team={}", record["team"].as_str().unwrap()),
            format!("mux.id={id}"),
            "mux.gen=0".into(),
            format!("mux.name={}", record["name"].as_str().unwrap()),
        ] {
            argv.extend(["--label".into(), label]);
        }
        argv.extend([
            "--cwd".into(),
            w.ctx.cwd.to_str().unwrap().into(),
            "--json".into(),
            "--".into(),
            w.ctx.exe.to_str().unwrap().into(),
            "launcher".into(),
            crate::agents::gens::path(folder, 0, "spec")
                .to_str()
                .unwrap()
                .into(),
            "--state-root".into(),
            w.ctx.state_root.to_str().unwrap().into(),
            "--path".into(),
            w.ctx.env.get("PATH").unwrap_or("").into(),
        ]);
        let expected = vec![
            vec!["--version".into()],
            vec![
                "ls".into(),
                "--all".into(),
                "--label".into(),
                "mux.managed=1".into(),
                "--label".into(),
                format!("mux.team={}", record["team"].as_str().unwrap()),
                "--json".into(),
            ],
            argv,
        ];
        assert_eq!(
            hc.iter().map(|(_, a, _)| a.clone()).collect::<Vec<_>>(),
            expected
        );
        let calls = w.fakes.mux_calls();
        let create = calls
            .iter()
            .find(|a| a.iter().any(|t| t == "attach"))
            .unwrap();
        assert_eq!(
            &create[create.len() - 3..],
            [hc[0].0.to_str().unwrap(), "attach", "t1"]
        );
        assert!(!calls.iter().flatten().any(|t| t == "launcher"));
        // The view gets the state root as the bar does: exactly `-e MUX_AGENTS_STATE=<root>` on Unix, none on
        // Windows, whose panes inherit it.
        let env: Vec<&String> = create
            .iter()
            .enumerate()
            .filter(|(i, _)| *i > 0 && create[i - 1] == "-e")
            .map(|(_, t)| t)
            .collect();
        #[cfg(unix)]
        assert_eq!(
            env,
            [&format!("MUX_AGENTS_STATE={}", w.ctx.state_root.display())]
        );
        #[cfg(windows)]
        assert!(env.is_empty() && !create.iter().any(|t| t == "-e"));
        // V1: the pane is in view.json, never in record.json.
        let view = crate::state::fs::read_json(&folder.join("view.json")).unwrap();
        let pane = match &view {
            Some(v) if !failed => v["pane"].as_str().unwrap(),
            _ => "%12",
        };
        let bound: Vec<_> = calls
            .iter()
            .filter(|a| a[1] == "if-shell" && a[4] == pane)
            .collect();
        assert_eq!(bound.len(), if failed { 2 } else { 3 });
        for call in &bound {
            assert_eq!(call[5], "#{==:#{pane_start_command},hc attach t1}");
        }
        assert!(bound[0][6].contains("@agent-id"));
        assert!(!bound[0][6].contains("select-pane"));
        assert!(!bound[0][6].contains("allow-set-title"));
        if failed {
            assert_eq!(bound[1][6], "kill-pane -t %12");
            assert!(calls.iter().any(|a| a[1..]
                == [
                    "display-message",
                    "-p",
                    "-t",
                    "%12",
                    "#{pane_id}|#{@agent-id}"
                ]));
            // PM call 1: the view failed after the commit; the member stays, with no view.
            assert!(crate::agents::gens::committed(folder, 0).unwrap());
            assert!(view.is_none());
        } else {
            assert_eq!(
                bound[1][6],
                format!(
                    "select-pane -T {} -t {pane}",
                    record["name"].as_str().unwrap()
                )
            );
            assert_eq!(
                bound[2][6],
                format!("set-option -p -t {pane} allow-set-title off")
            );
            assert!(crate::agents::gens::committed(folder, 0).unwrap());
        }
    }

    // One finite membership snapshot for each public list/watch invocation.
    fn board_snapshot(w: &World, records: &[Value], ended: Option<&str>) {
        use crate::agents::core_fixture as cf;
        let caller = w.caller();
        cf::online(w);
        cf::listing(w, &crate::agents::membership::team(&caller), &[]);
        for record in records {
            let mut wire = cf::wire(record);
            if record["id"].as_str() == ended {
                wire["state"] = json!("finished");
                wire["reason"] = json!("killed");
            }
            cf::get(w, record["hcAddress"].as_str().unwrap(), wire);
        }
    }

    fn board_world() -> World {
        use crate::agents::core_fixture as cf;
        let w = agents_world();
        let a = cf::member(
            &w,
            ID,
            json!({"startCommand":crate::agents::fixture::launch_command("%9")}),
        );
        let b = cf::member(&w, "bbbbbbbbbbbb", json!({"name":"gone", "pane":"%8"}));
        board_snapshot(&w, &[a, b], Some("bbbbbbbbbbbb"));
        w
    }

    #[test]
    fn recorded_argv_matches_fixture() {
        let mut got = String::new();
        let mut record = |w: &World, scenario: &str, tokens: &[&str], want: u8| {
            w.fakes.clear_log();
            let (code, out) = call(w, tokens);
            assert_eq!(code, want, "{scenario}: {out}");
            w.fakes.hc_done().unwrap();
            if tokens[0] == "spawn" && want != 2 {
                let failed = scenario.ends_with("tagging fails");
                assert_spawn_calls(w, failed);
                if failed {
                    assert!(
                        out.contains("\"viewError\":\"tmux call failed\"")
                            && out.contains("\"view\":\"none\""),
                        "{scenario}: {out}"
                    );
                }
            }
            if tokens[0] == "focus" {
                assert_eq!(
                    out,
                    r#"{"ok":true,"verb":"focus","name":"worker","pane":"%9","window":"@5","sidebar":null}"#
                );
                assert_eq!(w.fakes.hc_calls().len(), 1);
            }
            if tokens[0] == "list" {
                let reply: Value = serde_json::from_str(&out).unwrap();
                let expected = if tokens.contains(&"-All") {
                    vec!["ok", "verb", "running", "endedTotal", "agents"]
                } else {
                    vec!["ok", "verb", "running", "agents"]
                };
                assert_eq!(
                    reply
                        .as_object()
                        .unwrap()
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                    expected
                );
                assert_eq!(w.fakes.hc_calls().len(), 4);
                assert_eq!(w.fakes.mux_calls().len(), 2); // Caller probe, then one membership pane list.
                assert!(crate::agents::fixture::list_call(&w.fakes.mux_calls()[1]));
            }
            got.push_str(&render(w, scenario));
            got.push('\n');
        };
        record(
            &spawn_world(),
            "spawn -Client claude -Task hi",
            &["spawn", "-Client", "claude", "-Task", "hi"],
            0,
        );
        record(
            &spawn_world(),
            "spawn -Client copilot -Task hi -Split v -Name helper",
            &[
                "spawn", "-Client", "copilot", "-Task", "hi", "-Split", "v", "-Name", "helper",
            ],
            0,
        );
        let w = spawn_world();
        w.fakes.mux_first("@mux-agents-placement", 0, "h\n", "");
        w.fakes
            .mux_first("show-options -qv -t $3 @mux-agents-sidebar", 0, "off\n", "");
        record(
            &w,
            "spawn -Client claude -Task hi, placement h, side bar off",
            &["spawn", "-Client", "claude", "-Task", "hi"],
            0,
        );
        let w = spawn_world();
        w.fakes.mux_first("set-option", 1, "", "no such pane");
        w.fakes
            .mux_rule("-t %12 #{pane_id}|#{@agent-id}", 0, "|\n", "");
        record(
            &w,
            "spawn -Client claude -Task hi, tagging fails",
            &["spawn", "-Client", "claude", "-Task", "hi"],
            0,
        );
        let home = TempDir::new();
        record(
            &claude_world(&home),
            "spawn -Client claude -TaskFile t.md -BriefFile b.md, from a Claude agent",
            &[
                "spawn",
                "-Client",
                "claude",
                "-TaskFile",
                "t.md",
                "-BriefFile",
                "b.md",
            ],
            2,
        );
        record(&World::human(""), "placement", &["placement"], 0);
        record(&World::human(""), "placement h", &["placement", "h"], 0);
        record(&board_world(), "list", &["list"], 0);
        record(&board_world(), "list -All", &["list", "-All"], 0);
        let w = agents_world();
        crate::agents::core_fixture::member(&w, ID, json!({}));
        let mut row = crate::agents::fixture::row_of("%9|@5|300|aaaaaaaaaaaa|worker", &[]);
        row.command = "hc attach taaaaaaaaaaaa".into();
        w.pane_rows(&[row]);
        crate::agents::core_fixture::online(&w);
        // The session's bar is off: focus keeps no bar, after one read.
        w.fakes
            .mux_first("show-options -qv -t $3 @mux-agents-sidebar", 0, "off\n", "");
        record(&w, "focus worker", &["focus", "worker"], 0);
        record(
            &agents_world(),
            "send worker -Body hi",
            &["send", "worker", "-Body", "hi"],
            0,
        );
        let w = agents_world();
        let a = crate::agents::core_fixture::member(&w, ID, json!({}));
        let b = crate::agents::core_fixture::member(
            &w,
            "bbbbbbbbbbbb",
            json!({"name":"gone","pane":"%8"}),
        );
        crate::agents::core_fixture::online(&w);
        crate::agents::core_fixture::listing(
            &w,
            &crate::agents::membership::team(&w.caller()),
            &[],
        );
        crate::agents::core_fixture::get(
            &w,
            "taaaaaaaaaaaa",
            crate::agents::core_fixture::wire(&a),
        );
        crate::agents::core_fixture::get(
            &w,
            "tbbbbbbbbbbbb",
            crate::agents::core_fixture::wire(&b),
        );
        record(&w, "read", &["read"], 0);
        let w = agents_world();
        crate::agents::core_fixture::member(&w, ID, json!({}));
        let mut row = crate::agents::fixture::row_of("%9|@5|300||", &[]);
        row.command = "hc attach taaaaaaaaaaaa".into();
        w.pane_rows(&[row]);
        record(
            &w,
            "read worker -Lines 5",
            &["read", "worker", "-Lines", "5"],
            0,
        );
        let w = agents_world();
        let r = crate::agents::core_fixture::member(&w, ID, json!({}));
        crate::agents::core_fixture::online(&w);
        // prelife-1c P-R3: the validating get (Running) is the last hc call before the kill.
        crate::agents::core_fixture::get(
            &w,
            "taaaaaaaaaaaa",
            crate::agents::core_fixture::wire(&r),
        );
        crate::agents::core_fixture::answer(&w, &["kill", "taaaaaaaaaaaa", "--json"], "{}");
        crate::agents::core_fixture::get(
            &w,
            "taaaaaaaaaaaa",
            crate::agents::core_fixture::wire(&r),
        );
        record(&w, "stop worker", &["stop", "worker"], 0);
        let w = World::agent(ID);
        w.agent_record(ID, json!({"pane": "%1"}));
        w.panes(&["%1|@1|100|aaaaaaaaaaaa|worker"]);
        w.file("s.md", b"parsing the config");
        record(
            &w,
            "status -BodyFile s.md, from a Claude agent",
            &["status", "-BodyFile", "s.md"],
            0,
        );
        record(
            &w,
            "report working, from a Claude agent",
            &["report", "working"],
            0,
        );
        record(&sidebar_world(), "sidebar", &["sidebar"], 0);
        let w = sidebar_world();
        w.fakes.mux_script("-l 40", |_| {
            Ok(Output {
                code: 1,
                stdout: String::new(),
                stderr: "size invalid\n".into(),
            })
        });
        record(&w, "sidebar, -l refused", &["sidebar"], 0);
        let w = World::human("");
        bar_process(&w);
        w.fakes.mux_rule(
            "show-options -wqv -t @1 @mux-agents-sidebar-id",
            0,
            "%13 113 1130\n",
            "",
        );
        w.fakes
            .mux_rule("#{pane_dead}|#{pane_pid}", 0, "%13|@1|0|113\n", "");
        w.fakes.mux_rule("#{pane_id}|#{pane_pid}", 0, "|\n", "");
        // The session's one window, the caller's @1.
        w.fakes.mux_rule("list-windows", 0, "@1\n", "");
        record(&w, "sidebar -Close", &["sidebar", "-Close"], 0);
        // watch draws only to a terminal, so its one frame is drawn through watch_on; a closed output ends it. The
        // pane answers its probe, the record names it, this process (4242, `<exe> watch`) and its start, and the
        // proof read shows the pane running 4242, so the frame reads its window's layout first.
        let w = World::human("");
        let exe = w.ctx.exe.display().to_string();
        w.fakes.forget(4242);
        w.fakes.process(crate::proc::Row {
            pid: 4242,
            ppid: crate::agents::fixture::SHELL,
            start: Some(2000),
            path: Some(exe.clone()),
            argv: Some(vec![exe, "watch".into()]),
            image: None,
        });
        w.fakes
            .mux_rule("#{pane_id}|#{@agent-role}", 0, "%1|sidebar\n", "");
        w.fakes
            .mux_rule("@mux-agents-sidebar-id", 0, "%1 4242 2000\n", "");
        w.fakes
            .mux_rule("#{pane_dead}|#{pane_pid}", 0, "%1|@1|0|4242\n", "");
        board_snapshot(&w, &[], None);
        w.fakes.clear_log();
        let request = w.request(&["watch"]);
        let reply = crate::sidebar::watch_on(
            &w.ctx,
            &request,
            true,
            &|| Box::new(crate::sidebar::input::NoInput),
            &mut |_| Err(std::io::Error::other("closed")),
        )
        .unwrap();
        w.fakes.hc_done().unwrap();
        assert_eq!(reply["ended"], "output-closed");
        assert_eq!(w.fakes.hc_calls().len(), 2); // Empty membership: version and ls, no gets.
        assert_eq!(
            w.fakes
                .mux_calls()
                .iter()
                .filter(|c| crate::agents::fixture::list_call(c))
                .count(),
            1
        );
        got.push_str(&render(&w, "watch, one frame"));
        got.push('\n');

        let fixture = include_str!("../tests/fixtures/mux-argv.txt");
        let mut want = String::new();
        for line in fixture.lines().filter(|l| !l.starts_with('#')) {
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && !want.is_empty() {
                want.push('\n');
            }
            // A Windows pane gets no environment.
            let line = if cfg!(windows) {
                line.replace(" -e MUX_AGENTS_STATE=<state>", "")
            } else {
                line.to_string()
            };
            want.push_str(&line);
            want.push('\n');
        }
        want.push('\n');
        assert_eq!(got, want);
    }

    // One exported string of tests/claude/spawn-replies.ts.
    fn reply_fixture(name: &str) -> String {
        let ts = include_str!("../tests/claude/spawn-replies.ts");
        let head = format!("export const {name} = ");
        let line = ts
            .lines()
            .find_map(|l| l.strip_prefix(&head))
            .unwrap_or_else(|| panic!("{name} is not in spawn-replies.ts"));
        serde_json::from_str(line).unwrap()
    }

    // The reply with the random id and session id replaced by the fixture's fixed ones.
    fn fixed_ids(out: &str, id: &str, session: &str) -> String {
        out.replace(id, "0123456789ab")
            .replace(session, "00000000-0000-4000-8000-000000000000")
    }

    // A spawn through the entry, JSON or -Text, with its random id and session id fixed.
    fn spawn_reply(w: &World, model: Option<&str>, text: bool) -> (u8, String) {
        let mut args = vec!["spawn", "-Client", "claude", "-Task", "hi"];
        if let Some(model) = model {
            args.extend(["-Model", model]);
        }
        if text {
            args.push("-Text");
        }
        let (code, out) = call(w, &args);
        assert_eq!(code, 0, "{out}");
        w.fakes.hc_done().unwrap();
        assert_spawn_calls(w, false);
        if text {
            assert!(out.contains("\nlife: running\nview: attached\nhcAddress: t1\nsidebar "));
            assert!(out.contains(&format!("\nmodel: {}\n", model.unwrap_or("inherited"))));
        } else {
            let reply: Value = serde_json::from_str(&out).unwrap();
            let mut keys = vec![
                "ok",
                "verb",
                "name",
                "id",
                "pane",
                "window",
                "client",
                "sessionId",
                "context",
                "reason",
                "model",
                "placement",
                "placementSource",
                "sidebar",
            ];
            if reply.get("sidebarError").is_some() {
                keys.push("sidebarError");
            }
            keys.extend(["life", "view", "hcAddress"]);
            assert_eq!(
                reply
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                keys
            );
            assert_eq!(
                (&reply["life"], &reply["view"], &reply["hcAddress"]),
                (&json!("running"), &json!("attached"), &json!("t1"))
            );
            assert_eq!(reply["model"], model.unwrap_or("inherited"));
        }
        let (id, session) = if text {
            let field = |name: &str| {
                out.lines()
                    .find_map(|l| l.strip_prefix(&format!("{name}: ")))
                    .unwrap()
                    .to_string()
            };
            (field("id"), field("sessionId"))
        } else {
            let reply: Value = serde_json::from_str(&out).unwrap();
            let field = |name: &str| reply[name].as_str().unwrap().to_string();
            (field("id"), field("sessionId"))
        };
        (code, fixed_ids(&out, &id, &session))
    }

    #[test]
    fn spawn_replies_fixture_matches() {
        // The bar opened (%13), turned off by `sidebar -Close`, and unproven after the commit (its proof failed).
        let open = || {
            let w = spawn_world();
            w.fakes
                .mux_first("new-window", 0, "%9|@5|hc attach t1\n", "");
            w
        };
        let off = || {
            let w = open();
            w.fakes.mux_first("@mux-agents-sidebar", 0, "off\n", "");
            w
        };
        let failed = || {
            let w = open();
            // A recorded bar whose proof cannot be read, and its label: no second bar.
            w.fakes.mux_first(
                "show-options -wqv -t @5 @mux-agents-sidebar-id",
                0,
                "%13 113 1130\n",
                "",
            );
            w.fakes
                .mux_first("#{pane_dead}|#{pane_pid}", 1, "", "no server");
            w.fakes
                .mux_first("#{==:#{@agent-role},sidebar}", 0, "%13|1\n", "");
            w
        };
        // A fixture's name, its world and the -Model it spawns with.
        type Case<'a> = (&'a str, &'a dyn Fn() -> World, Option<&'a str>);
        let cases: [Case; 4] = [
            ("SPAWN", &open, None),
            ("SPAWN_OFF", &off, None),
            ("SPAWN_ERROR", &failed, None),
            ("SPAWN_MODEL", &open, Some("sonnet")),
        ];
        for (name, world, model) in cases {
            for (text, kind) in [(false, "JSON"), (true, "TEXT")] {
                let fixture = format!("{name}_{kind}");
                assert_eq!(
                    spawn_reply(&world(), model, text),
                    (0, reply_fixture(&fixture)),
                    "{fixture}"
                );
            }
        }

        let w = World::human(ID);
        let (code, out) = call(&w, &["spawn", "-Client", "claude", "-Task", "hi"]);
        assert_eq!((code, out), (2, reply_fixture("TAGGED_JSON")));
        let (code, out) = call(&w, &["spawn", "-Client", "claude", "-Task", "hi", "-Text"]);
        assert_eq!((code, out), (2, reply_fixture("TAGGED_TEXT")));
    }

    #[test]
    fn policy_refusal_reason_follows_message() {
        let home = TempDir::new();
        let w = claude_world(&home);
        w.fakes
            .mux_first("capture-pane", 0, "work\n  \u{23f8} plan mode on\n", "");
        let spawn = [
            "spawn",
            "-Client",
            "claude",
            "-TaskFile",
            "t.md",
            "-BriefFile",
            "b.md",
        ];
        let message = "the caller's live policy is not full bypass (screen: other mode)";
        assert_eq!(
            call(&w, &spawn),
            (
                2,
                format!(
                    r#"{{"ok":false,"verb":"spawn","code":2,"check":"policy","message":"{message}","reason":"screen: other mode"}}"#
                )
            )
        );
        let mut text = spawn.to_vec();
        text.push("-Text");
        assert_eq!(
            call(&w, &text),
            (
                2,
                format!("code: 2\ncheck: policy\nmessage: {message}\nreason: screen: other mode")
            )
        );
    }

    #[test]
    fn list_text_shows_the_model() {
        let w = World::human("");
        let record = crate::agents::core_fixture::member(
            &w,
            ID,
            json!({"model":"sonnet", "startCommand":crate::agents::fixture::launch_command("%9")}),
        );
        w.panes(&["%9|@5|300|aaaaaaaaaaaa|worker"]);
        board_snapshot(&w, &[record], None);
        let (code, out) = call(&w, &["list", "-Text"]);
        w.fakes.hc_done().unwrap();
        assert_eq!(code, 0, "{out}");
        // The role column follows the model; a member spawned with no -Role leaves it empty. The status time and the
        // ping columns come last: no status, no open ping, so empty, empty, False.
        assert_eq!(
            out,
            format!(
                "running: 1\nworker  claude  %9  @5  brief  %1  {}  /work  1970-01-01T00:00:00.0000000Z  running  build it  task  0  0  sonnet    working      running  attached  taaaaaaaaaaaa      False",
                crate::agents::fixture::SESSION_ID
            )
        );
    }

    #[test]
    fn list_text_paints_names_in_their_hue_on_a_terminal() {
        let mut w = World::human("");
        let a = crate::agents::core_fixture::member(
            &w,
            ID,
            json!({"name":"worker", "color":"magenta", "startCommand":crate::agents::fixture::launch_command("%9")}),
        );
        let b = crate::agents::core_fixture::member(
            &w,
            "bbbbbbbbbbbb",
            json!({"name":"done", "pane":"%8"}),
        );
        let ended = w.folder("bbbbbbbbbbbb");
        let records = [a, b];
        crate::agents::fixture::write(
            &ended.join("notice.json"),
            json!({"kind": "stopped", "exitCode": null, "at": "x"}),
        );
        w.panes(&["%9|@5|300|aaaaaaaaaaaa|worker"]);
        let base: Vec<(String, String)> = w
            .ctx
            .env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let mut with = |tty: bool, extra: &[(&str, &str)]| {
            let mut env = base.clone();
            env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
            w.ctx.env = crate::ctx::Env::from_pairs(env);
            w.ctx.tty = tty;
            board_snapshot(&w, &records, Some("bbbbbbbbbbbb"));
            let (code, out) = call(&w, &["list", "-All", "-Text"]);
            w.fakes.hc_done().unwrap();
            assert_eq!(code, 0, "{out}");
            out
        };
        // Off a terminal, or with NO_COLOR: plain, as before.
        let plain = with(false, &[]);
        assert!(
            plain
                .lines()
                .nth(2)
                .unwrap()
                .ends_with("running  attached  taaaaaaaaaaaa      False")
        );
        assert!(
            plain
                .lines()
                .nth(3)
                .unwrap()
                .starts_with("done  claude      brief"),
            "{plain}"
        );
        assert!(!plain.contains("magenta"));
        assert!(!plain.contains('\u{1b}'), "{plain}");
        assert_eq!(with(true, &[("NO_COLOR", "1")]), plain);
        // On a terminal (or forced): the live name in its hue, the ended name dim; nothing else changes.
        let colored = with(true, &[]);
        assert_eq!(with(false, &[("FORCE_COLOR", "1")]), colored);
        let lines: Vec<&str> = colored.lines().collect();
        assert!(
            lines[2].starts_with("\u{1b}[35mworker\u{1b}[0m  claude  %9"),
            "{colored}"
        );
        assert!(
            lines[3].starts_with("\u{1b}[2mdone\u{1b}[0m  claude"),
            "{colored}"
        );
        assert_eq!(
            colored
                .replace("\u{1b}[35m", "")
                .replace("\u{1b}[2m", "")
                .replace("\u{1b}[0m", ""),
            plain
        );
        // The bar paints the same agent the same way.
        let bar = crate::sidebar::format_board(
            json!({"running": 1, "endedTotal": 0, "agents": [
                {"name": "worker", "state": "running", "age": 5, "unread": 0, "color": "magenta"}
            ]})
            .as_object(),
            &[],
            crate::sidebar::Size {
                width: 40,
                height: 9,
            },
            crate::sidebar::Look {
                color: true,
                ascii: false,
                dumb: false,
            },
        );
        // The worker's name line, wherever its section puts it, is painted in its hue.
        assert!(
            bar.iter().any(|l| l.contains("\u{1b}[35mworker\u{1b}[0m")),
            "{bar:?}"
        );
        // JSON is never colored.
        w.ctx.tty = true;
        board_snapshot(&w, &records, Some("bbbbbbbbbbbb"));
        let (code, output) = call(&w, &["list", "-All"]);
        w.fakes.hc_done().unwrap();
        assert_eq!(code, 0, "{output}");
        assert!(!output.contains('\u{1b}'));
        let reply: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(
            reply
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["ok", "verb", "running", "endedTotal", "agents"]
        );
        assert_eq!(reply["agents"][0]["color"], "magenta");
        assert_eq!(reply["agents"][1]["pane"], Value::Null);
        assert_eq!(reply["agents"][1]["window"], Value::Null);
    }

    #[test]
    fn usage_refusal_keeps_a_known_verb_and_its_text() {
        let w = World::human("");
        let list = "usage: mux-agent list [-All] [-Text]";
        assert_eq!(
            call(&w, &["LIST", "-Bogus"]),
            (
                2,
                format!(
                    r#"{{"ok":false,"verb":"list","code":2,"check":"usage","message":"{list}"}}"#
                )
            )
        );
        // -Text anywhere among the tokens, even after the one refused.
        for tokens in [
            &["list", "-Bogus", "-Text"][..],
            &["list", "-text", "-Bogus"],
            &["list", "x", "-TEXT"],
        ] {
            assert_eq!(
                call(&w, tokens),
                (2, format!("code: 2\ncheck: usage\nmessage: {list}")),
                "{tokens:?}"
            );
        }
        // An unknown or missing verb has no usage line of its own: no verb, and JSON whatever -Text says.
        for tokens in [&["bogus", "-Text"][..], &["-Text"], &[]] {
            let (code, out) = call(&w, tokens);
            assert_eq!(code, 2, "{tokens:?}");
            assert!(
                out.starts_with(r#"{"ok":false,"verb":null,"code":2,"check":"usage""#),
                "{out}"
            );
        }
        // `-Text` given as a value (a message body) is that value, never the switch: the refusal stays JSON.
        for tokens in [
            &["send", "-Body", "-Text"][..],
            &["send", "alice", "-Body", "-Text", "-Bogus"],
            &["send", "-Bogus", "alice", "-Body", "-text"],
        ] {
            let (code, out) = call(&w, tokens);
            assert_eq!(code, 2, "{tokens:?}");
            assert!(
                out.starts_with(r#"{"ok":false,"verb":"send","code":2,"check":"usage""#),
                "{tokens:?}: {out}"
            );
        }
        // A switch after a value still counts.
        let (_, out) = call(&w, &["send", "alice", "-Body", "hi", "-Bogus", "-Text"]);
        assert!(out.starts_with("code: 2\ncheck: usage\n"), "{out}");
    }

    #[test]
    fn version_needs_no_providers() {
        // The providers are never built: a state root that cannot be built does not stop it.
        let no_ctx = || refuse::<Ctx>(1, "state", "MUX_AGENTS_STATE is not an absolute path");
        let version = env!("CARGO_PKG_VERSION");
        let features = [
            cfg!(feature = "live").then_some(r#""live""#),
            cfg!(feature = "test-panic").then_some(r#""test-panic""#),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(",");
        let json = format!(
            r#"{{"ok":true,"verb":"version","version":"{version}","debugAssertions":{},"features":[{features}]}}"#,
            cfg!(debug_assertions)
        );
        for tokens in [
            &["version"][..],
            &["VERSION"],
            &["--version"],
            &["--Version"],
        ] {
            assert_eq!(run(&args(tokens), no_ctx), (0, json.clone()), "{tokens:?}");
        }
        for tokens in [&["version", "-Text"][..], &["--version", "-text"]] {
            assert_eq!(
                run(&args(tokens), no_ctx),
                (0, format!("version {version}")),
                "{tokens:?}"
            );
        }
        assert_eq!(
            run(&args(&["version", "x"]), no_ctx),
            (
                2,
                r#"{"ok":false,"verb":"version","code":2,"check":"usage","message":"usage: mux-agent version [-Text]"}"#
                    .to_string()
            )
        );
        // Any other verb still builds the providers first.
        assert_eq!(
            run(&args(&["list"]), no_ctx),
            (
                1,
                r#"{"ok":false,"verb":null,"code":1,"check":"state","message":"MUX_AGENTS_STATE is not an absolute path"}"#
                    .to_string()
            )
        );
        // The generic usage line lists it.
        let w = World::human("");
        assert!(call(&w, &["bogus"]).1.contains("|stop|up|version|watch>"));
    }

    #[test]
    fn launcher_subcommand_hidden_from_usage() {
        // Not a verb: neither the table nor the usage text names it, and the parser refuses it as unknown.
        assert!(VERBS.iter().all(|d| d.name != "launcher"));
        let (code, check) = usage_of(&["launcher", "/s/spec.json"]);
        assert_eq!((code, check), (2, "usage"));
        let w = World::human("");
        let (code, out) = call(&w, &["launcher", "/s/spec.json"]);
        assert_eq!(code, 2);
        assert!(!out.contains("launcher"), "{out}");
        // Only the exact six-argument form reaches the launcher; the v0.2 `launcher <spec>` no longer does.
        assert_eq!(
            launcher_spec(&args(&[
                "launcher",
                "/s/spec.json",
                "--state-root",
                "/s",
                "--path",
                "p"
            ])),
            Some("/s/spec.json")
        );
        for tokens in [
            &["launcher", "/s/spec.json"][..],
            &["launcher"],
            &["launcher", "a", "b"],
            &["Launcher", "/s/spec.json"],
            &["list", "/s/spec.json"],
            &[],
        ] {
            assert_eq!(launcher_spec(&args(tokens)), None, "{tokens:?}");
        }
    }

    #[test]
    fn a_refusal_names_its_leftover_session() {
        let mut r = Refusal::internal("x");
        r.leftover = Some("p-1".into());
        assert_eq!(failure(Some("up"), &r)["leftoverSession"], "p-1");
        assert!(!failure(Some("up"), &Refusal::internal("x")).contains_key("leftoverSession"));
    }
}

#[cfg(test)]
#[test]
fn stop_hc_wire_order() {
    use crate::agents::{
        core_fixture as cf,
        fixture::{ID, World},
    };
    let w = World::agent("");
    let r = cf::member(&w, ID, serde_json::json!({}));
    for (tokens, want) in [
        (
            vec!["stop", "worker"],
            r#"{"ok":true,"verb":"stop","name":"worker","hcAddress":"taaaaaaaaaaaa","life":"running"}"#,
        ),
        (
            vec!["stop", "worker", "-Text"],
            "name: worker\nhcAddress: taaaaaaaaaaaa\nlife: running",
        ),
    ] {
        cf::online(&w);
        // prelife-1c P-R3: the validating get (Running) is the last hc call before the kill.
        cf::get(&w, "taaaaaaaaaaaa", cf::wire(&r));
        cf::answer(&w, &["kill", "taaaaaaaaaaaa", "--json"], "{}");
        cf::get(&w, "taaaaaaaaaaaa", cf::wire(&r));
        let args = tokens.into_iter().map(str::to_string).collect::<Vec<_>>();
        assert_eq!(run(&args, || Ok(&w.ctx)), (0, want.into()));
        w.fakes.hc_done().unwrap();
    }
}

#[cfg(test)]
#[test]
fn named_read_dispatch_is_guarded_and_never_reattaches() {
    use crate::agents::{
        core_fixture as cf,
        fixture::{ID, World, row_of},
    };
    for attached in [false, true] {
        let w = World::human("");
        cf::member(&w, ID, serde_json::json!({}));
        if attached {
            let mut row = row_of("%9|@5|300||", &[]);
            row.command = "hc attach taaaaaaaaaaaa".into();
            w.pane_rows(&[row]);
        } else {
            w.panes(&[]);
        }
        w.fakes.mux_rule("show-buffer", 0, "one\ntwo\n", "");
        for text in [false, true] {
            let mut args = vec!["read", "worker", "-Lines", "1"];
            if text {
                args.push("-Text");
            }
            let args = args.into_iter().map(str::to_string).collect::<Vec<_>>();
            let got = run(&args, || Ok(&w.ctx));
            let want = match (attached, text) {
                (true, false) => (
                    0,
                    r#"{"ok":true,"verb":"read","name":"worker","pane":"%9","text":"two"}"#,
                ),
                (true, true) => (0, "name: worker\npane: %9\ntext: two"),
                (false, false) => (
                    2,
                    r#"{"ok":false,"verb":"read","code":2,"check":"target","message":"the agent has no live view; run focus worker"}"#,
                ),
                (false, true) => (
                    2,
                    "code: 2\ncheck: target\nmessage: the agent has no live view; run focus worker",
                ),
            };
            assert_eq!(got, (want.0, want.1.into()));
            w.fakes.hc_done().unwrap();
        }
        assert!(
            !w.fakes
                .mux_calls()
                .iter()
                .any(|a| a[1] == "new-window" || a[1] == "split-window")
        );
        assert!(!w.folder(ID).join("notice.json").exists());
    }
}

#[cfg(test)]
#[test]
fn mailbox_hc_dispatch_keeps_json_and_text_order() {
    use crate::agents::{
        core_fixture as cf,
        fixture::{ID, World},
        membership,
    };
    for (text, want) in [
        (
            false,
            r#"{"ok":true,"verb":"read","batch":"{batch}","ids":["exit-aaaaaaaaaaaa"],"text":"[mux-agent from worker (%9) #exit-aaaaaaaaaaaa]\nworker exited with code 7.\n"}"#,
        ),
        (
            true,
            // No read-specific text form yet (4b-i): the generic renderer prints each field.
            "batch: {batch}\nexit-aaaaaaaaaaaa\ntext: [mux-agent from worker (%9) #exit-aaaaaaaaaaaa]\nworker exited with code 7.\n",
        ),
    ] {
        let w = World::human("");
        w.clock("2026-10-29T12:00:00.0000000Z");
        let r = cf::member(&w, ID, serde_json::json!({}));
        w.panes(&[]);
        let mut t = cf::wire(&r);
        t["state"] = "finished".into();
        t["reason"] = "exited".into();
        t["exit_code"] = 7.into();
        cf::online(&w);
        cf::listing(&w, &membership::team(&w.caller()), &[]);
        cf::get(&w, "taaaaaaaaaaaa", t);
        let mut args = vec!["read".to_string()];
        if text {
            args.push("-Text".into());
        }
        // A receipt's batch id is fresh (4b-i): the expected reply names the one it served, nothing else varies.
        let got = run(&args, || Ok(&w.ctx));
        // A person reads its pane mailbox, `pane-1`.
        let receipt = crate::agents::receipt::load(&w.state().join("mail"), "pane-1").unwrap();
        let batch = receipt.pending.expect("served, not acked").batch;
        assert_eq!(got, (0, want.replace("{batch}", &batch)));
        w.fakes.hc_done().unwrap();
    }
}
