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

// Clearing the session ends the session goal only: every agent goal stays.
#[test]
fn clearing_the_session_leaves_every_agent_goal() {
    let mut g = Goals::new("core-a");
    g.set(None, "all", 1).unwrap();
    g.set(Some("t1"), "one", 2).unwrap();
    g.set(Some("t2"), "two", 3).unwrap();
    let cleared = g.clear(None);
    assert_eq!(
        cleared,
        [Change {
            address: None,
            before: Some("all".into()),
            after: None
        }]
    );
    assert_eq!(g.session, None);
    assert_eq!(g.agents.len(), 2, "a session clear ended agent goals");
    assert_eq!(g.effective("t3"), None);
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
    for switch in ["Session", "Clear", "List", "All"] {
        assert!(def.switches.contains(&switch), "-{switch}");
    }
    assert!(
        def.usage.contains("-Session")
            && def.usage.contains("-Clear")
            && def.usage.contains("-List")
            && def.usage.contains("goal -Clear -All")
    );
}

// The goals record of a core lives under the state root, keyed by the core id, and is changed only through
// team_state under the core's goals lock: read, change, write durably, all inside the lock.
#[test]
fn the_goals_of_a_core_are_changed_under_its_lock_and_kept() {
    let fakes = crate::testing::Fakes::default();
    let mut ctx = fakes.ctx();
    // Removed on drop, a failed assert's too: no core runs here, only fakes.
    let tmp = crate::testing::TempDir::new();
    let root = tmp.path().to_path_buf();
    #[cfg(unix)]
    std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    ctx.state_root = root.clone();
    with_locks(&mut ctx, &root);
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
    drop(tmp);
}

// A person in pane %1 (the agents fixture), with a fake hc on its PATH.
/// Names `<dir>/locks` as `ctx`'s test lock root, keeping the rest of its environment: a test build's goals file lock
/// (Windows) is taken only under a private root.
fn with_locks(ctx: &mut crate::ctx::Ctx, dir: &std::path::Path) {
    let root = dir.join("locks");
    let vars: Vec<(String, String)> = ctx
        .env
        .iter()
        .filter(|(k, _)| *k != crate::state::lock::TEST_LOCKS)
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .chain([(
            crate::state::lock::TEST_LOCKS.to_string(),
            root.to_string_lossy().into_owned(),
        )])
        .collect();
    ctx.env = crate::ctx::Env::from_pairs(vars);
}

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
    // The core's endpoint is under XDG_RUNTIME_DIR; the fake hc answers the raw hello, nothing is reached.
    ctx.env = crate::ctx::Env::from_pairs(
        w.ctx
            .env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .chain([("XDG_RUNTIME_DIR".to_string(), "/run/u".to_string())]),
    );
    ctx.state_root = w.ctx.state_root.clone();
    ctx.cwd = w.ctx.cwd.clone();
    std::fs::create_dir_all(&ctx.state_root).unwrap();
    with_locks(&mut ctx, w._dir.path());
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

// The core answers the keeper's start (`terminal.run`) with a new terminal.
fn keeper_starts(fakes: &crate::testing::Fakes) {
    fakes.hc_expect(&["@raw", "terminal.run"], ok(r#"{"address":"t9"}"#));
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

// `goal t1 "<text>"`: the caller's core (by its hello) gets the goal in its record, and its keeper is started. The
// verb sends the agent nothing: delivery is the goal keeper's, and the reply says so.
#[test]
fn the_goal_verb_records_one_agent_goal_and_starts_the_keeper() {
    let (fakes, ctx, root) = goal_world();
    fakes.hc_expect(
        &["@raw", "hello"],
        ok(r#"{"core":{"id":"core-a"},"pid":1}"#),
    );
    keeper_starts(&fakes);
    let reply = super::verb::goal(&ctx, &request(&["t1", "ship the parser"], &[])).unwrap();
    assert_eq!(reply["coreId"], "core-a");
    assert_eq!(reply["changes"][0]["after"], "ship the parser");
    assert_eq!(reply["delivery"], "recorded; the goal keeper delivers it");
    assert!(
        fakes
            .raw_requests()
            .iter()
            .all(|r| r["method"] != "terminal.send"),
        "the verb sent the agent something"
    );
    fakes.hc_done().unwrap();
    let kept = crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(kept.agents["t1"].text, "ship the parser");
    drop(root);
}

// `-Clear t1`: the record forgets it; the client's own goal is ended by the keeper, which the clear starts.
#[test]
fn the_goal_verb_clears_the_record_and_starts_the_keeper() {
    let (fakes, ctx, root) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "ship it", 1))
        .unwrap()
        .unwrap();
    fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"core-a"}}"#));
    keeper_starts(&fakes);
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
    fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"core-a"}}"#));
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
    assert_eq!(r(&[], &["Clear", "All"]), Ok(Form::ClearAll));
    assert_eq!(r(&[], &["List"]), Ok(Form::List));
    for (pos, sw) in [
        (&[][..], &["All"][..]),
        (&[], &["Clear", "All", "Session"]),
        (&["t1"], &["Clear", "All"]),
        (&[], &["List", "All"]),
        (&["x"], &["Session", "All"]),
        (&["t1", "x"], &["All"]),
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

// A session set and a session clear, through the parser: recorded, and the keeper started for each.
#[test]
fn a_session_goal_is_set_and_cleared_through_the_verb() {
    let (fakes, ctx, root) = goal_world();
    for (pos, sw) in [
        (&["all of you"][..], &["Session"][..]),
        (&[], &["Clear", "Session"]),
    ] {
        fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"core-a"}}"#));
        keeper_starts(&fakes);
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
        crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clear_all()))
            .unwrap()
            .unwrap();
    assert_eq!(cleared.len(), at);
}

// Text Claude Code would read differently is refused: a byte-order mark around a clear word or alone (its trim drops
// it), a line or paragraph separator, any control character.
#[test]
fn text_claude_reads_differently_is_refused() {
    let mut g = Goals::new("core-a");
    for bad in [
        "\u{FEFF}",
        "\u{FEFF}STOP\u{FEFF}",
        "first\u{2028}second",
        "a\u{2029}b",
        "a\u{1b}[2Jb",
        "tab\there",
        "a\u{7f}",
    ] {
        assert!(g.set(Some("t1"), bad, 1).is_err(), "{bad:?}");
    }
    assert!(g.set(Some("t1"), "ship the parser — today", 1).is_ok());
}

