use super::*;

#[test]
fn an_agent_goal_is_set_replaced_and_cleared() {
    let mut g = Goals::new("core-a");
    let c = g.set(Some("t1"), "ship the parser", 10).unwrap();
    assert_eq!(
        c,
        Change {
            address: Some("t1".into()),
            before: None,
            after: Some("ship the parser".into())
        }
    );
    let c = g.set(Some("t1"), "ship the lexer", 20).unwrap();
    assert_eq!(
        c.before.as_deref(),
        Some("ship the parser"),
        "a replace knows the goal it ends"
    );
    assert_eq!(
        g.agents["t1"],
        Goal {
            text: "ship the lexer".into(),
            set_ms: 20
        }
    );
    let cleared = g.clear(Some("t1"));
    assert_eq!(
        cleared,
        [Change {
            address: Some("t1".into()),
            before: Some("ship the lexer".into()),
            after: None
        }]
    );
    assert!(g.is_empty());
    assert!(
        g.clear(Some("t1")).is_empty(),
        "clearing nothing changes nothing"
    );
}

#[test]
fn an_agent_goal_wins_over_the_session_goal() {
    let mut g = Goals::new("core-a");
    g.set(None, "all: keep the tests green", 1).unwrap();
    g.set(Some("t2"), "t2: write the docs", 2).unwrap();
    assert_eq!(
        g.effective("t2").map(|x| x.text.as_str()),
        Some("t2: write the docs")
    );
    assert_eq!(
        g.effective("t9").map(|x| x.text.as_str()),
        Some("all: keep the tests green"),
        "a later agent too"
    );
    g.clear(Some("t2"));
    assert_eq!(
        g.effective("t2").map(|x| x.text.as_str()),
        Some("all: keep the tests green")
    );
}

#[test]
fn clearing_the_session_clears_every_goal() {
    let mut g = Goals::new("core-a");
    g.set(None, "all", 1).unwrap();
    g.set(Some("t1"), "one", 2).unwrap();
    g.set(Some("t2"), "two", 3).unwrap();
    let cleared = g.clear(None);
    assert_eq!(cleared.len(), 3);
    assert!(g.is_empty());
    assert_eq!(g.effective("t1"), None);
}

#[test]
fn a_goal_text_must_be_one_line_within_the_limit() {
    let mut g = Goals::new("core-a");
    assert!(g.set(Some("t1"), "", 1).is_err());
    assert!(g.set(Some("t1"), "   ", 1).is_err());
    assert!(
        g.set(Some("t1"), "two\nlines", 1).is_err(),
        "a newline would submit early"
    );
    assert!(g.set(Some("t1"), &"x".repeat(MAX_TEXT + 1), 1).is_err());
    assert!(g.set(Some("t1"), &"x".repeat(MAX_TEXT), 1).is_ok());
    assert!(
        g.set(Some("-t1"), "x", 1).is_err(),
        "an address is a terminal address"
    );
}

#[test]
fn the_record_round_trips_and_names_its_core() {
    let mut g = Goals::new("core-a");
    g.set(None, "all", 1).unwrap();
    g.set(Some("t1"), "one", 2).unwrap();
    let v = g.to_json();
    assert_eq!(v["coreId"], "core-a");
    assert_eq!(Goals::from_json(&v), Some(g));
    assert_eq!(
        Goals::from_json(&json!({"session": null})),
        None,
        "a record with no core is not one"
    );
}

// The `goal` verb's shape (R11): `goal <name|address> "<text>"`, `goal -Session [<name>] "<text>"`, `-Clear`,
// `-Clear -Session`, `-List`. A call from a sandboxed agent is refused like every verb (cli's every-verb test, once
// `goal` is in VERBS).
#[test]
fn the_goal_verb_is_registered_with_its_forms() {
    let def = crate::cli::VERBS
        .iter()
        .find(|d| d.name == "goal")
        .expect("goal is a verb");
    for switch in ["Session", "Clear", "List"] {
        assert!(def.switches.contains(&switch), "-{switch}");
    }
    assert!(
        def.usage.contains("-Session")
            && def.usage.contains("-Clear")
            && def.usage.contains("-List")
    );
}

