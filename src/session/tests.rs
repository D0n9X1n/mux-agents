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
            Ok(r#"{"core":{"id":"id-1"},"uptime_ms":5,"live":0,"finished":0}"#.into())
        },
    )
    .unwrap();
    assert_eq!(made.core_id, "id-1");
    assert_eq!(read(&d.0, "eng").unwrap(), Some(made.clone()));
    // The registry lock is this registry's: keyed by its state root, so two state roots never share one.
    let key = registry_lock(&d.0);
    assert_eq!(key, format!("sessions|{}", d.0.display()));
    assert_eq!(fakes.locks(), [format!("+{key}"), format!("-{key}")]);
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
            Ok(r#"{"core":{"id":"id-2"},"uptime_ms":5,"live":0,"finished":0}"#.into())
        },
    )
    .unwrap();
}

// A named session always has its own core and never a recorded socket; `default` never has a core.
#[test]
fn a_record_names_its_core_by_what_it_is() {
    let mut named = session("eng", "sw-0123abcd").to_json();
    named["core"] = Value::Null;
    assert_eq!(
        Session::from_json(&named),
        None,
        "a named session with no core"
    );
    let mut with_socket = session("eng", "sw-0123abcd").to_json();
    with_socket["hcSocket"] = "/x/h.sock".into();
    assert_eq!(
        Session::from_json(&with_socket),
        None,
        "a named session with a socket"
    );
    let mut default = session("default", "sw-0123abcd").to_json();
    assert_eq!(Session::from_json(&default), None, "default with a core");
    default["core"] = Value::Null;
    assert!(Session::from_json(&default).is_some());
}

// Every registry read and write checks the folder is private and the name is a session's: never a link, never a
// name that leaves the folder.
#[cfg(unix)]
#[test]
fn every_registry_access_checks_its_folder_and_name() {
    let d = Dir(temp());
    claim(&d.0, &session("eng", "sw-00000001")).unwrap();
    assert!(read(&d.0, "../x").is_err(), "a name that leaves the folder");
    assert!(update(&d.0, &session("../x", "sw-00000001")).is_err());
    // A sessions folder that is a link to one elsewhere: refused on read, list and update.
    let other = Dir(temp());
    let elsewhere = other.0.join("real");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::remove_dir_all(dir(&d.0)).unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir(&d.0)).unwrap();
    assert!(read(&d.0, "eng").is_err(), "read through a link");
    assert!(list(&d.0).is_err(), "list through a link");
    assert!(
        update(&d.0, &session("eng", "sw-00000001")).is_err(),
        "update through a link"
    );
}