// The same goal set again changes nothing: the record keeps its first time.
#[test]
fn setting_the_same_goal_again_changes_nothing() {
    let mut g = Goals::new("core-a");
    g.set(Some("t1"), "ship", 5).unwrap();
    let before = g.clone();
    let c = g.set(Some("t1"), "ship", 9).unwrap();
    assert_eq!(g, before, "a repeat rewrote the record");
    assert_eq!(c.before, c.after);
}

// A clear with no address is refused, as a set with none is.
#[test]
fn a_clear_needs_a_real_address() {
    let mut g = Goals::new("core-a");
    assert!(g.clear_checked(Some("")).is_err());
    assert!(g.clear_checked(Some("-t1")).is_err());
    assert!(g.clear_checked(Some("t1")).is_ok());
}

// `-Text` says the keeper delivers the change, and never prints a stored control character.
#[test]
fn the_text_reply_says_the_keeper_delivers_and_stays_plain() {
    let mut reply = serde_json::Map::new();
    reply.insert(
        "changes".into(),
        json!([{"address": "t1", "before": "x", "after": null}]),
    );
    reply.insert("delivery".into(), super::verb::DELIVERY.into());
    let t = super::verb::goal_text(&reply, false);
    assert!(t.contains("recorded; the goal keeper delivers it"), "{t}");
    let mut empty = serde_json::Map::new();
    empty.insert("changes".into(), json!([]));
    empty.insert("delivery".into(), super::verb::DELIVERY.into());
    assert!(super::verb::goal_text(&empty, false).contains("no goal changed"));
    let mut list = serde_json::Map::new();
    list.insert("agents".into(), json!({"t1": {"text": "a\u{1b}[2Jb"}}));
    assert!(
        !super::verb::goal_text(&list, false).contains('\u{1b}'),
        "a control character reached the terminal"
    );
}

// A goals folder that is a link is refused on a read too: the record is never taken from outside the state root.
#[cfg(unix)]
#[test]
fn a_linked_goals_folder_is_refused_on_read() {
    let (_fakes, ctx, _w) = goal_world();
    let outside = ctx.state_root.parent().unwrap().join("outside-goals");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(
        outside.join("core-a.json"),
        r#"{"coreId":"core-a","agents":{"t1":{"text":"x","setMs":1}}}"#,
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, ctx.state_root.join("goals")).unwrap();
    assert!(
        crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone())).is_err(),
        "a linked folder was read"
    );
}

// The cap is exactly 512 KiB of the record's JSON: the last change under it is written, the first over it is
// refused and leaves the file byte for byte as it was.
#[test]
fn the_cap_is_exactly_the_records_json_size() {
    let (_fakes, ctx, _w) = goal_world();
    let path = ctx.state_root.join("goals").join("core-a.json");
    let text = "x".repeat(crate::goals::MAX_TEXT);
    let mut i = 0;
    loop {
        let r = crate::agents::team_state::goals(&ctx, "core-a", |g| {
            g.set(Some(&format!("t{i}")), &text, 1)
        })
        .unwrap();
        if r.is_err() {
            break;
        }
        i += 1;
    }
    let kept = std::fs::read(&path).unwrap();
    assert!(
        kept.len() <= crate::agents::team_state::GOALS_MAX,
        "{}",
        kept.len()
    );
    let mut one_more = Goals::from_json(&serde_json::from_slice(&kept).unwrap()).unwrap();
    one_more.set(Some(&format!("t{i}")), &text, 1).unwrap();
    assert!(
        one_more.to_json().to_string().len() > crate::agents::team_state::GOALS_MAX,
        "refused under the cap"
    );
    let r = crate::agents::team_state::goals(&ctx, "core-a", |g| {
        g.set(Some(&format!("t{i}")), &text, 2)
    })
    .unwrap();
    assert!(r.is_err());
    assert_eq!(
        std::fs::read(&path).unwrap(),
        kept,
        "a refused change touched the file"
    );
}

// A write whose folder flush fails after the new record is in place says the change may have landed, never that
// nothing happened: a list shows what is there.
#[test]
fn a_failed_flush_says_the_change_may_have_landed() {
    let (_fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "one", 1))
        .unwrap()
        .unwrap();
    crate::state::fs::fail_durable_flush(Some(0));
    let e = crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "two", 2))
        .unwrap_err();
    crate::state::fs::fail_durable_flush(None);
    assert!(
        e.message.contains("may have been recorded"),
        "{}",
        e.message
    );
}

// The first goal makes the state root as well as goals/: each folder it made is flushed into its parent, up the whole
// path, before it reports success.
#[test]
fn the_first_goal_flushes_every_folder_it_made_into_its_parent() {
    let fakes = crate::testing::Fakes::default();
    let mut ctx = fakes.ctx();
    let base = crate::testing::TempDir::new();
    let made = base.path().join("made");
    ctx.state_root = made.join("state");
    with_locks(&mut ctx, base.path());
    let (got, syncs) = crate::state::fs::record_syncs(|| {
        crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "ship it", 1))
    });
    got.unwrap().unwrap();
    for dir in [
        ctx.state_root.join("goals"),
        ctx.state_root.clone(),
        made,
        base.path().to_path_buf(),
    ] {
        assert!(
            syncs.contains(&dir),
            "{} was not flushed: {syncs:?}",
            dir.display()
        );
    }
}

// A retry of the same goal, after a write whose flush failed once the new record was in place, flushes the record and
// its folders again before it says recorded: success means on disk.
#[test]
fn an_identical_retry_flushes_before_it_reports_success() {
    let (_fakes, ctx, _w) = goal_world();
    let dir = ctx.state_root.join("goals");
    let path = dir.join("core-a.json");
    let set = || crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "one", 1));
    crate::state::fs::fail_durable_flush(Some(0));
    assert!(set().is_err(), "the injected flush failure");
    crate::state::fs::fail_durable_flush(None);
    crate::state::fs::fail_sync_dir(Some(&dir));
    let got = set();
    crate::state::fs::fail_sync_dir(None);
    assert!(got.is_err(), "an unflushed folder was reported recorded");
    crate::state::fs::fail_sync_file(Some(&path));
    let got = set();
    crate::state::fs::fail_sync_file(None);
    assert!(got.is_err(), "an unflushed record was reported recorded");
    let (got, syncs) = crate::state::fs::record_syncs(set);
    got.unwrap().unwrap();
    assert!(
        syncs.contains(&dir) && syncs.contains(&ctx.state_root),
        "{syncs:?}"
    );
}

