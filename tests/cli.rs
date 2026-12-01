//! The entry end to end: argv in, one reply line and an exit code out (MuxAgents.ps1:29-57, 1673-1681).

#[path = "support/private_env.rs"]
mod private_env;

use private_env::{fixture_dir, private_env};
use std::process::Command;

#[path = "support/pty_host.rs"]
mod pty_host;

const NL: &str = if cfg!(windows) { "\r\n" } else { "\n" };

// Never inside the caller's own multiplexer: no endpoint, so no call can reach a real server. Never in a herdr terminal
// either: run from one, every verb would refuse `herdr` before the check a test names. Nor in a Claude Code background
// job: its CLAUDE_JOB_DIR would turn every `endpoint` into `background`. Never with the caller's hc core: a private
// HOME, XDG_RUNTIME_DIR and HC_SESSION, and no inherited HC_*.
fn command(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mux-agent"));
    private_env(&mut command, &fixture_dir("mxit-"));
    command.args(args);
    for name in [
        "MUX_AGENTS_TEST_PANIC",
        "TMUX",
        "RMUX",
        "TMUX_PANE",
        "SANDBOX_RUNTIME",
        "MUX_AGENTS_STATE",
        "HC_TERMINAL_ID",
        "CLAUDE_JOB_DIR",
    ] {
        command.env_remove(name);
    }
    command
}

fn mux_agent(args: &[&str]) -> (i32, String, String) {
    output(command(args))
}

// What `verb` outside any pane replies from this process: `expected`, or, when this process itself runs under a real
// pty host, the binary's exact `background` refusal. The actual reply is compared with it, never replaced.
fn outside(expected: (i32, String, String), verb: &str) -> (i32, String, String) {
    pty_host::outside_reply(expected, verb, false, NL)
}

fn output(mut command: Command) -> (i32, String, String) {
    let out = command.output().unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    (
        out.status.code().unwrap(),
        text(out.stdout),
        text(out.stderr),
    )
}