// The core `start` reports must still be fresh under the lock: an id another session has is refused there.
#[test]
fn register_refuses_a_core_id_another_session_has() {
    let d = Dir(temp());
    let fakes = crate::testing::Fakes::default();
    let mut ctx = fakes.ctx();
    ctx.state_root = d.0.clone();
    register(
        &ctx,
        "eng",
        1,
        |_| true,
        |_, _| Ok(r#"{"core":{"id":"id-1"},"uptime_ms":5,"live":0,"finished":0}"#.into()),
    )
    .unwrap();
    let again = register(
        &ctx,
        "ops",
        2,
        |_| true,
        |_, _| Ok(r#"{"core":{"id":"id-1"},"uptime_ms":5,"live":0,"finished":0}"#.into()),
    );
    assert!(again.is_err(), "a second record for one core");
    let stale = register(
        &ctx,
        "web",
        3,
        |_| true,
        |_, _| Ok(r#"{"core":{"id":"id-9"},"uptime_ms":60000,"live":0,"finished":0}"#.into()),
    );
    assert!(stale.is_err(), "a core that was already running");
    assert_eq!(read(&d.0, "ops").unwrap(), None);
}

// A record read would refuse is never written: claim and update check it with read's own rules, and refuse it with
// read's error, before anything reaches the folder.
#[test]
fn claim_and_update_write_only_what_read_accepts() {
    let d = Dir(temp());
    let mut no_core = session("eng", "sw-0123abcd");
    no_core.core = None;
    let refused = claim(&d.0, &no_core).unwrap_err();
    assert_eq!(refused, unreadable("eng"));
    assert!(
        !path(&d.0, "eng").exists(),
        "claim wrote a record read refuses"
    );
    let mut default = session("default", "sw-0123abcd");
    assert!(claim(&d.0, &default).is_err(), "default with a core");
    default.core = None;
    default.hc_socket = Some("/x/h.sock".into());
    assert!(claim(&d.0, &default).unwrap());
    // update: the same rules, and the record on disk is left as it was.
    let good = session("eng", "sw-0123abcd");
    assert!(claim(&d.0, &good).unwrap());
    let mut with_socket = good.clone();
    with_socket.hc_socket = Some("/x/h.sock".into());
    assert_eq!(update(&d.0, &with_socket).unwrap_err(), unreadable("eng"));
    assert_eq!(update(&d.0, &no_core).unwrap_err(), unreadable("eng"));
    let mut bad_core = good.clone();
    bad_core.core = Some("not-ours".into());
    assert!(update(&d.0, &bad_core).is_err());
    assert_eq!(read(&d.0, "eng").unwrap(), Some(good));
}

// update replaces only the record of a session already registered under that name; a name never claimed is
// refused and no record is made for it.
#[test]
fn update_replaces_only_a_registered_record() {
    let d = Dir(temp());
    assert!(claim(&d.0, &session("eng", "sw-00000001")).unwrap());
    let refused = update(&d.0, &session("ops", "sw-00000002"));
    assert!(refused.is_err(), "updated a session never claimed");
    assert!(!path(&d.0, "ops").exists(), "update made a record");
    assert_eq!(read(&d.0, "ops").unwrap(), None);
}

// A record is never written past the 1 MiB the state reader takes (`fs::STATE_MAX`): a claim or an update over it is
// refused, and nothing on disk changes.
#[test]
fn a_record_over_the_readers_cap_is_never_written() {
    let d = Dir(temp());
    let mut big = session("eng", "sw-0123abcd");
    big.mux_socket = Some("s".repeat(crate::state::fs::STATE_MAX as usize));
    assert!(claim(&d.0, &big).is_err(), "claimed a record read refuses");
    assert!(
        !path(&d.0, "eng").exists(),
        "claim wrote an oversized record"
    );
    let good = session("eng", "sw-0123abcd");
    assert!(claim(&d.0, &good).unwrap());
    assert!(update(&d.0, &big).is_err(), "updated past the cap");
    assert_eq!(read(&d.0, "eng").unwrap(), Some(good));
}

// A record is read only as a regular file, never through a link, never by opening a FIFO: a dangling link or a FIFO
// at `sessions/<name>.json` is unreadable (an error, never absent) to read and to list, and neither hangs. Bounded:
// the reads run on a thread with a 5 s limit, so an opened FIFO fails the test instead of hanging it.
#[cfg(unix)]
#[test]
fn a_dangling_link_or_a_fifo_record_is_refused_never_absent() {
    let d = Dir(temp());
    claim(&d.0, &session("ops", "sw-00000001")).unwrap();
    for kind in ["link", "fifo"] {
        let at = path(&d.0, "eng");
        let _ = std::fs::remove_file(&at);
        if kind == "link" {
            std::os::unix::fs::symlink(dir(&d.0).join("gone.json"), &at).unwrap();
        } else {
            crate::testing::fifo(&at);
        }
        let root = d.0.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send((read(&root, "eng").is_err(), list(&root).is_err()));
        });
        let (read_refused, list_refused) = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("{kind}: a registry read blocked"));
        assert!(read_refused, "{kind}: read took it as absent");
        assert!(list_refused, "{kind}: list skipped it");
    }
}

// The claimed name is on disk when claim returns: after the final name is linked, the registry folder and every
// folder above it are flushed, from the registry folder up.
#[test]
fn a_claim_flushes_the_registry_folder() {
    let d = Dir(temp());
    let (made, syncs) =
        crate::state::fs::record_syncs(|| claim(&d.0, &session("eng", "sw-00000001")));
    assert!(made.unwrap());
    assert_eq!(
        syncs,
        flush_chain(&dir(&d.0)),
        "the folders were not flushed"
    );
    assert_eq!(syncs[0], dir(&d.0), "the registry folder first");
    // A name already taken links nothing, so it flushes nothing.
    let (made, syncs) =
        crate::state::fs::record_syncs(|| claim(&d.0, &session("eng", "sw-00000002")));
    assert!(!made.unwrap());
    assert!(syncs.is_empty(), "{syncs:?}");
}

// A first claim that makes the state root and its parents flushes each of them into its parent; a failed flush
// removes nothing (another process may have made a folder meanwhile), and the next claim flushes the chain again.
#[test]
fn a_first_claim_flushes_every_folder_it_made_up_to_one_that_existed() {
    let d = Dir(temp());
    let root = d.0.join("fresh").join("state");
    let (made, syncs) =
        crate::state::fs::record_syncs(|| claim(&root, &session("eng", "sw-00000001")));
    assert!(made.unwrap());
    for folder in [dir(&root), root.clone(), d.0.join("fresh"), d.0.clone()] {
        assert!(
            syncs.contains(&folder),
            "{} not flushed: {syncs:?}",
            folder.display()
        );
    }

    let e = Dir(temp());
    let root = e.0.join("fresh").join("state");
    crate::state::fs::fail_sync_dir(Some(&e.0));
    let failed = claim(&root, &session("eng", "sw-00000001"));
    crate::state::fs::fail_sync_dir(None);
    assert!(
        failed.is_err(),
        "a claim whose folder flush failed returned"
    );
    // The folders stay: removing them could remove one another process made meanwhile.
    assert!(e.0.join("fresh").exists(), "a failed flush removed folders");
    // The record was linked before the failing flush; a retry of the same name finds it taken. The chain is
    // flushed again by the next claim that links, so a second name proves it.
    let (made, syncs) =
        crate::state::fs::record_syncs(|| claim(&root, &session("ops", "sw-00000002")));
    assert!(made.unwrap());
    assert!(
        syncs.contains(&e.0),
        "the next claim did not flush the chain: {syncs:?}"
    );
}