// A state root or goals folder that another user may write is refused on a read too, as on a write: the record read
// is never one someone else put there.
#[cfg(unix)]
#[test]
fn a_goals_folder_others_may_write_is_refused_on_read() {
    use std::os::unix::fs::PermissionsExt;
    let (_fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "mine", 1))
        .unwrap()
        .unwrap();
    let dir = ctx.state_root.join("goals");
    for (folder, mode) in [(&dir, 0o770), (&dir, 0o702), (&ctx.state_root, 0o707)] {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
        let got = crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone()));
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            got.map(|_| ()).map_err(|e| e.check),
            Err("state"),
            "{} at {mode:o} was read",
            folder.display()
        );
    }
}

// A record from an earlier revision may hold text or an address the verb now refuses. The whole record is refused:
// never listed, never written back when another goal changes, never changed in place.
#[test]
fn a_stored_goal_the_verb_would_refuse_refuses_the_whole_record() {
    let (_fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t2"), "two", 1))
        .unwrap()
        .unwrap();
    let path = ctx.state_root.join("goals").join("core-a.json");
    let good = json!({"text": "two", "setMs": 1});
    let long = "x".repeat(MAX_TEXT + 1);
    for bad in [
        json!({"coreId": "core-a", "agents": {"t1": {"text": "\u{FEFF}STOP\u{FEFF}", "setMs": 1}, "t2": good}}),
        json!({"coreId": "core-a", "session": {"text": "two\nlines", "setMs": 1}, "agents": {"t2": good}}),
        json!({"coreId": "core-a", "agents": {"t1": {"text": long, "setMs": 1}, "t2": good}}),
        json!({"coreId": "core-a", "agents": {"-t1": {"text": "x", "setMs": 1}, "t2": good}}),
        json!({"coreId": "core-a", "agents": {"t1": {"text": "clear", "setMs": 1}, "t2": good}}),
    ] {
        assert_eq!(Goals::from_json(&bad), None, "{bad}");
        std::fs::write(&path, bad.to_string()).unwrap();
        let before = std::fs::read(&path).unwrap();
        let list = crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone()));
        assert!(list.is_err(), "{bad} was listed");
        let other =
            crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t2"), "other", 2));
        assert!(other.is_err(), "{bad} was written back");
        assert_eq!(std::fs::read(&path).unwrap(), before, "{bad} changed");
    }
}

// A person whose record holds a goal this version refuses is told which file it is and how to recover, so they are
// never stuck: remove that goal from the file, or the file itself, then set the goal again.
#[test]
fn a_refused_record_names_its_file_and_how_to_recover() {
    let (_fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t2"), "two", 1))
        .unwrap()
        .unwrap();
    let path = ctx.state_root.join("goals").join("core-a.json");
    std::fs::write(
        &path,
        json!({"coreId": "core-a", "agents": {"t1": {"text": "clear", "setMs": 1}}}).to_string(),
    )
    .unwrap();
    let why = crate::agents::team_state::goals(&ctx, "core-a", |g| Ok::<_, &str>(g.clone()))
        .expect_err("refused");
    let text = why.message.clone();
    assert!(text.contains(&path.display().to_string()), "{text}");
    assert!(
        text.contains("remove that goal") && text.contains("or the file"),
        "{text}"
    );
    assert!(text.contains("set the goal again"), "{text}");
}

// The cap boundary, exactly: a change that makes the record 524,288 bytes is written byte for byte; one that makes it
// 524,289 is refused and the file stays as it was.
#[test]
fn the_cap_boundary_is_exact() {
    let (_fakes, ctx, _w) = goal_world();
    let max = crate::agents::team_state::GOALS_MAX;
    assert_eq!(max, 524_288);
    let path = ctx.state_root.join("goals").join("core-a.json");
    let size = |g: &Goals| g.to_json().to_string().len();
    // Filler goals of 2000 characters, up to within one filler of the cap.
    let filler = "x".repeat(2000);
    let mut full = Goals::new("core-a");
    for i in 0.. {
        let mut next = full.clone();
        next.set(Some(&format!("f{i:03}")), &filler, 1).unwrap();
        if size(&next) > max - 100 {
            break;
        }
        full = next;
    }
    // The last goal's length that lands on the cap: the record with a one-character goal, plus what is missing.
    let mut probe = full.clone();
    probe.set(Some("z"), "y", 7).unwrap();
    let fits = max - size(&probe) + 1;
    assert!((2..MAX_TEXT).contains(&fits), "{fits}");
    // The goals folder, made private by a first write, then the filled record in place.
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("a"), "a goal", 1))
        .unwrap()
        .unwrap();
    for (len, accepted) in [(fits, true), (fits + 1, false)] {
        let seeded = full.to_json().to_string();
        std::fs::write(&path, &seeded).unwrap();
        let text = "y".repeat(len);
        let got = crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("z"), &text, 7))
            .unwrap();
        let mut want = full.clone();
        want.set(Some("z"), &text, 7).unwrap();
        assert_eq!(size(&want), max + usize::from(!accepted));
        if accepted {
            got.unwrap();
            let kept = std::fs::read(&path).unwrap();
            assert_eq!(kept.len(), max);
            assert_eq!(kept, want.to_json().to_string().into_bytes(), "bytes kept");
        } else {
            assert!(got.unwrap_err().contains("too many goals"));
            assert_eq!(std::fs::read(&path).unwrap(), seeded.into_bytes());
        }
    }
}

// Windows: the goals lock is a lock file (LockFileEx through `admission_in`) beside the record in the release build and
// under the test lock root in a test build, so every logon session that reaches the record takes the same lock; a
// holder of it keeps any other writer out.
#[cfg(windows)]
#[test]
fn the_goals_lock_is_a_lock_file_of_the_record() {
    let (_fakes, ctx, _w) = goal_world();
    // A test build takes the goals file lock under its test root (the release build beside the record).
    let dir = crate::state::lock::lock_allowed(&ctx, &ctx.state_root.join("goals")).unwrap();
    assert!(!dir.starts_with(&ctx.state_root), "{dir:?}");
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let at = dir.clone();
    let holder = std::thread::spawn(move || {
        let fakes = crate::testing::Fakes::default();
        let ctx = fakes.ctx();
        crate::state::lock::admission_in(
            &ctx,
            &at,
            "goals-core-a",
            crate::state::lock::LOCK_WAIT,
            || {
                held_tx.send(()).unwrap();
                go_rx.recv().unwrap();
                Ok(())
            },
        )
        .unwrap();
    });
    held_rx.recv().unwrap();
    let got = crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "x", 1));
    assert_eq!(got.map(|_| ()).map_err(|e| e.check), Err("lock"));
    go_tx.send(()).unwrap();
    holder.join().unwrap();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "x", 1))
        .unwrap()
        .unwrap();
}

