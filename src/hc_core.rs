//! Which hc core a pane mux-agent opens reaches.
//!
//! hc picks its core from the environment: `HC_SOCKET` when it is set, else the socket of `HC_SESSION`, else the
//! default core (hc 0.1.22: a socket wins over a session; an empty value reads as unset). Every hc call mux-agent makes
//! inherits the caller's environment, so a member runs on the caller's core; but a pane mux-agent opens gets the
//! multiplexer session's environment, which may name another core. A view's `hc attach <address>` and the side bar's
//! `watch` then asked that other core: the view attached to nothing, or to the other core's terminal at the same
//! address (`t1` names a terminal only on its own core), and the bar listed nothing. So on Unix a member's view is given
//! its member's core in its own start command (`CoreKey::in_command`), never in its pane's environment, which rmux 0.10
//! passes on to every pane split from it; and a view records the core it attaches to (`view::descriptor`) so a pane
//! attached to another core is never taken for it. The side bar, and Windows views, keep 0.5.1's environment.

use serde_json::{Value, json};

use crate::ctx::{Ctx, Env};

/// A core as the environment names it: `HC_SESSION` and `HC_SOCKET`, an empty or unset one as none.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CoreKey {
    pub session: Option<String>,
    pub socket: Option<String>,
}

impl CoreKey {
    /// From the environment as hc reads it: on Unix only the exact upper-case names (`Env::get` also matches other
    /// cases, which hc never reads there); on Windows, where names ignore case, any case.
    pub fn of(env: &Env) -> CoreKey {
        let var = |k: &str| {
            let v = if cfg!(windows) {
                env.get(k)
            } else {
                env.iter().find(|(n, _)| *n == k).map(|(_, v)| v)
            };
            v.filter(|v| !v.is_empty()).map(str::to_owned)
        };
        CoreKey {
            session: var("HC_SESSION"),
            socket: var("HC_SOCKET"),
        }
    }

    /// `{"session": <text or null>, "socket": <text or null>}`.
    pub fn to_json(&self) -> Value {
        json!({"session": self.session, "socket": self.socket})
    }

    /// An object whose `session` and `socket` are each non-empty text or null. Anything else is no core.
    pub fn from_json(v: &Value) -> Option<CoreKey> {
        let o = v.as_object()?;
        let field = |k: &str| match o.get(k)? {
            Value::Null => Some(None),
            Value::String(s) if !s.is_empty() => Some(Some(s.clone())),
            _ => None,
        };
        Some(CoreKey {
            session: field("session")?,
            socket: field("socket")?,
        })
    }

    /// The program a Unix view's start command begins with when it is given a core (`in_command`).
    pub const ENV: &str = "/usr/bin/env";
}

/// Whether `value` renders unquoted in every multiplexer's start command (`[A-Za-z0-9_./:+-]`, not empty): only such a
/// core is given in a view's command (`CoreKey::in_command`); a view is given no other.
fn plain(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./:+-".contains(c))
}

impl CoreKey {
    /// The words a Unix view's start command begins with to give it this core (`/usr/bin/env [HC_SESSION=<v>]
    /// HC_SOCKET=<path>`), when every value renders unquoted; None otherwise (the view is then given no core). In the command, the core reaches that one `hc attach` alone: rmux 0.10 gives a split the
    /// environment of the pane it splits, so a core in a view's pane environment would reach every pane split from it.
    pub fn in_command(&self) -> Option<Vec<String>> {
        let socket = self.socket.as_deref().filter(|s| plain(s))?;
        if self.session.as_deref().is_some_and(|s| !plain(s)) {
            return None;
        }
        let mut words = vec![Self::ENV.to_string()];
        words.extend(self.session.as_ref().map(|s| format!("HC_SESSION={s}")));
        words.push(format!("HC_SOCKET={socket}"));
        Some(words)
    }

