use super::*;

fn temp() -> PathBuf {
    // The real path: the state root is checked for links (macOS's temp folder is behind one).
    let base = std::env::temp_dir().canonicalize().unwrap();
    let d = base.join(format!("mxs-{}", crate::util::hex_id().unwrap()));
    std::fs::create_dir_all(&d).unwrap();
    // A state root is private, as the real one is made.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    d
}

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn session(name: &str, core: &str) -> Session {
    Session {
        name: name.into(),
        core: Some(core.into()),
        core_id: format!("id-{core}"),
        created_ms: 1,
        ..Session::default()
    }
}

#[test]
fn names_follow_the_rules() {
    for ok in ["a", "eng-123", "x9", &"a".repeat(24)] {
        assert_eq!(check_name(ok), Ok(()), "{ok}");
    }
    for bad in [
        "",
        &"a".repeat(25),
        "Eng",
        "a_b",
        "a.b",
        "a b",
        "-a",
        "default",
        "con",
        "nul",
        "com1",
        "lpt9",
        "é",
        "a/b",
        "a\\b",
    ] {
        assert!(check_name(bad).is_err(), "{bad:?} was allowed");
    }
}

#[test]
fn core_names_are_sw_and_8_hex() {
    assert!(is_core_name("sw-0123abcd"));
    for bad in [
        "sw-0123abc",
        "sw-0123abcde",
        "sw-0123ABCD",
        "xx-0123abcd",
        "sw-0123abcg",
        "default",
    ] {
        assert!(!is_core_name(bad), "{bad}");
    }
}

#[test]
fn a_record_round_trips_and_a_bad_one_is_an_error() {
    let d = Dir(temp());
    let mut s = session("eng", "sw-0123abcd");
    s.mux_socket = Some("/tmp/mux.sock".into());
    s.mux_pid = Some(7);
    s.mux_session = Some("$3".into());
    s.ui_pane = Some("%4".into());
    s.ui_pid = Some(8);
    assert!(claim(&d.0, &s).unwrap());
    assert_eq!(read(&d.0, "eng").unwrap(), Some(s.clone()));
    assert_eq!(read(&d.0, "other").unwrap(), None);
    // A record naming another session, or a core that is not one of ours, is never read as absent.
    std::fs::write(
        path(&d.0, "x"),
        session("y", "sw-0123abcd").to_json().to_string(),
    )
    .unwrap();
    assert!(read(&d.0, "x").is_err());
    let mut bad = session("z", "sw-0123abcd").to_json();
    bad["core"] = "not-ours".into();
    std::fs::write(path(&d.0, "z"), bad.to_string()).unwrap();
    assert!(read(&d.0, "z").is_err());
    std::fs::write(path(&d.0, "w"), "{").unwrap();
    assert!(read(&d.0, "w").is_err());
}

#[test]
fn a_name_is_claimed_once() {
    let d = Dir(temp());
    assert!(claim(&d.0, &session("eng", "sw-00000001")).unwrap());
    assert!(!claim(&d.0, &session("eng", "sw-00000002")).unwrap());
    assert_eq!(
        read(&d.0, "eng").unwrap().unwrap().core.as_deref(),
        Some("sw-00000001")
    );
}

#[test]
fn of_two_racing_claims_exactly_one_wins() {
    let d = Dir(temp());
    let root = d.0.clone();
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let root = root.clone();
            std::thread::spawn(move || {
                claim(&root, &session("eng", &format!("sw-0000000{i}"))).unwrap()
            })
        })
        .collect();
    let won = threads
        .into_iter()
        .filter(|_| true)
        .map(|t| t.join().unwrap())
        .filter(|w| *w)
        .count();
    assert_eq!(won, 1);
}

#[test]
fn update_replaces_a_record() {
    let d = Dir(temp());
    let mut s = session("eng", "sw-00000001");
    claim(&d.0, &s).unwrap();
    s.ui_pane = Some("%9".into());
    update(&d.0, &s).unwrap();
    assert_eq!(read(&d.0, "eng").unwrap(), Some(s));
}

#[test]
fn list_reads_every_record_and_skips_claims_in_flight() {
    let d = Dir(temp());
    assert!(
        list(&d.0).unwrap().is_empty(),
        "no registry folder: nothing"
    );
    claim(&d.0, &session("b", "sw-00000002")).unwrap();
    claim(&d.0, &session("a", "sw-00000001")).unwrap();
    std::fs::write(dir(&d.0).join("c.json.0123.tmp"), "{").unwrap();
    std::fs::write(dir(&d.0).join("Bad.json"), "{").unwrap();
    let names: Vec<String> = list(&d.0).unwrap().into_iter().map(|s| s.name).collect();
    assert_eq!(names, ["a", "b"]);
    // One record that is not readable fails the list: a pick that skipped it could reuse its core.
    std::fs::write(path(&d.0, "c"), "{").unwrap();
    assert!(list(&d.0).is_err());
}

#[test]
fn a_core_pick_skips_registered_and_used_names() {
    let registered = [session("a", "sw-aaaaaaaa")];
    let candidates = || {
        ["aaaaaaaa1111", "bbbbbbbb2222", "cccccccc3333", "short"]
            .into_iter()
            .map(String::from)
    };
    assert_eq!(
        pick_core(&registered, candidates(), |_| true).as_deref(),
        Some("sw-bbbbbbbb")
    );
    // A core of that name already runs (or left its state folder): the next.
    assert_eq!(
        pick_core(&registered, candidates(), |c| c != "sw-bbbbbbbb").as_deref(),
        Some("sw-cccccccc")
    );
    assert_eq!(pick_core(&registered, candidates(), |_| false), None);
}

#[test]
fn the_registry_folder_is_private() {
    let d = Dir(temp());
    claim(&d.0, &session("eng", "sw-00000001")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir(&d.0)).unwrap().permissions().mode();
        assert_eq!(
            mode & 0o077,
            0,
            "the registry folder is open to others: {mode:o}"
        );
    }
}

#[test]
fn register_runs_under_the_registry_lock_and_claims_once() {
    let d = Dir(temp());
    let fakes = crate::testing::Fakes::default();
    let mut ctx = fakes.ctx();
    ctx.state_root = d.0.clone();
    let made = register(
        &ctx,
        "eng",
        5,
        |_| true,
        |core, _| {
            assert!(is_core_name(core));
            Ok("id-1".into())
        },
    )
    .unwrap();
    assert_eq!(made.core_id, "id-1");
    assert_eq!(read(&d.0, "eng").unwrap(), Some(made.clone()));
    assert_eq!(fakes.locks(), ["+sessions", "-sessions"]);
    // A registered name: refused before any start.
    let again = register(
        &ctx,
        "eng",
        6,
        |_| true,
        |_, _| panic!("started a core for a taken name"),
    );
    assert!(again.is_err());
    // A start that fails registers nothing.
    let failed = register(
        &ctx,
        "ops",
        7,
        |_| true,
        |_, _| Err("the core did not start".into()),
    );
    assert!(failed.is_err());
    assert_eq!(read(&d.0, "ops").unwrap(), None);
    // A bad name: refused before the lock.
    assert!(register(&ctx, "Bad", 8, |_| true, |_, _| unreachable!()).is_err());
    // The start sees what is registered (to refuse an id that is another session's).
    register(
        &ctx,
        "web",
        9,
        |_| true,
        |_, registered| {
            assert_eq!(
                registered
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>(),
                ["eng"]
            );
            Ok("id-2".into())
        },
    )
    .unwrap();
}
