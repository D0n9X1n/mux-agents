use super::*;

const E: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[test]
fn revision() {
    for seq in [1, 10, u64::MAX] {
        let wire = format!("{E}.{seq}");
        let rev = Rev::parse(&wire).unwrap();
        assert_eq!(rev.wire(), wire);
    }
    for bad in [
        "1".into(),
        format!("{E}.0"),
        format!("{E}.01"),
        format!("{E}.+1"),
        format!("{E}.18446744073709551616"),
        format!("{}.1", E.to_uppercase()),
        format!("{}g.1", &E[1..]),
        format!("{}.1", &E[1..]),
        format!("{E}.1.1"),
    ] {
        assert!(Rev::parse(&bad).is_err(), "{bad}");
    }
}

#[test]
fn text() {
    for (limit, normalize) in [
        (2000, goal_line as fn(&str) -> Result<&str, Error>),
        (1000, summary_line),
    ] {
        let exact = "é".repeat(limit / 2);
        assert_eq!(normalize(&exact), Ok(exact.as_str()));
        assert_eq!(normalize(&format!("{exact}x")), Err(Error::Usage));
        for (input, expected) in [(" a \r\n", " a "), ("reset\n", "reset"), ("/goal", "/goal")] {
            assert_eq!(normalize(input), Ok(expected));
        }
        for bad in [
            "",
            "  \r\n",
            "x\n\n",
            "x\r",
            "a\tb",
            "x\u{85}",
            "x\u{2028}",
            "x\u{2029}",
        ] {
            assert_eq!(normalize(bad), Err(Error::Usage));
        }
    }
}

fn addr(id: &str, name: &str) -> Addr {
    Addr {
        id: id.into(),
        name: name.into(),
        mailbox: format!("box-{id}"),
        pane: format!("pane-{id}"),
    }
}
fn roster() -> Roster {
    Roster {
        team: "team".into(),
        leader: addr("L", "lead"),
        members: vec![addr("B", "bee"), addr("C", "cee")],
    }
}
fn proof(id: &str) -> Proof {
    Proof {
        team: "team".into(),
        id: id.into(),
        generation: "g1".into(),
        session: "s1".into(),
        role: if id == "L" {
            Role::Leader
        } else {
            Role::Member
        },
    }
}

#[test]
fn scoped() {
    let mut r = roster();
    let l = proof("L");
    assert_eq!(authority(None, &r, Role::Leader), Err(Error::Authority));
    for invalid in [
        Proof {
            team: "elsewhere".into(),
            ..l.clone()
        },
        Proof {
            role: Role::Member,
            ..l.clone()
        },
        proof("B"),
    ] {
        assert_eq!(
            authority(Some(&invalid), &r, Role::Leader),
            Err(Error::Authority)
        );
    }
    assert_eq!(authority(Some(&l), &r, Role::Leader), Ok(&l));
    for changed in [
        Proof {
            generation: "g2".into(),
            ..l.clone()
        },
        Proof {
            session: "s2".into(),
            ..l.clone()
        },
    ] {
        assert_eq!(recheck(&l, &changed), Err(Error::Authority));
    }
    r.members.push(addr("D", "bee"));
    r.members.push(addr("F", "B"));
    let resolve = |token, clear| r.target(token, clear, token == "gone");
    assert_eq!(resolve("B", false).as_deref(), Ok("B"));
    assert_eq!(resolve("cee", false).as_deref(), Ok("C"));
    for token in ["L", "lead", "bee", "foreign-only"] {
        assert_eq!(resolve(token, true), Err(Error::Target));
    }
    assert_eq!(resolve("gone", true).as_deref(), Ok("gone"));
    assert_eq!(resolve("gone", false), Err(Error::Target));
}