    /// The core a start command's leading words give (`in_command`'s form), and the words after them; None when the
    /// words do not begin that way.
    pub fn from_command(words: &[String]) -> Option<(CoreKey, &[String])> {
        let (first, mut rest) = words.split_first()?;
        if first != Self::ENV {
            return None;
        }
        let mut take = |name: &str| -> Option<String> {
            let v = rest.first()?.strip_prefix(&format!("{name}="))?;
            plain(v).then(|| {
                rest = &rest[1..];
                v.to_string()
            })
        };
        let session = take("HC_SESSION");
        let socket = take("HC_SOCKET")?;
        Some((
            CoreKey {
                session,
                socket: Some(socket),
            },
            rest,
        ))
    }
}

/// The core this process's hc calls reach.
pub fn caller(ctx: &Ctx) -> CoreKey {
    CoreKey::of(&ctx.env)
}

/// The core the subject generation runs on (`team_state::subject_gen`: the pending generation only while it is held):
/// `pending.hcCore` while held, else the record's `hcCore`, which `promote` sets from the active generation's
/// launch.json, as recorded (a damaged one too, so it never reads as absent). None for a generation an earlier build
/// launched, which records none.
pub fn of_subject(record: &Value, held: bool) -> Option<&Value> {
    if held {
        record.get("pending").and_then(|p| p.get("hcCore"))
    } else {
        record.get("hcCore")
    }
}

/// Whether a descriptor's recorded core (`field`) is exactly `want`: an absent field is no core (a view given none, or
/// an earlier build's), and a present field that is not a core never matches, so a damaged field never reads as absent.
pub fn descriptor_is(v: &Value, field: &str, want: Option<&CoreKey>) -> bool {
    match v.get(field) {
        None => want.is_none(),
        Some(c) => CoreKey::from_json(c).is_some_and(|c| Some(&c) == want),
    }
}

/// The core a view of a presented record is given (`team_state::presented` carries the subject's as
/// `subjectHcCore`): only on Unix, only one that names an absolute socket, which wins over whatever the pane inherits,
/// and only one whose values a view's start command can carry unquoted (`CoreKey::in_command`): the core reaches that
/// one `hc attach`, never the pane's environment, which rmux 0.10 passes on to every pane split from it. Otherwise the
/// view gets 0.5.1's pane environment: a session name may resolve to another core in the multiplexer server's runtime
/// folders, a relative socket names a path in the folder hc runs in (home for mux-agent's calls, the member's folder
/// for a view), and on Windows (no `env` prefix) a core could only go in the pane environment.
pub fn for_view(record: &Value) -> Option<CoreKey> {
    record
        .get(crate::agents::team_state::SUBJECT_CORE)
        .and_then(CoreKey::from_json)
        .filter(|c| c.socket.as_deref().is_some_and(absolute))
        .filter(|c| cfg!(unix) && c.in_command().is_some())
}

/// Whether a presented record names a subject core that is present but not a core (a damaged `subjectHcCore`). Such a
/// record is no legacy record: its view must never be made or found as if it named none (`view::view_locked` refuses
/// it), since that view would attach whatever core the session's environment names.
pub fn damaged(record: &Value) -> bool {
    record
        .get(crate::agents::team_state::SUBJECT_CORE)
        .is_some_and(|v| CoreKey::from_json(v).is_none())
}

/// The core an existing view of a presented record may have been given: the subject's, when it names an absolute
/// socket, whether or not a new view would be given it now (`for_view`). A view made before views were given their
/// core only in their command carried it in its pane environment, recorded in its descriptor; it stays that member's
/// view after an upgrade.
pub fn of_existing_view(record: &Value) -> Option<CoreKey> {
    record
        .get(crate::agents::team_state::SUBJECT_CORE)
        .and_then(CoreKey::from_json)
        .filter(|c| c.socket.as_deref().is_some_and(absolute))
}