// `goal -List` only reads: it flushes nothing and writes nothing, so a record whose flush would fail still lists, and
// a list never says a change may have been recorded.
#[test]
fn listing_only_reads() {
    let (fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "one", 1))
        .unwrap()
        .unwrap();
    let path = ctx.state_root.join("goals").join("core-a.json");
    fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"core-a"}}"#));
    crate::state::fs::fail_sync_file(Some(&path));
    let (reply, syncs) =
        crate::state::fs::record_syncs(|| super::verb::goal(&ctx, &request(&[], &["List"])));
    crate::state::fs::fail_sync_file(None);
    assert_eq!(reply.unwrap()["agents"]["t1"]["text"], "one");
    assert!(syncs.is_empty(), "a list flushed {syncs:?}");
    fakes.hc_done().unwrap();
}

// `-Clear -Session` ends the session goal and leaves every agent goal; only `-Clear -All`, asked for exactly, ends
// them all.
#[test]
fn a_session_clear_leaves_agent_goals_and_only_clear_all_ends_them() {
    let (fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| {
        g.set(None, "all", 1)?;
        g.set(Some("t1"), "one", 2)
    })
    .unwrap()
    .unwrap();
    let kept = || crate::agents::team_state::goals_read(&ctx, "core-a").unwrap();
    for _ in 0..2 {
        fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"core-a"}}"#));
        keeper_starts(&fakes);
    }
    super::verb::goal(&ctx, &request(&[], &["Clear", "Session"])).unwrap();
    let after = kept();
    assert_eq!(after.session, None);
    assert_eq!(
        after.agents.get("t1").map(|g| g.text.as_str()),
        Some("one"),
        "-Clear -Session ended an agent goal"
    );
    let reply = super::verb::goal(&ctx, &request(&[], &["Clear", "All"])).unwrap();
    assert_eq!(reply["changes"].as_array().map(Vec::len), Some(1));
    assert!(kept().is_empty(), "-Clear -All left a goal");
    fakes.hc_done().unwrap();
}

// `goal -Clear -Session --`: `--` ends the switches and nothing follows it, so it is a usage error, refused before
// hc is asked anything; the record stays byte for byte.
#[test]
fn a_session_clear_ending_in_a_double_dash_is_a_usage_error() {
    let (fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| {
        g.set(None, "all", 1)?;
        g.set(Some("t1"), "one", 2)
    })
    .unwrap()
    .unwrap();
    let path = ctx.state_root.join("goals").join("core-a.json");
    let before = std::fs::read(&path).unwrap();
    for tokens in [
        &["goal", "-Clear", "-Session", "--"][..],
        &["goal", "-Clear", "-All", "--"],
        &["goal", "-List", "--"],
    ] {
        let argv: Vec<String> = tokens.iter().map(|s| s.to_string()).collect();
        let (code, out) = crate::cli::run(&argv, || Ok(&ctx));
        assert_eq!(code, 2, "{tokens:?}: {out}");
        assert!(out.contains(r#""check":"usage""#), "{tokens:?}: {out}");
    }
    assert!(fakes.hc_calls().is_empty(), "a usage error reached hc");
    assert_eq!(std::fs::read(&path).unwrap(), before, "the record changed");
}

// A record holding one address twice is refused whole, as a record with an invalid entry is: the JSON reader would
// keep only the last, so which goal stands is unknown. It is never listed, never written back, never changed.
#[test]
fn a_duplicate_address_refuses_the_whole_record() {
    let (_fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t2"), "two", 1))
        .unwrap()
        .unwrap();
    let path = ctx.state_root.join("goals").join("core-a.json");
    for raw in [
        r#"{"coreId":"core-a","session":null,"agents":{"t1":{"text":"first","setMs":1},"t1":{"text":"second","setMs":2}}}"#,
        // The same address, one spelled with an escape.
        r#"{"coreId":"core-a","agents":{"t1":{"text":"first","setMs":1},"t\u0031":{"text":"second","setMs":2}}}"#,
    ] {
        std::fs::write(&path, raw).unwrap();
        let listed = crate::agents::team_state::goals_read(&ctx, "core-a");
        let why = listed.err().unwrap_or_else(|| panic!("{raw} was listed"));
        assert!(
            why.message.contains(&path.display().to_string())
                && why.message.contains("or the file"),
            "{}",
            why.message
        );
        let changed =
            crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t2"), "other", 2));
        assert!(changed.is_err(), "{raw} was written back");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            raw.as_bytes(),
            "{raw} changed"
        );
    }
}

// Every file and folder under `root`, sorted.
fn tree(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                todo.push(path.clone());
            }
            out.push(path);
        }
    }
    out.sort();
    out
}

// `-List` makes nothing and takes no lock, on every OS: with no goals folder it answers no goals and leaves the state
// tree as it was; with a record there, it reads it lock-free (a write replaces it whole) and adds no lock file.
#[test]
fn listing_makes_nothing_and_takes_no_lock() {
    let (fakes, ctx, _w) = goal_world();
    let list = || {
        fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"core-a"}}"#));
        super::verb::goal(&ctx, &request(&[], &["List"])).unwrap()
    };
    let before = tree(&ctx.state_root);
    let reply = list();
    assert_eq!(reply["agents"], json!({}));
    assert_eq!(
        tree(&ctx.state_root),
        before,
        "a list on a fresh state made something"
    );
    assert!(fakes.locks().is_empty(), "a list took {:?}", fakes.locks());
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "one", 1))
        .unwrap()
        .unwrap();
    let (before, locks) = (tree(&ctx.state_root), fakes.locks());
    assert_eq!(list()["agents"]["t1"]["text"], "one");
    assert_eq!(tree(&ctx.state_root), before, "a list made something");
    assert_eq!(fakes.locks(), locks, "a list took a lock");
    fakes.hc_done().unwrap();
}

// A goals folder that cannot be looked up (the state root has lost its search permission) refuses a list with the
// path and the OS error: only a definite "not found" is no goals.
#[cfg(unix)]
#[test]
fn a_goals_folder_that_cannot_be_looked_up_refuses_a_list() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return; // root searches any folder
    }
    let (_fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "one", 1))
        .unwrap()
        .unwrap();
    // The root itself unsearchable: refused for its mode, never read as no goals.
    std::fs::set_permissions(&ctx.state_root, std::fs::Permissions::from_mode(0o600)).unwrap();
    let got = crate::agents::team_state::goals_read(&ctx, "core-a");
    std::fs::set_permissions(&ctx.state_root, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        got.map(|g| g.agents.len()).map_err(|e| e.check),
        Err("state"),
        "a root that could not be searched listed"
    );
    // The folder above the root unsearchable: the root cannot be looked up, and the refusal names it and the OS error.
    let above = ctx.state_root.parent().unwrap().to_path_buf();
    let was = std::fs::metadata(&above).unwrap().permissions();
    std::fs::set_permissions(&above, std::fs::Permissions::from_mode(0o600)).unwrap();
    let got = crate::agents::team_state::goals_read(&ctx, "core-a");
    std::fs::set_permissions(&above, was).unwrap();
    let why = got
        .map(|g| g.agents.len())
        .expect_err("a folder that could not be looked up listed as no goals");
    assert!(
        why.message.contains(&ctx.state_root.display().to_string()),
        "{}",
        why.message
    );
    assert!(why.message.contains("os error"), "{}", why.message);
}

