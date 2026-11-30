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
    drop(root);
}

// A person in pane %1 (the agents fixture), with a fake hc on its PATH.
fn goal_world() -> (
    crate::testing::Fakes,
    crate::ctx::Ctx,
    crate::agents::fixture::World,
) {
    person_or_agent(false)
}

fn person_or_agent(
    agent: bool,
) -> (
    crate::testing::Fakes,
    crate::ctx::Ctx,
    crate::agents::fixture::World,
) {
    let w = if agent {
        crate::agents::fixture::World::agent("")
    } else {
        crate::agents::fixture::World::human("")
    };
    w.fakes.hc_install("hc");
    let fakes = w.fakes.clone();
    let mut ctx = w.fakes.ctx();
    ctx.env = w.ctx.env.clone();
    ctx.state_root = w.ctx.state_root.clone();
    ctx.cwd = w.ctx.cwd.clone();
    std::fs::create_dir_all(&ctx.state_root).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(
        &ctx.state_root,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    (fakes, ctx, w)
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

// `goal t1 "<text>"`: the caller's core (by its status) gets the goal in its record. Nothing is sent: delivery is
// the goal keeper's, and the reply says so.
#[test]
fn the_goal_verb_records_one_agent_goal_and_sends_nothing() {
    let (fakes, ctx, root) = goal_world();
    fakes.hc_expect(&["--version"], ok("hc 0.1.22"));
    fakes.hc_expect(
        &["server", "status", "--json"],
        ok(r#"{"core":{"id":"core-a"},"pid":1}"#),
    );
    let reply = super::verb::goal(&ctx, &request(&["t1", "ship the parser"], &[])).unwrap();
    assert_eq!(reply["coreId"], "core-a");
    assert_eq!(reply["changes"][0]["after"], "ship the parser");
    assert_eq!(
        reply["delivery"],
        "recorded; delivered when the goal keeper runs"
    );
    fakes.hc_done().unwrap();
    let kept = crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(kept.agents["t1"].text, "ship the parser");
    drop(root);
}

// `-Clear t1`: the record forgets it; the client's own goal is ended by the keeper.
#[test]
fn the_goal_verb_clears_the_record_and_sends_nothing() {
    let (fakes, ctx, root) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "ship it", 1))
        .unwrap()
        .unwrap();
    fakes.hc_expect(&["--version"], ok("hc 0.1.22"));
    fakes.hc_expect(
        &["server", "status", "--json"],
        ok(r#"{"core":{"id":"core-a"}}"#),
    );
    super::verb::goal(&ctx, &request(&["t1"], &["Clear"])).unwrap();
    fakes.hc_done().unwrap();
    let kept = crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone()))
        .unwrap()
        .unwrap();
    assert!(kept.is_empty());
    drop(root);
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
    drop(root);
}

// Only the five forms parse; anything else is refused before any record is read or written.
#[test]
fn only_the_goal_forms_parse() {
    use super::verb::{Form, form};
    let r = |pos: &[&str], sw: &[&'static str]| form(&request(pos, sw));
    assert_eq!(
        r(&["t1", "ship"], &[]),
        Ok(Form::Set(Some("t1".into()), "ship".into()))
    );
    assert_eq!(
        r(&["ship"], &["Session"]),
        Ok(Form::Set(None, "ship".into()))
    );
    assert_eq!(r(&["t1"], &["Clear"]), Ok(Form::Clear(Some("t1".into()))));
    assert_eq!(r(&[], &["Clear", "Session"]), Ok(Form::Clear(None)));
    assert_eq!(r(&[], &["List"]), Ok(Form::List));
    for (pos, sw) in [
        (&[][..], &["Session"][..]),
        (&["t1"], &[]),
        (&[], &[]),
        (&["t1"], &["Clear", "List"]),
        (&["t1", "x"], &["Clear"]),
        (&["x"], &["Session", "List"]),
        (&[], &["Clear"]),
        (&["t1", "x"], &["Session"]),
    ] {
        assert!(r(pos, sw).is_err(), "{pos:?} {sw:?} parsed");
    }
}

// A goal text that Claude Code reads as its own clear word (the whole text, trimmed, any case) is refused.
#[test]
fn a_clear_word_is_not_a_goal() {
    let mut g = Goals::new("core-a");
    for word in ["clear", " STOP ", "Off", "reset", "none", "CANCEL"] {
        assert!(g.set(Some("t1"), word, 1).is_err(), "{word:?}");
    }
    assert!(g.set(Some("t1"), "stop the leaks", 1).is_ok());
}

// The length is Claude Code's own unit: UTF-16 code units.
#[test]
fn the_length_is_counted_as_claude_counts_it() {
    let mut g = Goals::new("core-a");
    assert!(
        g.set(Some("t1"), &"\u{1F600}".repeat(2000), 1).is_ok(),
        "4000 units"
    );
    assert!(
        g.set(Some("t1"), &"\u{1F600}".repeat(2001), 1).is_err(),
        "4002 units"
    );
}

// A session set and a session clear, through the parser: recorded, nothing sent.
#[test]
fn a_session_goal_is_set_and_cleared_through_the_verb() {
    let (fakes, ctx, root) = goal_world();
    for (pos, sw) in [
        (&["all of you"][..], &["Session"][..]),
        (&[], &["Clear", "Session"]),
    ] {
        fakes.hc_expect(&["--version"], ok("hc 0.1.22"));
        fakes.hc_expect(
            &["server", "status", "--json"],
            ok(r#"{"core":{"id":"core-a"}}"#),
        );
        super::verb::goal(&ctx, &request(pos, sw)).unwrap();
        if sw == ["Session"] {
            let kept =
                crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone()))
                    .unwrap()
                    .unwrap();
            assert_eq!(kept.session.map(|g| g.text).as_deref(), Some("all of you"));
        }
    }
    fakes.hc_done().unwrap();
    let kept = crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone()))
        .unwrap()
        .unwrap();
    assert!(kept.is_empty());
    drop(root);
}