/// Whether a pane of a presented record may be adopted by its `hc attach <address>` command alone: only when its
/// subject's view is given no core because the subject names none, by session alone, or the default core (0.5.1's
/// rule, as for its view: see "Limits" in the wiki's From Spawn to Pane). A view that is given a core, and a subject
/// core that is present but damaged, never are: a pane attaching another core's terminal at the same address runs the
/// same command.
pub fn adoptable_by_command(record: &Value) -> bool {
    match record.get(crate::agents::team_state::SUBJECT_CORE) {
        None => true,
        Some(v) => {
            CoreKey::from_json(v).is_some_and(|c| !c.socket.as_deref().is_some_and(absolute))
        }
    }
}

/// Whether `socket` is an absolute path on this OS: on Windows a named pipe (`\\.\pipe\...`) is one too; elsewhere a
/// leading `\\` is a relative name like any other.
fn absolute(socket: &str) -> bool {
    std::path::Path::new(socket).is_absolute() || (cfg!(windows) && socket.starts_with(r"\\"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An absolute socket path on this OS.
    /// Another absolute socket path on this OS.
    pub(crate) const OTHER: &str = if cfg!(windows) {
        r"\\.\pipe\a"
    } else {
        "/run/a.sock"
    };

    pub(crate) const ABSOLUTE: &str = if cfg!(windows) {
        r"\\.\pipe\b"
    } else {
        "/run/b.sock"
    };

    fn key(session: Option<&str>, socket: Option<&str>) -> CoreKey {
        CoreKey {
            session: session.map(str::to_owned),
            socket: socket.map(str::to_owned),
        }
    }

    #[test]
    fn an_empty_or_unset_variable_is_none() {
        for env in [
            Env::from_pairs::<&str, &str>([]),
            Env::from_pairs([("HC_SESSION", ""), ("HC_SOCKET", "")]),
        ] {
            assert_eq!(CoreKey::of(&env), CoreKey::default());
        }
        let env = Env::from_pairs([("HC_SESSION", "sw-1"), ("HC_SOCKET", "/s/h.sock")]);
        assert_eq!(CoreKey::of(&env), key(Some("sw-1"), Some("/s/h.sock")));
    }

    #[cfg(unix)]
    #[test]
    fn unix_reads_only_the_upper_case_names() {
        let env = Env::from_pairs([("hc_session", "a"), ("Hc_Socket", "/s")]);
        assert_eq!(CoreKey::of(&env), CoreKey::default());
    }

    #[cfg(windows)]
    #[test]
    fn windows_reads_any_case() {
        let env = Env::from_pairs([("hc_session", "a"), ("Hc_Socket", "/s")]);
        assert_eq!(CoreKey::of(&env), key(Some("a"), Some("/s")));
    }

    #[test]
    fn json_round_trips_and_refuses_anything_else() {
        for k in [
            CoreKey::default(),
            key(Some("a"), None),
            key(None, Some("/s")),
            key(Some("a"), Some("/s")),
        ] {
            assert_eq!(CoreKey::from_json(&k.to_json()), Some(k));
        }
        for bad in [
            json!(null),
            json!("a"),
            json!({"session": "a"}),
            json!({"session": "", "socket": null}),
            json!({"session": 1, "socket": null}),
        ] {
            assert_eq!(CoreKey::from_json(&bad), None, "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_core_named_by_its_socket_is_given_to_a_view() {
        let presented = |core: Value| json!({"subjectHcCore": core});
        assert_eq!(
            for_view(&presented(json!({"session": "b", "socket": ABSOLUTE}))),
            Some(key(Some("b"), Some(ABSOLUTE)))
        );
        assert_eq!(
            for_view(&presented(json!({"session": "b", "socket": null}))),
            None
        );
        assert_eq!(
            for_view(&presented(json!({"session": null, "socket": null}))),
            None
        );
        assert_eq!(for_view(&json!({})), None, "an earlier build's generation");
    }

    #[test]
    fn a_present_subject_core_that_is_not_a_core_is_damaged() {
        assert!(!damaged(&json!({})), "an earlier build's generation");
        assert!(!damaged(
            &json!({"subjectHcCore": {"session": "b", "socket": null}})
        ));
        for bad in [
            json!({"session": null, "socket": 42}),
            json!("b"),
            json!(null),
        ] {
            assert!(damaged(&json!({"subjectHcCore": bad})), "{bad}");
        }
    }

    #[test]
    fn the_subject_is_the_pending_generation_only_while_held() {
        let r = json!({"hcCore": {"session": null, "socket": "/a"},
            "pending": {"gen": 2, "hcCore": {"session": null, "socket": "/b"}}});
        let core = |v: Option<&Value>| v.and_then(CoreKey::from_json);
        assert_eq!(core(of_subject(&r, true)), Some(key(None, Some("/b"))));
        assert_eq!(
            core(of_subject(&r, false)),
            Some(key(None, Some("/a"))),
            "aborted, not yet cleared"
        );
        let legacy = json!({"pending": {"gen": 2, "hcCore": {"session": null, "socket": "/b"}}});
        assert_eq!(core(of_subject(&legacy, true)), Some(key(None, Some("/b"))));
        assert_eq!(
            of_subject(&legacy, false),
            None,
            "the legacy active generation"
        );
    }

    // A view is given a core only where its start command carries it (Unix, plain values): on Windows, and for a
    // value that needs quoting, it is given none, so no pane environment ever holds one.
    #[test]
    fn a_view_is_given_a_core_only_where_its_command_carries_it() {
        let presented =
            |socket: &str| json!({"subjectHcCore": {"session": null, "socket": socket}});
        assert_eq!(for_view(&presented(ABSOLUTE)).is_some(), cfg!(unix));
        assert_eq!(
            for_view(&presented("/Users/u/Application Support/h.sock")),
            None
        );
        assert_eq!(
            for_view(&json!({"subjectHcCore": {"session": "a b", "socket": ABSOLUTE}})),
            None
        );
    }

    #[test]
    fn a_core_in_a_command_round_trips_and_only_plain_values_go_there() {
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let k = key(Some("team-1"), Some("/tmp/mxit-1/h.sock"));
        let w = k.in_command().unwrap();
        assert_eq!(
            w,
            words(&[
                "/usr/bin/env",
                "HC_SESSION=team-1",
                "HC_SOCKET=/tmp/mxit-1/h.sock"
            ])
        );
        let mut full = w.clone();
        full.extend(words(&["/bin/hc", "attach", "t1"]));
        let (got, rest) = CoreKey::from_command(&full).unwrap();
        assert_eq!((got, rest), (k, &words(&["/bin/hc", "attach", "t1"])[..]));
        let socket_only = key(None, Some("/s.sock")).in_command().unwrap();
        assert_eq!(socket_only, words(&["/usr/bin/env", "HC_SOCKET=/s.sock"]));
        for bad in [
            key(None, Some("/Application Support/h.sock")),
            key(Some("a b"), Some("/s")),
            key(Some("a"), None),
        ] {
            assert_eq!(bad.in_command(), None, "{bad:?}");
        }
        for not in [
            words(&["/bin/hc", "attach", "t1"]),
            words(&["/usr/bin/env", "HC_SESSION=a", "/bin/hc"]),
            words(&["/usr/bin/env", "HC_SOCKET=", "/bin/hc"]),
            words(&["env", "HC_SOCKET=/s", "/bin/hc"]),
        ] {
            assert!(CoreKey::from_command(&not).is_none(), "{not:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_view_is_not_given_a_relative_socket() {
        let presented =
            |socket: &str| json!({"subjectHcCore": {"session": null, "socket": socket}});
        assert_eq!(for_view(&presented("private.sock")), None);
        assert!(for_view(&presented(ABSOLUTE)).is_some());
        #[cfg(unix)]
        assert_eq!(
            for_view(&presented(r"\\socket")),
            None,
            "a leading backslash pair names a relative path here"
        );
    }
}