// The reply names the core as the record and its file do: hc's `Core-A` is `core-a`.
#[test]
fn the_reply_names_the_canonical_core_id() {
    let (fakes, ctx, _w) = goal_world();
    fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"Core-A"}}"#));
    let reply = super::verb::goal(&ctx, &request(&[], &["List"])).unwrap();
    assert_eq!(reply["coreId"], "core-a");
    fakes.hc_done().unwrap();
}

// The goals that fill a record to within one goal of the cap, and the length of a last goal `z` that lands the record
// exactly on it.
fn near_the_cap() -> (Goals, usize) {
    let max = crate::agents::team_state::GOALS_MAX;
    let size = |g: &Goals| g.to_json().to_string().len();
    let filler = "x".repeat(2000);
    let mut full = Goals::new("core-a");
    for i in 0.. {
        let mut next = full.clone();
        next.set(Some(&format!("f{i:03}")), &filler, 1).unwrap();
        if size(&next) > max - 100 {
            break;
        }
        full = next;
    }
    let mut probe = full.clone();
    probe.set(Some("z"), "y", 7).unwrap();
    let fits = max - size(&probe) + 1;
    (full, fits)
}

// The cap holds on every read and every write: a record of 524,289 bytes on disk is refused on a list, naming its
// file, and an identical retry of the goal that made it is refused too; the file stays as it was.
#[test]
fn a_record_over_the_cap_on_disk_is_refused_on_read_and_on_a_retry() {
    let (_fakes, ctx, _w) = goal_world();
    let max = crate::agents::team_state::GOALS_MAX;
    let path = ctx.state_root.join("goals").join("core-a.json");
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("a"), "a goal", 1))
        .unwrap()
        .unwrap();
    let (full, fits) = near_the_cap();
    let text = "y".repeat(fits + 1);
    let mut over = full.clone();
    over.set(Some("z"), &text, 7).unwrap();
    let bytes = over.to_json().to_string().into_bytes();
    assert_eq!(bytes.len(), max + 1);
    std::fs::write(&path, &bytes).unwrap();
    let why = crate::agents::team_state::goals_read(&ctx, "core-a")
        .map(|g| g.agents.len())
        .expect_err("a record over the cap was listed");
    assert!(
        why.message.contains(&path.display().to_string()),
        "{}",
        why.message
    );
    let retry = crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("z"), &text, 7));
    assert!(
        !matches!(retry, Ok(Ok(_))),
        "an identical retry over the cap was reported recorded"
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "the record changed");
}

// Windows: a goals folder that also lets another user read it (an allow ACE for Everyone beside the user's own)
// refuses a list: the record is read only where it is private. The state root is checked as every state writer checks
// it, a folder with no junction or link on its path; its ACL is the runner's or the user's own.
#[cfg(windows)]
#[test]
fn a_goals_folder_others_may_read_refuses_a_list_on_windows() {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
        SetNamedSecurityInfoW,
    };
    use windows_sys::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    };
    let (_fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "one", 1))
        .unwrap()
        .unwrap();
    assert_eq!(
        crate::agents::team_state::goals_read(&ctx, "core-a")
            .unwrap()
            .agents
            .len(),
        1
    );
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let sid = crate::state::private_windows::user_sid().unwrap();
    // The user's own full control, and read for Everyone, on the goals folder.
    let sddl = format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;FR;;;WD)");
    let sddl = wide(sddl.as_ref());
    let name = wide(ctx.state_root.join("goals").as_os_str());
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: `sddl` is NUL-terminated; `sd` receives a LocalAlloc descriptor, freed below.
    let made = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(made, 0);
    let (mut present, mut defaulted) = (0, 0);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: `sd` is a live descriptor; the out pointers are valid; `dacl` points into `sd`.
    let got = unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) };
    assert!(got != 0 && present != 0);
    // SAFETY: `name` is NUL-terminated and `dacl` lives in `sd`, which is freed only after the call.
    let set = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        )
    };
    // SAFETY: `sd` came from ConvertStringSecurityDescriptorToSecurityDescriptorW.
    unsafe { LocalFree(sd) };
    assert_eq!(set, 0);
    let got = crate::agents::team_state::goals_read(&ctx, "core-a");
    assert_eq!(
        got.map(|g| g.agents.len()).map_err(|e| e.check),
        Err("state"),
        "a goals folder others may read was listed"
    );
}

// A read takes no lock, so it races writes: every write replaces the record whole by a rename, and a read sees the
// record before or after it, never a part of one. One thread rewrites the record, through the real write path,
// between a small record and a large one (about 200 KB); this thread lists it meanwhile. Every read must be one of the
// two, none may fail. Bounded: 150 writes or 2 s, whichever comes first.
#[test]
fn a_read_racing_a_write_sees_the_old_record_or_the_new_one() {
    let (_fakes, ctx, _w) = goal_world();
    let mut small = Goals::new("core-a");
    small.set(Some("t1"), "one", 1).unwrap();
    let mut large = Goals::new("core-a");
    let filler = "x".repeat(2000);
    for i in 0..100 {
        large.set(Some(&format!("f{i:03}")), &filler, 2).unwrap();
    }
    assert!(large.to_json().to_string().len() > 100 * small.to_json().to_string().len());
    crate::agents::team_state::goals(&ctx, "core-a", |g| {
        *g = small.clone();
        Ok::<_, &str>(())
    })
    .unwrap()
    .unwrap();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (root, records, stop) = (
        ctx.state_root.clone(),
        [small.clone(), large.clone()],
        done.clone(),
    );
    let writer = std::thread::spawn(move || {
        let fakes = crate::testing::Fakes::default();
        let mut ctx = fakes.ctx();
        // The same lock root as the reader's (goal_world's `<dir>/locks`): the two contend on one lock.
        with_locks(&mut ctx, root.parent().unwrap());
        ctx.state_root = root;
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut writes = 0;
        while writes < 150 && std::time::Instant::now() < until {
            let next = records[(writes + 1) % 2].clone();
            crate::agents::team_state::goals(&ctx, "core-a", |g| {
                *g = next;
                Ok::<_, &str>(())
            })
            .unwrap()
            .unwrap();
            writes += 1;
        }
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        writes
    });
    let mut reads = 0;
    // The reader ends with the writer however it ends (a writer that fails before it sets `done` included), and at a
    // bound of its own.
    let bound = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !done.load(std::sync::atomic::Ordering::SeqCst)
        && !writer.is_finished()
        && std::time::Instant::now() < bound
    {
        let got = crate::agents::team_state::goals_read(&ctx, "core-a")
            .unwrap_or_else(|e| panic!("read {reads} failed during a write: {}", e.message));
        assert!(
            got == small || got == large,
            "read {reads} was neither record: {} agent goals",
            got.agents.len()
        );
        reads += 1;
    }
    let writes = writer.join().unwrap();
    assert!(writes > 1 && reads > 0, "{writes} writes, {reads} reads");
}