// An agent, a managed member included, never sets or clears a goal; a person does.
#[test]
fn only_a_person_changes_goals() {
    use super::verb::person_only;
    assert_eq!(person_only(false, false), Ok(()));
    assert!(person_only(true, false).is_err(), "a managed member");
    assert!(person_only(false, true).is_err(), "an agent");
    assert!(person_only(true, true).is_err());
}

// An agent's call to set a goal is refused before anything is read or written.
#[test]
fn an_agent_never_sets_a_goal() {
    let (fakes, ctx, _w) = person_or_agent(true);
    let refused = super::verb::goal(&ctx, &request(&["t1", "ship"], &[])).unwrap_err();
    assert_eq!(refused.check, "authority");
    assert!(fakes.hc_calls().is_empty(), "an agent's goal reached hc");
}

// The core id names one lock and one file whatever its case, and only a core id does.
#[test]
fn a_core_id_is_one_lowercase_name() {
    use crate::agents::team_state::canonical_core_id;
    assert_eq!(canonical_core_id("Core-A").as_deref(), Ok("core-a"));
    assert_eq!(
        canonical_core_id("ecf47921f3a23640").as_deref(),
        Ok("ecf47921f3a23640")
    );
    for bad in [
        "",
        "a/b",
        "..",
        "a.b",
        "nul",
        "NUL",
        "con",
        "com1",
        &"a".repeat(65),
    ] {
        assert!(canonical_core_id(bad).is_err(), "{bad:?}");
    }
}

// A record that is not a regular file (a FIFO, a link) is refused unopened, never followed or waited on.
#[cfg(unix)]
#[test]
fn the_record_is_read_only_as_a_regular_file() {
    let (_fakes, ctx, _w) = goal_world();
    let dir = ctx.state_root.join("goals");
    std::fs::create_dir_all(&dir).unwrap();
    let target = ctx.state_root.join("elsewhere.json");
    std::fs::write(&target, r#"{"coreId":"core-a"}"#).unwrap();
    std::os::unix::fs::symlink(&target, dir.join("core-a.json")).unwrap();
    assert!(
        crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone())).is_err(),
        "a link was followed"
    );
}

// A change that would make the record too large to read back is refused, and the record stays as it was.
#[test]
fn the_record_never_grows_past_what_it_can_read() {
    let (_fakes, ctx, _w) = goal_world();
    let text = "x".repeat(crate::goals::MAX_TEXT);
    let mut refused = None;
    for i in 0..400 {
        let r = crate::agents::team_state::goals(&ctx, "core-a", |g| {
            g.set(Some(&format!("t{i}")), &text, 1)
        })
        .unwrap();
        if let Err(why) = r {
            refused = Some((i, why));
            break;
        }
    }
    let (at, why) = refused.expect("the record grew past its limit");
    assert!(why.contains("too many goals"), "{why}");
    let kept = crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(kept.agents.len(), at, "a refused change was written");
    // A clear still works on a full record.
    let cleared =
        crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clear(None)))
            .unwrap()
            .unwrap();
    assert_eq!(cleared.len(), at);
}
