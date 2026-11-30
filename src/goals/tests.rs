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