fn empty() -> Goals {
    Goals::new("team", E).unwrap()
}
fn changed(delta: Result<Delta, Error>) -> Goals {
    match delta.unwrap() {
        Delta::Changed(next) => *next,
        Delta::Unchanged => panic!("expected a change"),
    }
}
fn edit(g: &Goals, target: Option<&str>, text: Option<&str>, time: &str) -> Result<Delta, Error> {
    g.edit(Some(&proof("L")), &roster(), target, text, time)
}
#[test]
fn source_edits() {
    assert_eq!(Goals::new("team", "bad"), Err(Error::Usage));
    let g = empty();
    assert_eq!(edit(&g, None, None, "t0"), Ok(Delta::Unchanged));
    let empty_team = Roster {
        members: Vec::new(),
        ..roster()
    };
    let one = changed(g.edit(Some(&proof("L")), &empty_team, None, Some(" T \n"), "t1"));
    assert_eq!(g, empty());
    assert_eq!(
        one.team_source
            .assignment
            .as_ref()
            .map(|a| (&*a.text, &*a.set_at, a.rev.wire())),
        Some((" T ", "t1", format!("{E}.1")))
    );
    assert_eq!(edit(&one, None, Some(" T "), "t2"), Ok(Delta::Unchanged));
    assert_eq!(edit(&one, Some("B"), None, "t2"), Ok(Delta::Unchanged));
    let impostor = Proof {
        role: Role::Leader,
        ..proof("B")
    };
    let before = one.clone();
    let set = one.edit(Some(&impostor), &roster(), None, Some("replacement"), "t2");
    let clear = one.edit(Some(&impostor), &roster(), None, None, "t2");
    assert_eq!((set, clear), (Err(Error::Authority), Err(Error::Authority)));
    assert_eq!(one, before);
    let two = changed(edit(&one, None, None, "t2"));
    assert_eq!((two.seq, two.team_source.change), (2, 2));
    assert!(two.team_source.assignment.is_none());
    let three = changed(edit(&two, None, Some(" T "), "t3"));
    assert_eq!(
        three.team_source.assignment.unwrap().rev.wire(),
        format!("{E}.3")
    );
    let mut full = one;
    full.seq = u64::MAX;
    let before = full.clone();
    assert_eq!(edit(&full, None, None, "t2"), Err(Error::Overflow));
    assert_eq!(edit(&full, None, Some(" T "), "t2"), Ok(Delta::Unchanged));
    assert_eq!(full, before);
    let foreign = Roster {
        team: "other".into(),
        ..roster()
    };
    assert_eq!(
        g.edit(
            Some(&Proof {
                team: "other".into(),
                ..proof("L")
            }),
            &foreign,
            None,
            Some("X"),
            "now"
        ),
        Err(Error::Authority)
    );
    assert_eq!(
        g.edit(Some(&proof("B")), &roster(), Some("unknown"), None, "now"),
        Err(Error::Authority)
    );
    assert_eq!(edit(&g, Some("lead"), Some("X"), "now"), Err(Error::Target));
    assert_eq!(
        g.edit(None, &roster(), Some("unknown"), Some("x\n\n"), "now"),
        Err(Error::Usage)
    );
}

#[test]
fn effective_transitions() {
    let r = roster();
    let t = changed(edit(&empty(), None, Some("T"), "t1"));
    let x = changed(edit(&t, Some("B"), Some("X"), "t2"));
    let fallback = changed(edit(&x, Some("B"), None, "t3"));
    let value = |g: &Goals, id| {
        let e = g.effective(&r, id).unwrap();
        (
            e.transition,
            e.assignment.map(|a| (a.text.clone(), a.rev.seq)),
        )
    };
    assert_eq!(value(&t, "B"), (1, Some(("T".into(), 1))));
    assert_eq!(value(&x, "B"), (2, Some(("X".into(), 2))));
    assert_eq!(value(&fallback, "B"), (3, Some(("T".into(), 1))));
    assert_eq!(value(&fallback, "new-member"), (1, Some(("T".into(), 1))));
    let changed_team = changed(edit(&x, None, Some("T2"), "t3"));
    assert_eq!(value(&changed_team, "B"), value(&x, "B"));
    let cleared = changed(edit(&fallback, None, None, "t4"));
    let ack = &t.team_source.assignment.as_ref().unwrap().rev;
    assert_eq!(value(&cleared, "B"), (4, None));
    let e = cleared.effective(&r, "B").unwrap();
    assert!(e.clear_due(Some(ack)));
    assert!(!e.clear_due(None));
    assert!(!fallback.effective(&r, "B").unwrap().clear_due(Some(ack)));
    for state in [&t, &x, &fallback, &cleared] {
        assert_eq!(value(state, "L"), (0, None));
        assert!(!state.effective(&r, "L").unwrap().clear_due(Some(ack)));
    }
}