// A state root that is a regular file is refused by name before anything below it is looked up: never read as "no
// goals" (on Windows a lookup below a file can answer "not found").
#[test]
fn a_state_root_that_is_a_file_refuses_a_list() {
    let (_fakes, ctx, _w) = goal_world();
    std::fs::remove_dir_all(&ctx.state_root).unwrap();
    std::fs::write(&ctx.state_root, "").unwrap();
    let got = crate::agents::team_state::goals_read(&ctx, "core-a");
    std::fs::remove_file(&ctx.state_root).unwrap();
    std::fs::create_dir_all(&ctx.state_root).unwrap();
    let why = got
        .map(|g| g.agents.len())
        .expect_err("a state root that is a file listed as no goals");
    assert_eq!(why.check, "state");
    assert_eq!(why.message, "the state folder path is a file");
}

// A list on a state root with no goals folder answers no goals and leaves no goals folder behind, on every OS.
#[test]
fn a_list_on_an_empty_state_root_leaves_no_goals_folder() {
    let (_fakes, ctx, _w) = goal_world();
    assert!(
        crate::agents::team_state::goals_read(&ctx, "core-a")
            .unwrap()
            .is_empty()
    );
    assert!(
        !ctx.state_root.join("goals").exists(),
        "a list made the goals folder"
    );
    // With no state root at all: no goals, and nothing made.
    std::fs::remove_dir_all(&ctx.state_root).unwrap();
    assert!(
        crate::agents::team_state::goals_read(&ctx, "core-a")
            .unwrap()
            .is_empty()
    );
    assert!(!ctx.state_root.exists(), "a list made the state root");
    std::fs::create_dir_all(&ctx.state_root).unwrap();
}

// The text reply of a list with no goals names the canonical core, as the JSON does.
#[test]
fn an_empty_text_list_names_its_core() {
    let mut reply = serde_json::Map::new();
    reply.insert("coreId".into(), "core-a".into());
    reply.insert("session".into(), Value::Null);
    reply.insert("agents".into(), json!({}));
    assert_eq!(
        super::verb::goal_text(&reply, false),
        "no goals on core core-a"
    );
}

// `-Clear -All` with a session goal and an agent goal both present ends both, in one call.
#[test]
fn clear_all_ends_the_session_goal_and_every_agent_goal_at_once() {
    let (fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| {
        g.set(None, "all", 1)?;
        g.set(Some("t1"), "one", 2)
    })
    .unwrap()
    .unwrap();
    fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"core-a"}}"#));
    let reply = super::verb::goal(&ctx, &request(&[], &["Clear", "All"])).unwrap();
    assert_eq!(
        reply["changes"].as_array().map(Vec::len),
        Some(2),
        "{reply:?}"
    );
    let after = crate::agents::team_state::goals_read(&ctx, "core-a").unwrap();
    assert_eq!((after.session, after.agents.len()), (None, 0));
}

// A key repeated inside one goal (`text` twice) refuses the whole record, as a repeated address does: every object
// holds each key once.
#[test]
fn a_duplicate_key_inside_a_goal_refuses_the_whole_record() {
    let (_fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t2"), "two", 1))
        .unwrap()
        .unwrap();
    let path = ctx.state_root.join("goals").join("core-a.json");
    let raw = r#"{"coreId":"core-a","session":null,"agents":{"t1":{"text":"first","text":"second","setMs":1}}}"#;
    std::fs::write(&path, raw).unwrap();
    assert!(
        crate::agents::team_state::goals_read(&ctx, "core-a").is_err(),
        "a goal with its text twice was listed"
    );
    assert!(
        crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t2"), "x", 2)).is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), raw.as_bytes());
}

// `goal` learns its core by one raw `hello` on the core's own endpoint and never runs the hc CLI: every hc verb may
// start a core (`server status` does; measured), and a list must never start one.
#[test]
fn a_list_asks_its_core_by_a_raw_hello_and_runs_no_hc_command() {
    let (fakes, mut ctx, _w) = goal_world();
    ctx.env = crate::ctx::Env::from_pairs(
        ctx.env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .chain([("XDG_RUNTIME_DIR".to_string(), "/run/u".to_string())]),
    );
    fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"core-a"}}"#));
    let reply = super::verb::goal(&ctx, &request(&[], &["List"])).unwrap();
    assert_eq!(reply["coreId"], "core-a");
    let calls = fakes.hc_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].1, ["@raw", "hello"], "{calls:?}");
    // The core's own endpoint: the named pipe of its session on Windows, else its socket under XDG_RUNTIME_DIR.
    let own = if cfg!(windows) {
        std::path::PathBuf::from(r"\\.\pipe\default")
    } else {
        std::path::Path::new("/run/u")
            .join("herdr-core")
            .join("default.sock")
    };
    assert_eq!(calls[0].0, own, "the core's own endpoint");
    assert_eq!(
        fakes.raw_requests(),
        [json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": {}})],
        "one hello, and nothing that may start a core"
    );
    fakes.hc_done().unwrap();
}