// An unknown or missing verb: no verb named.
fn usage(message: &str) -> (i32, String, String) {
    let line =
        format!(r#"{{"ok":false,"verb":null,"code":2,"check":"usage","message":"{message}"}}{NL}"#);
    (2, line, String::new())
}

// A known verb's own usage refusal names it.
fn verb_usage(verb: &str, message: &str) -> (i32, String, String) {
    let line = format!(
        r#"{{"ok":false,"verb":"{verb}","code":2,"check":"usage","message":"{message}"}}{NL}"#
    );
    (2, line, String::new())
}

// Outside a multiplexer pane, a request that parses and passes its own checks reaches this refusal; with neither
// RMUX nor TMUX set it names both.
fn endpoint(verb: &str) -> (i32, String, String) {
    endpoint_in(verb, "a tmux or rmux")
}

fn endpoint_in(verb: &str, mux: &str) -> (i32, String, String) {
    let line = format!(
        r#"{{"ok":false,"verb":"{verb}","code":1,"check":"endpoint","message":"not inside {mux} pane"}}{NL}"#
    );
    (1, line, String::new())
}

const SPAWN: &str = "usage: mux-agent spawn -Client <claude|copilot> [-Task <text>] [-TaskFile <path>] [-BriefFile <path>] [-Name <name>] [-Model <model>] [-Split <value>] [-Tab] [-NoFork] [-Context <fork|brief>] [-Effort <low|medium|high>] [-Role <name>] [-Text]";
const LIST: &str = "usage: mux-agent list [-All] [-Text]";
const FOCUS: &str = "usage: mux-agent focus (<name> | -Next | -Prev) [-Text]";
const READ: &str = "usage: mux-agent read [-Wait <seconds> | -Deliver | -Id <id> | -Count | -Cancel] [-Ack <batch>] | read <name> [-Lines <n>] [-Text]";

#[test]
fn no_args_usage_exit_2() {
    let all = usage(
        "usage: mux-agent <answer|board|drop|focus|goal|kept|list|note|notes|notify|open|peek|ping|placement|read|report|restore|resume|send|sidebar|spawn|status|stop|up|version|watch> ...",
    );
    assert_eq!(mux_agent(&[]), all);
    assert_eq!(mux_agent(&["bogus", "-Text"]), all);
    assert_eq!(mux_agent(&["-Text"]), all);
}

// What the parser hands the verb (canonical names, values, -Text, every verb's bounds) is checked by the
// unit tests in src/cli.rs; these check the bytes and exit code the entry produces.
#[test]
fn verb_and_flags_match_without_case() {
    let text = (
        1,
        format!("code: 1\ncheck: endpoint\nmessage: not inside a tmux or rmux pane{NL}"),
        String::new(),
    );
    assert_eq!(
        mux_agent(&["LIST", "-all", "-TEXT"]),
        pty_host::outside_reply(text, "list", true, NL)
    );
    assert_eq!(
        mux_agent(&["List", "-ALL"]),
        outside(endpoint("list"), "list")
    );
    // No task: the verb's own usage refusal, so the verb is named.
    let spawn_usage = format!(
        r#"{{"ok":false,"verb":"spawn","code":2,"check":"usage","message":"{SPAWN}"}}{NL}"#
    );
    assert_eq!(
        mux_agent(&["spawn", "-client", "claude", "-NOFORK"]),
        (2, spawn_usage, String::new())
    );
    // A value flag takes the next token whatever it looks like, so this -Text is the task.
    assert_eq!(
        mux_agent(&["spawn", "-Client", "claude", "-Task", "-Text"]),
        outside(endpoint("spawn"), "spawn")
    );
}

#[test]
fn value_flag_twice_is_usage() {
    assert_eq!(
        mux_agent(&["spawn", "-Client", "claude", "-Client", "copilot"]),
        verb_usage("spawn", SPAWN)
    );
    assert_eq!(
        mux_agent(&["spawn", "-Client", "claude", "-client", "copilot"]),
        verb_usage("spawn", SPAWN)
    );
    assert_eq!(mux_agent(&["spawn", "-Client"]), verb_usage("spawn", SPAWN));
    // Switches and -Text may repeat.
    assert_eq!(mux_agent(&["list", "-All", "-All", "-Text", "-Text"]).0, 1);
}

#[test]
fn unknown_dash_token_is_usage() {
    assert_eq!(mux_agent(&["list", "-Bogus"]), verb_usage("list", LIST));
    assert_eq!(mux_agent(&["list", "-"]), verb_usage("list", LIST));
    assert_eq!(
        mux_agent(&["focus", "-All", "x"]),
        verb_usage("focus", FOCUS)
    );
    assert_eq!(mux_agent(&["list", "--All"]), verb_usage("list", LIST));
}

// A known verb's usage refusal honours -Text wherever it stands; an unknown verb's stays JSON with no verb.
#[test]
fn usage_refusal_keeps_verb_and_text() {
    let text = (
        2,
        format!("code: 2\ncheck: usage\nmessage: {LIST}{NL}"),
        String::new(),
    );
    assert_eq!(mux_agent(&["list", "-Bogus", "-Text"]), text);
    assert_eq!(mux_agent(&["LIST", "-text", "x"]), text);
    let all = usage(
        "usage: mux-agent <answer|board|drop|focus|goal|kept|list|note|notes|notify|open|peek|ping|placement|read|report|restore|resume|send|sidebar|spawn|status|stop|up|version|watch> ...",
    );
    assert_eq!(mux_agent(&["bogus", "-Bogus", "-Text"]), all);
}

// version needs no pane, no state root and no caller: it answers outside a multiplexer, with a state root that
// would refuse every other verb.
#[test]
fn version_outside_mux() {
    let version = env!("CARGO_PKG_VERSION");
    // The binary under test is a debug build with the features this test run enabled.
    let features = [
        cfg!(feature = "live").then_some(r#""live""#),
        cfg!(feature = "test-panic").then_some(r#""test-panic""#),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(",");
    let json = (
        0,
        format!(
            r#"{{"ok":true,"verb":"version","version":"{version}","debugAssertions":true,"features":[{features}]}}{NL}"#
        ),
        String::new(),
    );
    let text = (0, format!("version {version}{NL}"), String::new());
    assert_eq!(mux_agent(&["version"]), json);
    assert_eq!(mux_agent(&["--version"]), json);
    assert_eq!(mux_agent(&["version", "-Text"]), text);
    assert_eq!(mux_agent(&["--version", "-Text"]), text);
    for args in [&["version"][..], &["--version"]] {
        let mut call = command(args);
        call.env("MUX_AGENTS_STATE", "relative/state")
            .env("SANDBOX_RUNTIME", "1");
        assert_eq!(output(call), json, "{args:?}");
    }
    assert_eq!(
        mux_agent(&["version", "x"]),
        verb_usage("version", "usage: mux-agent version [-Text]")
    );
}

#[test]
fn positional_bounds() {
    assert_eq!(mux_agent(&["focus"]), verb_usage("focus", FOCUS));
    assert_eq!(mux_agent(&["focus", "a", "b"]), verb_usage("focus", FOCUS));
    assert_eq!(
        mux_agent(&["focus", "a"]),
        outside(endpoint("focus"), "focus")
    );
    assert_eq!(mux_agent(&["list", "x"]), verb_usage("list", LIST));
    assert_eq!(mux_agent(&["read"]), outside(endpoint("read"), "read"));
    assert_eq!(
        mux_agent(&["read", "a", "-Lines", "5"]),
        outside(endpoint("read"), "read")
    );
    assert_eq!(mux_agent(&["read", "a", "b"]), verb_usage("read", READ));
    assert_eq!(
        mux_agent(&["watch", ""]),
        verb_usage("watch", "usage: mux-agent watch [-Text]")
    );
}

#[test]
fn list_outside_mux_refuses_endpoint_1() {
    assert_eq!(mux_agent(&["list"]), outside(endpoint("list"), "list"));
    assert_eq!(
        mux_agent(&["list", "-All"]),
        outside(endpoint("list"), "list")
    );
}

// The outside-pane fixture holds whatever the session running the tests leaked: a Claude Code background job's
// CLAUDE_JOB_DIR must not turn its `endpoint` into `background`. This test runs the endpoint test again in a process of
// its own with the variable set, as a background session would run the suite.
#[test]
fn the_outside_pane_fixture_ignores_a_leaked_job_dir() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "list_outside_mux_refuses_endpoint_1",
            "--test-threads",
            "1",
        ])
        .env("CLAUDE_JOB_DIR", "/jobs/example")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

// The shared pty-host check reads a fake table: a host in Claude Code's exact form above the process counts, wherever it
// is; none, the short or option-value forms, or a table that ends at an unreadable row do not.
#[test]
fn the_pty_host_check_finds_an_exact_host_above_the_process() {
    // Each row's executable is its command line's first word, which the product's recognizer reads.
    let row = |pid: u32, ppid: u32, argv: &[&str]| mux_agent::proc::Row {
        pid,
        ppid,
        start: Some(i64::from(pid)),
        path: Some(argv[0].to_string()),
        argv: Some(argv.iter().map(|a| a.to_string()).collect()),
        image: None,
    };
    let claude = if cfg!(windows) {
        "C:/opt/claude.exe"
    } else {
        "/opt/claude"
    };
    let exact = [
        claude,
        "--bg-pty-host",
        "/s.sock",
        "100",
        "48",
        "--",
        "/opt/claude",
    ];
    let mut other = exact;
    other[0] = "/bin/other";
    let table = |host: &[&str]| {
        vec![
            row(1, 0, &["launchd"]),
            row(6, 1, &["/opt/claude", "daemon", "run"]),
            row(7, 6, host),
            row(8, 7, &["/opt/claude", "--session-id", "x"]),
            row(9, 8, &["/bin/zsh", "-c", "cargo test"]),
            row(10, 9, &["cli-test"]),
        ]
    };
    let below = |rows: Vec<mux_agent::proc::Row>| {
        pty_host::below_pty_host_in(10, |pid| rows.iter().find(|r| r.pid == pid).cloned())
    };
    assert!(below(table(&exact)));
    for host in [
        &["/opt/claude", "--bg-pty-host", "/s.sock"][..],
        &[
            "/opt/claude",
            "--append-system-prompt",
            "--bg-pty-host",
            "/s",
            "1",
            "1",
            "--",
            "x",
        ],
        &["/bin/other"],
        // The exact tail on an executable that is no Claude client.
        &other,
    ] {
        assert!(!below(table(host)), "{host:?}");
    }
    // A parent that started after its child is a reused pid: the walk ends there, so the host above is not reached.
    let mut newer = table(&exact);
    newer.iter_mut().find(|r| r.pid == 7).unwrap().start = Some(50);
    assert!(!below(newer));
    // The host is never reached through a row that cannot be read.
    let mut gap = table(&exact);
    gap.retain(|r| r.pid != 8);
    assert!(!below(gap));
}

// The refusal names the multiplexer the caller's variable names, even when its value is unusable: RMUX before TMUX.
#[test]
fn endpoint_refusal_names_the_mux() {
    for (vars, mux) in [
        (&[("TMUX", "relative,1,0")][..], "a tmux"),
        (&[("RMUX", "relative,1,0")], "an rmux"),
        (
            &[("RMUX", "relative,1,0"), ("TMUX", "relative,1,0")],
            "an rmux",
        ),
        (&[("RMUX", ""), ("TMUX", "relative,1,0")], "a tmux"),
    ] {
        let mut call = command(&["list"]);
        call.envs(vars.iter().copied());
        assert_eq!(
            output(call),
            outside(endpoint_in("list", mux), "list"),
            "{vars:?}"
        );
    }
}

// The hidden pane entry reads only a spec.json inside the state root; it is not a verb, so its refusal goes to
// stderr, not a JSON reply.
#[test]
fn launcher_relative_spec_exit_2() {
    let root = std::env::temp_dir();
    let root = root.to_str().unwrap();
    let (code, stdout, stderr) =
        mux_agent(&["launcher", "spec.json", "--state-root", root, "--path", ""]);
    assert_eq!(
        (code, stdout.as_str(), stderr.trim_end()),
        (
            2,
            "",
            "mux-agent: the launch spec is outside the state folder"
        )
    );
    // The v0.2 two-argument form is no launch any more: it is a usage refusal like any unknown verb.
    let (code, stdout, _) = mux_agent(&["launcher", "spec.json"]);
    assert_eq!(code, 2);
    assert!(stdout.contains(r#""check":"usage""#), "{stdout}");
}

// The providers are built before the arguments are parsed, as the reference's entry did, so a bad state root
// refuses with no verb even for a call that would not parse.
#[cfg(unix)]
#[test]
fn relative_state_root_refuses_state_1() {
    let want = (
        1,
        format!(
            r#"{{"ok":false,"verb":null,"code":1,"check":"state","message":"MUX_AGENTS_STATE is not an absolute path"}}{NL}"#
        ),
        String::new(),
    );
    for args in [&["list"][..], &["bogus"], &["list", "-Text"], &[]] {
        let mut call = command(args);
        call.env("MUX_AGENTS_STATE", "relative/state");
        assert_eq!(output(call), want, "{args:?}");
    }
}

// A relative HOME would resolve against the cwd, where a planted transcript could pass a check; with a valid state
// root it still refuses before any verb runs.
#[cfg(unix)]
#[test]
fn relative_home_refuses_state_1() {
    let state = std::env::temp_dir();
    assert!(state.is_absolute());
    let mut call = command(&["list"]);
    call.env("MUX_AGENTS_STATE", &state)
        .env("HOME", "relative/home");
    assert_eq!(
        output(call),
        (
            1,
            format!(
                r#"{{"ok":false,"verb":null,"code":1,"check":"state","message":"HOME is not an absolute path"}}{NL}"#
            ),
            String::new()
        )
    );
}

// `watch` reaches its own handler through the verb table: with stdout a pipe it refuses as only watch does.
#[test]
fn watch_dispatches_to_watch_handler() {
    assert_eq!(
        mux_agent(&["watch"]),
        (
            2,
            format!(
                r#"{{"ok":false,"verb":"watch","code":2,"check":"usage","message":"watch draws only to a terminal: it runs in the side-bar pane"}}{NL}"#
            ),
            String::new()
        )
    );
}

// a Copilot hook runs `report -Quiet`; the binary prints nothing at all (not even a line end) and exits 0, here
// outside a multiplexer where report refuses.
#[test]
fn report_quiet_prints_no_byte() {
    let mut c = Command::new(env!("CARGO_BIN_EXE_mux-agent"));
    private_env(&mut c, &fixture_dir("mxit-"));
    let out = c.args(["report", "working", "-Quiet"]).output().unwrap();
    assert_eq!(
        (out.status.code(), out.stdout, out.stderr),
        (Some(0), Vec::new(), Vec::new())
    );
}

#[cfg(feature = "live")]
#[test]
fn scoped_launcher_runs_once_with_explicit_context() {
    use serde_json::{Value, json};
    use std::{fs, path::PathBuf};
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let t = Temp(
        fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("mux-scope-{}", mux_agent::util::hex_id().unwrap())),
    );
    // A server key is 16 lowercase hex (`gens::plain_key`); a generation spec under any other folder names no member.
    const KEY: &str = "0123456789abcdef";
    for sub in ["bin", "work", &format!("state/{KEY}/agents/aaaaaaaaaaaa")] {
        fs::create_dir_all(t.0.join(sub)).unwrap();
    }
    let bin = t.0.join("bin");
    let work = t.0.join("work");
    let state = t.0.join("state");
    let folder = state.join(KEY).join("agents").join("aaaaaaaaaaaa");
    // a3c call 45: only a generation's spec launches (launch-1 G7). Generation 0 pending, as Task 3's `gen_setup_of`
    // places it: a lifecycle record naming it, and gens/0's spec, launch and commit agreeing on id, hc name and session.
    let gen0 = folder.join("gens").join("0");
    fs::create_dir_all(&gen0).unwrap();
    let spec = gen0.join("spec.json");
    let (sid, hc_name) = ("0f11fc2f-2032-48ef-a920-4af2a8e5af50", "m0123abcd");
    fs::copy(
        env!("CARGO_BIN_EXE_fake-client"),
        bin.join(format!("claude{}", std::env::consts::EXE_SUFFIX)),
    )
    .unwrap();
    fs::write(&spec, json!({"schema":1,"id":"aaaaaaaaaaaa","generation":"0","sessionId":sid,"client":"claude","flags":["--dangerously-skip-permissions","--effort","high"],"args":["--session-id",sid]}).to_string()).unwrap();
    fs::write(
        gen0.join("launch.json"),
        json!({"hcName": hc_name, "launcherArgv": [], "sessionId": sid}).to_string(),
    )
    .unwrap();
    fs::write(
        gen0.join("commit.json"),
        json!({"committed": true}).to_string(),
    )
    .unwrap();
    fs::write(state.join(KEY).join("server.json"), "{}").unwrap();
    fs::write(
        folder.join("record.json"),
        json!({"id":"aaaaaaaaaaaa","name":"worker","session":"$3","parentPane":"%1","pane":"%9","lifecycle":1,
            "pending":{"gen":0,"kind":"spawn","hcName":hc_name,"sessionId":sid}})
            .to_string(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&state, &state.join(KEY), &state.join(KEY).join("agents")] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    fs::write(t.0.join("quit"), "").unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_mux-agent"))
            .args([
                "launcher",
                spec.to_str().unwrap(),
                "--state-root",
                state.to_str().unwrap(),
                "--path",
                bin.to_str().unwrap(),
            ])
            .current_dir(&work)
            .env("MUX_AGENTS_STATE", "relative-hostile-root")
            .env("PATH", "")
            .env("MUX_IT_DIR", &t.0)
            .env("MUX_IT_EXIT", "0")
            .env_remove("MUX_AGENTS_TEST_PANIC")
            .env_remove("TMUX")
            .env_remove("RMUX")
            .env_remove("TMUX_PANE")
            .output()
            .unwrap()
    };
    let first = run();
    assert!(first.status.success(), "scoped launch failed: {first:?}");
    assert!(folder.join("gens/0.claim").is_file());
    let log = fs::read_to_string(t.0.join("clients.log")).unwrap();
    let pid = log.trim();
    let client: Value =
        serde_json::from_slice(&fs::read(t.0.join(format!("client.{pid}.json"))).unwrap()).unwrap();
    let state_text = state.display().to_string();
    let work_text = work.display().to_string();
    assert_eq!(client["env"]["MUX_AGENTS_STATE"], state_text);
    assert_eq!(
        client["cwd"].as_str().unwrap().trim_start_matches(r"\\?\"),
        work_text.trim_start_matches(r"\\?\")
    );
    assert_eq!(client["env"]["CLAUDE_CODE_SESSION_ID"], Value::Null);
    // The client the launcher starts (whose startup thread runs mux-agent) has the private env: the fixture's own
    // HOME, and no hc or multiplexer variable of the runner.
    assert_eq!(
        client["env"]["HOME"],
        t.0.join("home").display().to_string(),
        "{client}"
    );
    for name in ["HC_TERMINAL_ID", "TMUX", "TMUX_PANE", "RMUX"] {
        assert_eq!(client["env"][name], Value::Null, "{name}: {client}");
    }
    assert!(run().status.success());
    assert_eq!(fs::read_to_string(t.0.join("clients.log")).unwrap(), log);
    assert!(!folder.join("notice.json").exists());
    assert!(!gen0.join("notice.json").exists());
}

#[test]
fn hold_runs_until_its_release_file() {
    use std::{
        thread::sleep,
        time::{Duration, Instant},
    };
    let dir = std::env::temp_dir().join(format!("mux-hold-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let release = dir.join("r.release");
    let mut child = Command::new(env!("CARGO_BIN_EXE_mux-agent"))
        .arg("hold")
        .arg(&release)
        .spawn()
        .unwrap();
    sleep(Duration::from_millis(600));
    assert!(child.try_wait().unwrap().is_none());
    // An empty or torn release is not a whole file: hold keeps waiting (state-0 S6).
    std::fs::write(&release, "").unwrap();
    sleep(Duration::from_millis(600));
    assert!(
        child.try_wait().unwrap().is_none(),
        "an empty release ended the wait"
    );
    std::fs::write(&release, "{}").unwrap();
    let at = Instant::now();
    while child.try_wait().unwrap().is_none() {
        assert!(at.elapsed() < Duration::from_secs(1));
        sleep(Duration::from_millis(20));
    }
    assert!(child.wait().unwrap().success());
    #[cfg(feature = "test-panic")]
    assert!(
        Command::new(env!("CARGO_BIN_EXE_mux-agent"))
            .arg("hold")
            .arg(dir.join("never"))
            .env("MUX_AGENTS_HOLD_MS", "300")
            .status()
            .unwrap()
            .success()
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

// The session's first pane: `standby` alone waits its bound and ends by itself, printing nothing (a test build takes a
// shorter bound).
#[cfg(feature = "test-panic")]
#[test]
fn standby_waits_its_bound_and_ends_by_itself() {
    let out = command(&["standby"])
        .env("MUX_AGENTS_STANDBY_MS", "200")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
}

// `mark` is an entry on every platform, never a verb: outside its pane it refuses on stderr, exit 2, runs nothing and
// prints no reply.
#[test]
fn mark_is_an_entry_on_every_platform() {
    let n = format!("swn-{}", "a".repeat(32));
    // Never made: the spec is refused before anything is read or written.
    let state = std::env::temp_dir().join(format!("mux-mark-{}", std::process::id()));
    let mut c = command(&["mark", &n]);
    c.env("MUX_AGENTS_STATE", &state);
    let (code, out, err) = output(c);
    assert_eq!(code, 2, "{out}{err}");
    assert_eq!(out, "");
    assert!(err.starts_with("mux-agent mark: "), "{err}");
    assert!(!state.exists());
}