fn history(count: u64, summary: &str) -> History {
    history_at(count, summary, "finished")
}
fn rev(n: u64) -> Rev {
    Rev::parse(&format!("{E}.{n}")).unwrap()
}
#[test]
fn histories() {
    let mut t = changed(edit(&empty(), None, Some("T"), "t1"));
    let b = ("B".into(), rev(1));
    let c = ("C".into(), rev(1));
    t.hist.insert(b.clone(), history(3, "B met"));
    t.hist.insert(c.clone(), history(1, "C met"));
    assert_eq!(edit(&t, None, Some("T"), "later"), Ok(Delta::Unchanged));
    let mut x = changed(edit(&t, Some("B"), Some("X"), "t2"));
    let bx = ("B".into(), rev(2));
    x.hist.insert(bx.clone(), history(2, "X met"));
    let absent = Roster {
        members: vec![addr("C", "cee")],
        ..roster()
    };
    let unrelated = changed(x.edit(Some(&proof("L")), &absent, Some("C"), Some("Z"), "now"));
    assert_eq!(unrelated.hist, x.hist);
    for next in [
        changed(edit(&x, Some("B"), Some("Y"), "now")),
        changed(edit(&x, Some("B"), None, "now")),
    ] {
        assert_eq!(next.hist, t.hist);
    }
    for next in [
        changed(edit(&x, None, Some("T2"), "now")),
        changed(edit(&x, None, None, "now")),
    ] {
        assert_eq!(next.hist.len(), 1);
        assert_eq!(next.hist[&bx], history(2, "X met"));
    }
    assert_eq!(x.hist[&b], history(3, "B met"));
    assert_eq!(x.hist[&c], history(1, "C met"));
}

fn owner(id: &str) -> Owner {
    Owner {
        id: id.into(),
        generation: "g1".into(),
    }
}
fn witness(n: u64) -> Witness {
    Witness {
        team: "team".into(),
        epoch: E.into(),
        owner: owner("B"),
        transition: n,
        rev: Some(rev(n)),
    }
}
fn offered(pending: Option<&Witness>, acked: Option<&Witness>) -> Offered {
    Offered {
        settled: true,
        pending: pending.cloned(),
        acked: acked.cloned(),
    }
}
#[test]
fn selection() {
    let x = witness(1);
    let y = witness(2);
    let o = owner("B");
    assert_eq!(offered(Some(&y), Some(&x)).capture(&o), Ok(y.clone()));
    // Physical/held batches supply no goal witness.
    assert_eq!(offered(None, Some(&x)).capture(&o), Ok(x.clone()));
    let foreign = Witness {
        owner: owner("C"),
        ..y.clone()
    };
    let resumed = Witness {
        owner: Owner {
            generation: "g2".into(),
            ..o.clone()
        },
        ..y.clone()
    };
    for wrong_owner in [&foreign, &resumed] {
        assert_eq!(
            offered(Some(wrong_owner), Some(&x)).capture(&o),
            Err(Error::Stale)
        );
    }
    assert_eq!(offered(None, Some(&foreign)).capture(&o), Err(Error::Stale));
    assert_eq!(offered(None, None).capture(&o), Err(Error::Stale));
    let clear = Witness {
        rev: None,
        ..y.clone()
    };
    assert_eq!(
        offered(Some(&clear), Some(&x)).capture(&o),
        Err(Error::Stale)
    );
    assert_eq!(offered(None, Some(&clear)).capture(&o), Err(Error::Stale));
    for mut view in [offered(Some(&y), Some(&x)), offered(None, None)] {
        view.settled = false;
        assert_eq!(view.capture(&o), Err(Error::Mail));
    }
}