// The goals record of a core lives under the state root, keyed by the core id, and is changed only through
// team_state under the core's goals lock: read, change, write durably, all inside the lock.
#[test]
fn the_goals_of_a_core_are_changed_under_its_lock_and_kept() {
    let fakes = crate::testing::Fakes::default();
    let mut ctx = fakes.ctx();
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("mxg-{}", crate::util::hex_id().unwrap()));
    std::fs::create_dir_all(&root).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    ctx.state_root = root.clone();
    let changed =
        crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "ship it", 5))
            .unwrap();
    assert_eq!(changed.unwrap().after.as_deref(), Some("ship it"));
    assert_eq!(fakes.locks(), ["+goals-core-a", "-goals-core-a"]);
    let seen = crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(
        seen.effective("t1").map(|x| x.text.as_str()),
        Some("ship it")
    );
    // Another core's record is its own.
    let other = crate::agents::team_state::goals(&ctx, "core-b", |g| Ok::<_, &str>(g.clone()))
        .unwrap()
        .unwrap();
    assert!(other.is_empty());
    assert_eq!(other.core_id, "core-b");
    // A change that is refused writes nothing.
    let refused =
        crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "", 6)).unwrap();
    assert!(refused.is_err());
    let after = crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(after.agents["t1"].set_ms, 5);
    let _ = std::fs::remove_dir_all(&root);
}

fn goal_world() -> (crate::testing::Fakes, crate::ctx::Ctx, std::path::PathBuf) {
    let fakes = crate::testing::Fakes::default();
    fakes.hc_install("hc");
    let mut ctx = fakes.ctx();
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("mxg-{}", crate::util::hex_id().unwrap()));
    std::fs::create_dir_all(&root).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    ctx.state_root = root.clone();
    (fakes, ctx, root)
}

fn ok(stdout: &str) -> crate::error::Res<crate::spawn::Out> {
    Ok(crate::spawn::Out {
        code: 0,
        stdout: stdout.into(),
        stderr: String::new(),
    })
}

fn request(positional: &[&str], switches: &[&'static str]) -> crate::cli::Request {
    crate::cli::Request {
        verb: "goal",
        values: Vec::new(),
        switches: switches.to_vec(),
        positional: positional.iter().map(|s| s.to_string()).collect(),
        text: false,
        rest: Vec::new(),
    }
}

// `goal t1 "<text>"`: the caller's core (by its status) gets the goal in its record, and the agent gets `/goal <text>`
// through `hc send`, which waits for a person's draft.
#[test]
fn the_goal_verb_records_and_delivers_one_agent_goal() {
    let (fakes, ctx, root) = goal_world();
    fakes.hc_expect(&["--version"], ok("hc 0.1.22"));
    fakes.hc_expect(
        &["server", "status", "--json"],
        ok(r#"{"core":{"id":"core-a"},"pid":1}"#),
    );
    fakes.hc_expect(&["send", "t1", "/goal ship the parser", "--json"], ok("{}"));
    let reply = super::verb::goal(&ctx, &request(&["t1", "ship the parser"], &[])).unwrap();
    assert_eq!(reply["coreId"], "core-a");
    assert_eq!(reply["changes"][0]["after"], "ship the parser");
    fakes.hc_done().unwrap();
    let kept = crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(kept.agents["t1"].text, "ship the parser");
    let _ = std::fs::remove_dir_all(&root);
}

// `-Clear t1`: the client's own goal ends (`/goal clear`) and the record forgets it; nothing is sent for a goal that
// is not there.
#[test]
fn the_goal_verb_clears_in_the_client_and_the_record() {
    let (fakes, ctx, root) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "ship it", 1))
        .unwrap()
        .unwrap();
    fakes.hc_expect(&["--version"], ok("hc 0.1.22"));
    fakes.hc_expect(
        &["server", "status", "--json"],
        ok(r#"{"core":{"id":"core-a"}}"#),
    );
    fakes.hc_expect(&["send", "t1", "/goal clear", "--json"], ok("{}"));
    super::verb::goal(&ctx, &request(&["t1"], &["Clear"])).unwrap();
    fakes.hc_done().unwrap();
    let kept = crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone()))
        .unwrap()
        .unwrap();
    assert!(kept.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

// `-List`: the session goal and every agent goal of the caller's core; it sends nothing.
#[test]
fn the_goal_verb_lists_without_sending() {
    let (fakes, ctx, root) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| {
        g.set(None, "all", 1)?;
        g.set(Some("t2"), "two", 2)
    })
    .unwrap()
    .unwrap();
    fakes.hc_expect(&["--version"], ok("hc 0.1.22"));
    fakes.hc_expect(
        &["server", "status", "--json"],
        ok(r#"{"core":{"id":"core-a"}}"#),
    );
    let reply = super::verb::goal(&ctx, &request(&[], &["List"])).unwrap();
    assert_eq!(reply["session"]["text"], "all");
    assert_eq!(reply["agents"]["t2"]["text"], "two");
    fakes.hc_done().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}