// A core that does not answer the raw hello (stopped, or no endpoint at all) refuses the list: nothing starts one.
#[test]
fn a_list_on_a_stopped_core_refuses_and_starts_nothing() {
    let (fakes, mut ctx, _w) = goal_world();
    ctx.env = crate::ctx::Env::from_pairs([("XDG_RUNTIME_DIR", "/run/u")]);
    fakes.hc_expect(
        &["@raw", "hello"],
        Ok(crate::spawn::Out {
            code: 1,
            stdout: String::new(),
            stderr: String::new(),
        }),
    );
    let why = super::verb::goal(&ctx, &request(&[], &["List"])).unwrap_err();
    assert_eq!(why.check, "hc");
    assert!(why.message.contains("not running"), "{}", why.message);
    assert_eq!(fakes.hc_calls().len(), 1);
    // An empty environment: on Unix there is no endpoint, so nothing is asked; on Windows the session's default pipe
    // is the endpoint, so the one hello is asked there, and refused the same way.
    ctx.env = crate::ctx::Env::default();
    if cfg!(windows) {
        fakes.hc_expect(
            &["@raw", "hello"],
            Ok(crate::spawn::Out {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            }),
        );
    }
    let why = super::verb::goal(&ctx, &request(&[], &["List"])).unwrap_err();
    assert_eq!(why.check, "hc");
    let asked = if cfg!(windows) { 2 } else { 1 };
    assert_eq!(
        fakes.hc_calls().len(),
        asked,
        "no endpoint on Unix: nothing is asked"
    );
    fakes.hc_done().unwrap();
}

// The record keeps, per address, what the agent last received (the goal's hash, or a clear, and its turn) and the
// idle period it was last nudged for; they round-trip, and a malformed one refuses the whole record.
#[test]
fn the_record_keeps_what_each_agent_received_and_was_nudged_for() {
    use crate::goals::keeper_spec::{Received, goal_hash};
    let mut g = Goals::new("core-a");
    g.set(Some("t1"), "ship it", 1).unwrap();
    g.delivery.entry("t1".into()).or_default().received = Some(Received {
        goal: Some(goal_hash("ship it")),
        turn: 4,
    });
    g.delivery.entry("t2".into()).or_default().received = Some(Received {
        goal: None,
        turn: 2,
    });
    g.delivery.entry("t1".into()).or_default().nudged = Some(crate::goals::nudge::Period {
        turn: 5,
        idle_since_ms: 900,
    });
    let v = g.to_json();
    assert_eq!(v["delivery"]["t1"]["lastReceived"]["turn"], 4);
    assert_eq!(v["delivery"]["t2"]["lastReceived"]["goal"], Value::Null);
    assert_eq!(v["delivery"]["t1"]["lastNudged"]["idleSinceMs"], 900);
    assert_eq!(Goals::from_json(&v), Some(g.clone()));
    // No delivery yet: the record is written as before, with no delivery field.
    assert!(Goals::new("core-a").to_json().get("delivery").is_none());
    for bad in [
        json!({"t1": {"lastReceived": {"goal": "not a hash", "turn": 1}}}),
        json!({"t1": {"lastReceived": {"goal": null}}}),
        json!({"t1": {"lastNudged": {"turn": 1}}}),
        json!({"-x": {}}),
        json!({"t1": {"other": 1}}),
    ] {
        let mut v = g.to_json();
        v["delivery"] = bad.clone();
        assert_eq!(Goals::from_json(&v), None, "{bad}");
    }
}

// What the keeper gave an agent is written into the record under the goals lock: the change it received, and the
// idle period it was nudged for. A clear received ends the agent's entry, so a cleared record ends up empty.
#[test]
fn the_keeper_records_what_it_gave_under_the_goals_lock() {
    use crate::goals::keeper_spec::{Received, goal_hash};
    let (fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "ship it", 1))
        .unwrap()
        .unwrap();
    let before = fakes.locks().len();
    let got = Received {
        goal: Some(goal_hash("ship it")),
        turn: 3,
    };
    crate::agents::team_state::goals_delivered(&ctx, "core-a", "t1", Some(got.clone()), None)
        .unwrap();
    let p = crate::goals::nudge::Period {
        turn: 3,
        idle_since_ms: 50,
    };
    crate::agents::team_state::goals_delivered(&ctx, "core-a", "t1", None, Some(p)).unwrap();
    let g = crate::agents::team_state::goals_read(&ctx, "core-a").unwrap();
    assert_eq!(g.delivery["t1"].received, Some(got));
    assert_eq!(g.delivery["t1"].nudged, Some(p));
    assert!(
        fakes.locks()[before..].iter().any(|l| l == "+goals-core-a"),
        "{:?}",
        fakes.locks()
    );
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.clear_checked(Some("t1")))
        .unwrap()
        .unwrap();
    crate::agents::team_state::goals_delivered(
        &ctx,
        "core-a",
        "t1",
        Some(Received {
            goal: None,
            turn: 4,
        }),
        None,
    )
    .unwrap();
    let g = crate::agents::team_state::goals_read(&ctx, "core-a").unwrap();
    assert!(g.is_empty() && g.delivery.is_empty(), "{g:?}");
}

// The keeper's check right before a send reads the record under the goals lock and writes and flushes nothing.
#[test]
fn the_keepers_check_reads_under_the_lock_and_writes_nothing() {
    let (fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| g.set(Some("t1"), "one", 1))
        .unwrap()
        .unwrap();
    let path = ctx.state_root.join("goals").join("core-a.json");
    let bytes = std::fs::read(&path).unwrap();
    let before = fakes.locks().len();
    let (got, syncs) = crate::state::fs::record_syncs(|| {
        crate::agents::team_state::goals_checked(&ctx, "core-a", |g| g.agents.len())
    });
    assert_eq!(got.unwrap(), 1);
    assert!(syncs.is_empty(), "{syncs:?}");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(fakes.locks()[before..].iter().any(|l| l == "+goals-core-a"));
}

// A change starts the core's keeper over the raw API (`terminal.run`, hidden, unique by name, with the starter's state
// root); a keeper already running (its name taken) is fine. The reply says the keeper delivers it. A list starts none.
#[test]
fn a_change_starts_the_keeper_and_a_list_does_not() {
    let (fakes, ctx, _w) = goal_world();
    fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"core-a"}}"#));
    fakes.hc_expect(&["@raw", "terminal.run"], ok(r#"{"address":"t9"}"#));
    let reply = super::verb::goal(&ctx, &request(&["t1", "ship it"], &[])).unwrap();
    assert_eq!(reply["delivery"], "recorded; the goal keeper delivers it");
    assert_eq!(reply["keeper"], "started");
    let run = &fakes.raw_requests()[1];
    assert_eq!(run["method"], "terminal.run");
    assert_eq!(
        run["params"]["argv"],
        json!([ctx.exe.to_string_lossy(), "goal-keeper", "core-a"])
    );
    assert_eq!(
        run["params"]["env"]["MUX_AGENTS_STATE"],
        ctx.state_root.to_string_lossy().as_ref()
    );
    // Already running: hc refuses the name.
    fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"core-a"}}"#));
    fakes.hc_expect(
        &["@raw", "terminal.run"],
        ok(r#"{"error":{"code":-32000,"data":{"kind":"name_taken"},"message":"taken"}}"#),
    );
    let reply = super::verb::goal(&ctx, &request(&["t1"], &["Clear"])).unwrap();
    assert_eq!(reply["keeper"], "running");
    fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"core-a"}}"#));
    super::verb::goal(&ctx, &request(&[], &["List"])).unwrap();
    assert_eq!(fakes.raw_requests().len(), 5, "a list started a keeper");
    fakes.hc_done().unwrap();
}