#[test]
fn binding() {
    let t = changed(edit(&empty(), None, Some("T"), "t1"));
    let x = changed(edit(&t, Some("B"), Some("X"), "t2"));
    let fallback = changed(edit(&x, Some("B"), None, "t3"));
    let p = proof("B");
    let r = roster();
    let w = witness(1);
    let named = |g: &Goals| {
        g.bind(Some(&p), &r, Binding::Named(&rev(1)))
            .map(|a| a.text.clone())
    };
    assert_eq!(named(&t), Ok("T".into()));
    assert_eq!(named(&x), Err(Error::Stale));
    assert_eq!(named(&fallback), Ok("T".into()));
    let captured = offered(Some(&w), None).capture(&owner("B")).unwrap();
    let bind = |g: &Goals, entry: &Witness, locked: Offered| {
        g.bind(
            Some(&p),
            &r,
            Binding::Bare {
                entry,
                locked: &locked,
            },
        )
        .map(|a| a.rev.clone())
    };
    assert_eq!(bind(&t, &captured, offered(None, Some(&w))), Ok(rev(1)));
    // Entry still matches the effective assignment. Only the under-lock selection has changed.
    assert_eq!(
        bind(&t, &captured, offered(Some(&witness(2)), None)),
        Err(Error::Stale)
    );
    for bad in [
        Witness {
            team: "other".into(),
            ..w.clone()
        },
        Witness {
            owner: owner("C"),
            ..w.clone()
        },
        Witness {
            owner: Owner {
                generation: "g2".into(),
                ..owner("B")
            },
            ..w.clone()
        },
        Witness {
            epoch: "b".repeat(32),
            ..w.clone()
        },
        Witness {
            rev: None,
            ..w.clone()
        },
    ] {
        assert_eq!(bind(&t, &bad, offered(Some(&bad), None)), Err(Error::Stale));
    }
    assert_eq!(bind(&x, &w, offered(Some(&w), None)), Err(Error::Stale));
    assert_eq!(
        bind(&fallback, &w, offered(Some(&w), None)),
        Err(Error::Stale)
    );
    let current = Witness {
        transition: 3,
        ..w.clone()
    };
    assert_eq!(
        bind(&fallback, &w, offered(Some(&current), None)),
        Err(Error::Stale)
    );
    assert_eq!(
        bind(&fallback, &current, offered(Some(&current), None)),
        Ok(rev(1))
    );
    assert_eq!(
        bind(
            &t,
            &w,
            Offered {
                settled: false,
                ..offered(None, None)
            }
        ),
        Err(Error::Mail)
    );
    assert_eq!(
        t.bind(None, &r, Binding::Named(&rev(1))),
        Err(Error::Authority)
    );
}

#[test]
fn frozen_address() {
    let t = changed(edit(&empty(), None, Some("T"), "t1"));
    let mut r = roster();
    let a = t.team_source.assignment.as_ref().unwrap();
    let done = Done {
        summary: "first".into(),
        at: "t2".into(),
    };
    let freeze = |r: &Roster, i| Report::freeze(&r.team, &r.leader, &r.members[i], a, &done, 2);
    let report = freeze(&r, 0);
    assert_eq!(report.id, "1d94efeb9d070abf5dfa003afc94865c");
    assert_eq!(freeze(&r, 0), report);
    assert_ne!(freeze(&r, 1).id, report.id);
    r.leader.mailbox = "moved".into();
    r.members[0] = addr("D", "successor");
    assert_eq!(
        (&*report.team, &*report.leader_id, &*report.leader_box),
        ("team", "L", "box-L")
    );
    assert_eq!(report.sender, addr("B", "bee"));
    assert_eq!(report.op, 2);
    assert_eq!(report.done, done);
    assert_eq!(report.assignment.rev, rev(1));
    assert_eq!(report.assignment.text, "T");
    assert_eq!(report.assignment.set_at, "t1");
    assert_eq!(report.assignment.setter, "L");
    assert_eq!(report.assignment.member, None);

    let own = changed(edit(&t, Some("bee"), Some("T"), "t2"));
    let completed = changed(finish(&own, "B", 2, "met override", "t3"));
    let cleared = changed(edit(&completed, Some("B"), None, "t4"));
    let owed = &cleared.reports()[0];
    assert_eq!(owed.assignment.member.as_deref(), Some("B"));
    assert_eq!(owed.assignment.rev, rev(2));
}