// A relative state root (Windows MUX_AGENTS_STATE may be one; Unix refuses it before this) has an empty parent at
// its top: the chain is taken from the absolute path, so no empty path is ever flushed and the folder holding the
// root is.
#[test]
fn the_chain_to_flush_never_holds_an_empty_path() {
    let cwd = std::env::current_dir().unwrap();
    let chain = flush_chain(Path::new("fresh/state/sessions"));
    assert!(chain.iter().all(|p| p.is_absolute()), "{chain:?}");
    assert!(
        chain.contains(&cwd),
        "the folder holding the root: {chain:?}"
    );
    assert_eq!(chain[0], cwd.join("fresh/state/sessions"));
}

#[cfg(windows)]
#[test]
fn a_first_claim_under_a_relative_root_registers_and_flushes_the_folder_holding_it() {
    let d = Dir(temp());
    let prior = std::env::current_dir().unwrap();
    std::env::set_current_dir(&d.0).unwrap();
    let (made, syncs) = crate::state::fs::record_syncs(|| {
        claim(Path::new("state"), &session("eng", "sw-00000001"))
    });
    std::env::set_current_dir(prior).unwrap();
    assert!(made.unwrap(), "a relative root could not register");
    assert!(
        syncs.iter().any(|p| p == &d.0),
        "the folder holding the root: {syncs:?}"
    );
    assert!(!syncs.iter().any(|p| p.as_os_str().is_empty()), "{syncs:?}");
}

// A session records the folder it was made for: a canonical absolute path, kept exactly (a space included). A relative
// or non-canonical folder (`.`, `..`, a doubled or trailing separator) is never written and never read back.
#[cfg(unix)]
#[test]
fn a_session_records_its_canonical_folder() {
    let d = Dir(temp());
    let mut s = session("eng", "sw-0123abcd");
    s.folder = Some(PathBuf::from("/w/web app"));
    assert_eq!(s.to_json()["folder"], "/w/web app");
    assert!(claim(&d.0, &s).unwrap());
    assert_eq!(read(&d.0, "eng").unwrap(), Some(s.clone()));
    // No folder: none recorded, as before.
    let bare = session("ops", "sw-89abcdef");
    assert!(claim(&d.0, &bare).unwrap());
    assert_eq!(read(&d.0, "ops").unwrap().unwrap().folder, None);
    for bad in ["w/x", "", "/w/./x", "/w/../x", "/w//x", "/w/x/", "./x"] {
        let mut b = session("bad", "sw-0123abcd");
        b.folder = Some(PathBuf::from(bad));
        assert_eq!(claim(&d.0, &b).unwrap_err(), unreadable("bad"), "{bad:?}");
        assert!(!path(&d.0, "bad").exists(), "{bad:?} was written");
        let mut v = session("bad", "sw-0123abcd").to_json();
        v["folder"] = bad.into();
        std::fs::write(path(&d.0, "bad"), v.to_string()).unwrap();
        assert!(read(&d.0, "bad").is_err(), "{bad:?} was read");
        std::fs::remove_file(path(&d.0, "bad")).unwrap();
    }
    let mut v = session("num", "sw-0123abcd").to_json();
    v["folder"] = 3.into();
    std::fs::write(path(&d.0, "num"), v.to_string()).unwrap();
    assert!(read(&d.0, "num").is_err());
}

#[cfg(windows)]
#[test]
fn a_session_records_its_canonical_windows_folder() {
    let mut s = session("eng", "sw-0123abcd");
    s.folder = Some(PathBuf::from(r"C:\w\web app"));
    assert_eq!(Session::from_json(&s.to_json()), Some(s.clone()));
    for bad in [r"w\x", r"C:\w\..\x", r"C:\w\.\x", "C:x"] {
        s.folder = Some(PathBuf::from(bad));
        assert_eq!(Session::from_json(&s.to_json()), None, "{bad:?}");
    }
}

// `open` registers a workspace with its folder in the same claim: a crash after the claim never leaves a workspace that
// `open` with no name cannot find again. A folder that is not canonical is refused before any core starts.
#[cfg(unix)]
#[test]
fn register_records_the_folder_in_its_claim() {
    let d = Dir(temp());
    let fakes = crate::testing::Fakes::default();
    let mut ctx = fakes.ctx();
    ctx.state_root = d.0.clone();
    let folder = PathBuf::from("/w/web app");
    let made = register_for(
        &ctx,
        "web",
        Some(&folder),
        5,
        |_| true,
        |_, _| Ok(r#"{"core":{"id":"id-9"},"uptime_ms":5,"live":0,"finished":0}"#.into()),
    )
    .unwrap();
    assert_eq!(made.folder.as_deref(), Some(folder.as_path()));
    assert_eq!(read(&d.0, "web").unwrap().unwrap().folder, Some(folder));
    let refused = register_for(
        &ctx,
        "rel",
        Some(Path::new("w/x")),
        6,
        |_| true,
        |_, _| panic!("started a core for a folder that is not canonical"),
    );
    assert!(refused.is_err());
    assert_eq!(read(&d.0, "rel").unwrap(), None);
}