// A keeper that could not be started leaves the change recorded and says so; the next change tries again.
#[test]
fn a_keeper_that_cannot_start_leaves_the_change_recorded() {
    let (fakes, ctx, _w) = goal_world();
    fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"core-a"}}"#));
    fakes.hc_expect(
        &["@raw", "terminal.run"],
        Ok(crate::spawn::Out {
            code: 1,
            stdout: String::new(),
            stderr: String::new(),
        }),
    );
    let reply = super::verb::goal(&ctx, &request(&["t1", "ship it"], &[])).unwrap();
    assert_eq!(reply["keeper"], "not started");
    assert!(
        reply["delivery"]
            .as_str()
            .unwrap()
            .contains("could not be started"),
        "{reply:?}"
    );
    assert_eq!(
        crate::agents::team_state::goals_read(&ctx, "core-a")
            .unwrap()
            .agents["t1"]
            .text,
        "ship it"
    );
}

// The core-targeted entry `open -Goal` uses: a session goal recorded on a named core, with the verb's checks (a person
// only, the text rules, the cap), and that core's keeper started as `goal -Session` starts it.
#[test]
fn a_session_goal_is_recorded_on_a_named_core_and_its_keeper_started() {
    let (fakes, ctx, _w) = goal_world();
    fakes.hc_expect(&["@raw", "terminal.run"], ok(r#"{"address":"t9"}"#));
    let reply = super::verb::record_session_goal(&ctx, "Core-B", "keep the tests green").unwrap();
    assert_eq!(reply["coreId"], "core-b");
    assert_eq!(reply["keeper"], "started");
    assert_eq!(
        crate::agents::team_state::goals_read(&ctx, "core-b")
            .unwrap()
            .session
            .map(|g| g.text),
        Some("keep the tests green".into())
    );
    assert_eq!(fakes.raw_requests()[0]["params"]["argv"][2], "core-b");
    for bad in ["", "clear", "two\nlines"] {
        let why = super::verb::record_session_goal(&ctx, "core-b", bad).unwrap_err();
        assert_eq!(why.check, "usage", "{bad:?}");
    }
    assert_eq!(
        fakes.raw_requests().len(),
        1,
        "a refused goal started a keeper"
    );
    fakes.hc_done().unwrap();
    let (_f, agent, _w2) = person_or_agent(true);
    let why = super::verb::record_session_goal(&agent, "core-b", "x y").unwrap_err();
    assert_eq!(why.check, "authority");
}

// A second keeper of the same core takes no lock and exits 0 at once, asking the core nothing.
#[test]
fn a_second_keeper_exits_at_once() {
    let (fakes, ctx, _w) = goal_world();
    fakes.lock_timeout(&crate::goals::keeper_spec::lock_key("core-a"));
    let args: Vec<String> = ["goal-keeper", "core-a"].map(String::from).to_vec();
    assert_eq!(super::keeper::main(&ctx, &args), 0);
    assert!(fakes.raw_requests().is_empty() && fakes.hc_calls().is_empty());
    assert_eq!(
        super::keeper::main(&ctx, &["goal-keeper".into(), "Core-A".into()]),
        2,
        "not a canonical id"
    );
}

// `-List` shows each goal as set, delivered or not, and the turn it went in at; never "met" (hc carries no such
// signal). Per agent, the delivery says whether what it last received is its goal now.
#[test]
fn a_list_shows_set_delivered_and_received_and_never_met() {
    use crate::goals::keeper_spec::{Received, goal_hash};
    let (fakes, ctx, _w) = goal_world();
    crate::agents::team_state::goals(&ctx, "core-a", |g| {
        g.set(None, "all", 1)?;
        g.set(Some("t1"), "one", 2)?;
        g.set(Some("t2"), "two", 3)
    })
    .unwrap()
    .unwrap();
    for (a, text, turn) in [("t1", "one", 4), ("t3", "all", 6), ("t2", "old", 1)] {
        let got = Received {
            goal: Some(goal_hash(text)),
            turn,
        };
        crate::agents::team_state::goals_delivered(&ctx, "core-a", a, Some(got), None).unwrap();
    }
    fakes.hc_expect(&["@raw", "hello"], ok(r#"{"core":{"id":"core-a"}}"#));
    let reply = super::verb::goal(&ctx, &request(&[], &["List"])).unwrap();
    assert_eq!(reply["agents"]["t1"]["setMs"], 2);
    assert_eq!(
        reply["delivery"]["t1"],
        json!({"delivered": true, "turn": 4})
    );
    assert_eq!(
        reply["delivery"]["t3"],
        json!({"delivered": true, "turn": 6}),
        "the session goal"
    );
    assert_eq!(
        reply["delivery"]["t2"],
        json!({"delivered": false, "turn": 1}),
        "an earlier goal: its new one is not delivered yet"
    );
    let text = super::verb::goal_text(&reply, false);
    assert!(text.contains("t1: one (delivered at turn 4)"), "{text}");
    assert!(text.contains("t2: two (set; not delivered yet)"), "{text}");
    assert!(
        text.contains("t3: the session goal (delivered at turn 6)"),
        "{text}"
    );
    assert!(!text.to_lowercase().contains("met"), "{text}");
    assert!(!reply.contains_key("met"));
}

// A caller that reaches its core through HC_SOCKET starts a keeper that reaches the same core: the socket goes with it.
#[test]
fn the_keeper_reaches_the_core_its_starter_reached() {
    let (fakes, mut ctx, _w) = goal_world();
    ctx.env = crate::ctx::Env::from_pairs([("HC_SOCKET", "/elsewhere/h.sock")]);
    fakes.hc_expect(&["@raw", "terminal.run"], ok(r#"{"address":"t9"}"#));
    assert_eq!(super::verb::start_keeper(&ctx, "core-a"), "started");
    assert_eq!(
        fakes.raw_requests()[0]["params"]["env"]["HC_SOCKET"],
        "/elsewhere/h.sock"
    );
    assert_eq!(
        fakes.hc_calls()[0].0,
        std::path::PathBuf::from("/elsewhere/h.sock")
    );
}