fn finish(g: &Goals, id: &str, n: u64, summary: &str, at: &str) -> Result<Delta, Error> {
    g.complete_named(Some(&proof(id)), &roster(), &rev(n), summary, at)
        .map(|c| c.delta)
}
#[test]
fn first_completion() {
    let t = changed(edit(&empty(), None, Some("T"), "t1"));
    let before = t.clone();
    let confirmed = t
        .complete_named(Some(&proof("B")), &roster(), &rev(1), " first \r\n", "t2")
        .unwrap();
    let goal = confirmed.goal;
    let first = confirmed.first;
    assert_eq!(goal, *t.team_source.assignment.as_ref().unwrap());
    assert_eq!(
        first,
        Done {
            summary: " first ".into(),
            at: "t2".into()
        }
    );
    let b = changed(Ok(confirmed.delta));
    assert_eq!(t, before);
    assert_eq!(b.seq, 2);
    assert_eq!(b.owed.len(), 1);
    let report = &b.owed[0];
    assert_eq!(report.op, 2);
    assert_eq!(report.sender, addr("B", "bee"));
    assert_eq!(
        report.done,
        Done {
            summary: " first ".into(),
            at: "t2".into()
        }
    );
    assert_eq!(
        b.hist[&("B".into(), rev(1))].done.as_ref(),
        Some(&report.done)
    );
    let retry = b
        .complete_named(Some(&proof("B")), &roster(), &rev(1), "different", "later")
        .unwrap();
    assert_eq!(
        (retry.goal, retry.first, retry.delta),
        (goal, first, Delta::Unchanged)
    );
    assert_eq!(edit(&b, None, Some("T"), "later"), Ok(Delta::Unchanged));
    let c = changed(finish(&b, "C", 1, "other", "t3"));
    assert_eq!(c.owed.len(), 2);
    assert_eq!(c.owed[0], *report);
    assert_ne!(c.owed[1].id, report.id);
    for next in [
        changed(edit(&c, None, None, "now")),
        changed(edit(&c, None, Some("T2"), "now")),
    ] {
        assert!(next.hist.is_empty());
        assert_eq!(next.owed, c.owed);
    }
    let r = roster();
    let v = rev(1);
    for invalid in [
        None,
        Some(proof("L")),
        Some(proof("D")),
        Some(Proof {
            team: "other".into(),
            ..proof("B")
        }),
        Some(Proof {
            role: Role::Member,
            ..proof("L")
        }),
    ] {
        assert_eq!(
            t.complete_named(invalid.as_ref(), &r, &v, "ok", "now"),
            Err(Error::Authority)
        );
    }
    assert_eq!(finish(&b, "B", 1, "x\n\n", "now"), Err(Error::Usage));
    assert!(t.hist.is_empty());
    assert!(t.owed.is_empty());
}

#[test]
fn admission() {
    let mut g = empty();
    for i in 0..32 {
        g = changed(edit(&g, None, Some(&format!("goal {i}")), "assigned"));
        g = changed(finish(&g, "B", g.seq, "done", "now"));
    }
    let n = g.seq - 1;
    assert_eq!(g.owed.len(), 32);
    assert_eq!(
        g.owed
            .iter()
            .map(|r| &r.id)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        32
    );
    let before = g.clone();
    assert_eq!(finish(&g, "B", n, "retry", "later"), Ok(Delta::Unchanged));
    assert_eq!(finish(&g, "C", n, "new", "later"), Err(Error::Full));
    assert_eq!(g, before);
    let mut exhausted = g.clone();
    exhausted.seq = u64::MAX;
    assert_eq!(
        finish(&exhausted, "B", n, "retry", "later"),
        Ok(Delta::Unchanged)
    );
    assert_eq!(finish(&exhausted, "C", n, "new", "later"), Err(Error::Full));
    // Supplied state after a later delivery has been proved; this model does not drain mail.
    exhausted.owed.remove(0);
    assert_eq!(
        finish(&exhausted, "C", n, "new", "later"),
        Err(Error::Overflow)
    );
    g.owed.remove(0);
    let admitted = changed(finish(&g, "C", n, "new", "later"));
    assert_eq!(admitted.owed.len(), 32);
    assert_eq!(admitted.seq, g.seq + 1);
}

#[test]
fn acked_x_unseen_y() {
    let x = changed(edit(&empty(), None, Some("X"), "x time"));
    let y = changed(edit(&x, None, Some("Y"), "y time"));
    let (wx, wy) = (witness(1), witness(2));
    let locked = offered(Some(&wy), Some(&wx));
    let saved = locked.clone();
    let entry = locked.capture(&owner("B")).unwrap();
    let complete = |g: &Goals, entry: &Witness, locked: &Offered, summary, at| {
        g.complete_offered(Some(&proof("B")), &roster(), entry, locked, summary, at)
    };
    // The older acknowledgement still matches X, but another owner's pending goal bars its use.
    let with_report = changed(finish(&x, "C", 1, "C met X", "earlier"));
    let original = with_report.clone();
    let foreign_pending = Witness {
        owner: owner("C"),
        ..wy.clone()
    };
    let foreign_locked = offered(Some(&foreign_pending), Some(&wx));
    assert_eq!(
        complete(&with_report, &wx, &foreign_locked, "B met X", "later"),
        Err(Error::Stale)
    );
    assert_eq!(with_report.reports(), original.reports());
    assert_eq!(with_report, original);
    let before = y.clone();
    let other_epoch = Rev::parse(&format!("{}.2", "f".repeat(32))).unwrap();
    assert_eq!(
        y.complete_named(
            Some(&proof("B")),
            &roster(),
            &other_epoch,
            "wrong epoch",
            "later"
        ),
        Err(Error::Stale)
    );
    assert_eq!(finish(&y, "B", 1, "explicit X", "later"), Err(Error::Stale));
    assert_eq!(
        complete(&y, &wx, &locked, "old entry", "later"),
        Err(Error::Stale)
    );
    let missing = offered(None, None);
    assert_eq!(
        complete(&y, &entry, &missing, "missing", "later"),
        Err(Error::Stale)
    );
    assert_eq!(
        complete(&y, &wx, &offered(None, Some(&wx)), "expired", "later"),
        Err(Error::Stale)
    );
    let foreign = Witness {
        epoch: "f".repeat(32),
        ..wy.clone()
    };
    assert_eq!(
        complete(
            &y,
            &foreign,
            &offered(Some(&foreign), None),
            "other epoch",
            "later"
        ),
        Err(Error::Stale)
    );
    assert_eq!(
        complete(
            &y,
            &entry,
            &Offered {
                settled: false,
                ..locked.clone()
            },
            "uncertain",
            "later"
        ),
        Err(Error::Mail)
    );
    let confirmed = complete(&y, &entry, &locked, "summary for Y", "first time").unwrap();
    let goal = confirmed.goal;
    let first = confirmed.first;
    assert_eq!(goal.rev, rev(2));
    assert_eq!(goal.text, "Y");
    assert_eq!(
        first,
        Done {
            summary: "summary for Y".into(),
            at: "first time".into()
        }
    );
    let b = changed(Ok(confirmed.delta));
    assert_eq!(locked, saved);
    assert_eq!(y, before);
    let ack = offered(None, Some(&wy));
    assert_eq!(
        changed(complete(&y, &entry, &ack, "summary for Y", "first time").map(|c| c.delta)),
        b
    );
    let retry = complete(&b, &entry, &ack, "retry", "late").unwrap();
    assert_eq!(
        (retry.goal, retry.first, retry.delta),
        (goal, first, Delta::Unchanged)
    );
    assert_eq!(b.owed.len(), 1);
    let report = &b.owed[0];
    assert_eq!(report.assignment.rev, rev(2));
    assert_eq!(report.assignment.text, "Y");
    assert_eq!(
        report.done,
        Done {
            summary: "summary for Y".into(),
            at: "first time".into()
        }
    );
    assert_eq!(report.sender, addr("B", "bee"));
    assert_eq!(report.leader_box, "box-L");
}

#[test]
fn retained_rows() {
    let t = changed(edit(&empty(), None, Some("T"), "t1"));
    let met = changed(finish(&t, "C", 1, "C met", "t2"));
    let x = changed(edit(&met, Some("B"), Some("X"), "t3"));
    let successor = Addr {
        id: "S".into(),
        name: "B".into(),
        ..addr("B", "bee")
    };
    let r = Roster {
        members: vec![successor, addr("A", "C")],
        ..roster()
    };
    let before = x.clone();
    let rows = x.list(&r).unwrap();
    let keys: Vec<_> = rows
        .iter()
        .map(|row| (row.id.as_str(), row.active))
        .collect();
    assert_eq!(
        keys,
        [
            ("L", true),
            ("S", true),
            ("A", true),
            ("B", false),
            ("C", false)
        ]
    );
    assert!(rows[0].assignment.is_none());
    for i in [1, 2, 4] {
        assert_eq!(rows[i].assignment.as_ref().unwrap().text, "T");
    }
    assert_eq!(rows[3].assignment.as_ref().unwrap().text, "X");
    assert_eq!(rows[4].history.done.as_ref().unwrap().summary, "C met");
    assert_eq!(rows[1].history, History::default());
    assert_eq!(rows[2].history, History::default());
    assert_eq!(x, before);
    let update = |id, text| x.edit(Some(&proof("L")), &r, Some(id), text, "later");
    for id in ["B", "C"] {
        assert_eq!(update(id, Some("new")), Err(Error::Target));
    }
    assert_eq!(update("C", None), Ok(Delta::Unchanged));
    let cleared = changed(update("B", None));
    for id in ["B", "C", "S", "A"] {
        assert_eq!(
            cleared.effective(&r, id).unwrap().assignment.unwrap().text,
            "T"
        );
    }
    assert_eq!(cleared.hist, met.hist);
    assert_eq!(
        x.list(&Roster {
            team: "other".into(),
            ..r
        }),
        Err(Error::Authority)
    );
}

#[test]
fn mixed_status() {
    let t = changed(edit(&empty(), None, Some("T"), "t1"));
    let r = roster();
    let mut counted = t.clone();
    for id in ["B", "C"] {
        counted.hist.insert(
            (id.into(), rev(1)),
            History {
                count: 3,
                done: None,
            },
        );
    }
    let stalled = counted.list(&r).unwrap();
    let met = changed(finish(&counted, "B", 1, "first", "t2"));
    assert_eq!(met.list(&r).unwrap()[1].status(), Status::Done);
    assert_eq!(stalled[1].status(), Status::Stalled);
    let absent = Roster {
        members: vec![r.members[1].clone()],
        ..r.clone()
    };
    let other = changed(met.edit(
        Some(&proof("L")),
        &absent,
        Some("C"),
        Some("unrelated"),
        "t3",
    ));
    let resumed = other.list(&r).unwrap();
    assert_eq!(resumed[1].history, history_at(3, "first", "t2"));
    assert_eq!(resumed[1].status(), Status::Done);
    let g2 = Proof {
        generation: "g2".into(),
        ..proof("B")
    };
    let old = witness(1);
    let bare = |w: &Witness| {
        other
            .complete_offered(Some(&g2), &r, w, &offered(None, Some(w)), "retry", "now")
            .map(|c| c.delta)
    };
    assert_eq!(bare(&old), Err(Error::Stale));
    assert_eq!(
        bare(&Witness {
            owner: Owner {
                generation: "g2".into(),
                ..owner("B")
            },
            ..old
        }),
        Ok(Delta::Unchanged)
    );
    let xb = changed(edit(&other, Some("B"), Some("X"), "t4"));
    let shadow = xb.list(&r).unwrap();
    assert_eq!(shadow[1].status(), Status::Open);
    assert_eq!(shadow[2].status(), Status::Open);
    let b = changed(edit(&xb, Some("B"), None, "t5"));
    let c = changed(edit(&b, Some("C"), None, "t6"));
    let restored = c.list(&r).unwrap();
    assert_eq!(restored[1].status(), Status::Done);
    assert_eq!(restored[2].status(), Status::Stalled);
    assert_eq!(restored[1].history, resumed[1].history);
    assert_eq!(restored[2].history, stalled[2].history);
    assert_eq!(restored[0].status(), Status::None);
    assert_eq!(shadow[1].status(), Status::Open);
    let mut almost = t.clone();
    almost.hist.insert(
        ("B".into(), rev(1)),
        History {
            count: 2,
            done: None,
        },
    );
    assert_eq!(almost.list(&r).unwrap()[1].status(), Status::Open);
}
fn history_at(count: u64, summary: &str, at: &str) -> History {
    History {
        count,
        done: Some(Done {
            summary: summary.into(),
            at: at.into(),
        }),
    }
}

#[test]
fn byte_budget() {
    let max = 512 * 1024;
    for (encoded, reserve) in [(max, 0), (max - 7, 7), (0, max)] {
        assert!(fits(encoded, reserve));
    }
    for (encoded, reserve) in [(max + 1, 0), (max - 7, 8), (usize::MAX, 1), (1, usize::MAX)] {
        assert!(!fits(encoded, reserve));
    }
}

#[test]
fn refusal_order() {
    let r = roster();
    let no_probe = || panic!("topology probed before proof recheck");
    for (id, role, wrong) in [
        ("L", Role::Leader, Role::Member),
        ("B", Role::Member, Role::Leader),
    ] {
        let entry = proof(id);
        assert_eq!(
            admit(None, Some(&entry), &r, role, no_probe),
            Err(Error::Authority)
        );
        assert_eq!(
            admit(Some(&entry), None, &r, role, no_probe),
            Err(Error::Authority)
        );
        assert_eq!(
            admit(Some(&entry), Some(&entry), &r, wrong, no_probe),
            Err(Error::Authority)
        );
        for locked in [
            Proof {
                generation: "g2".into(),
                ..entry.clone()
            },
            Proof {
                session: "s2".into(),
                ..entry.clone()
            },
            Proof {
                team: "foreign".into(),
                ..entry.clone()
            },
            Proof {
                role: wrong,
                ..entry.clone()
            },
        ] {
            assert_eq!(
                admit(Some(&entry), Some(&locked), &r, role, no_probe),
                Err(Error::Authority)
            );
        }
        for topology in [Topology::Pending, Topology::Indeterminate] {
            assert_eq!(
                admit(Some(&entry), Some(&entry), &r, role, || topology),
                Err(Error::Busy)
            );
        }
        assert_eq!(
            admit(Some(&entry), Some(&entry), &r, role, || Topology::Clear),
            Ok(())
        );
    }
    assert_eq!(
        admit(
            Some(&proof("B")),
            Some(&proof("C")),
            &r,
            Role::Member,
            no_probe
        ),
        Err(Error::Authority)
    );
}
