//! Which hc core a pane mux-agent opens reaches.
//!
//! hc picks its core from the environment: `HC_SOCKET` when it is set, else the socket of `HC_SESSION`, else the
//! default core (hc 0.1.22: a socket wins over a session; an empty value reads as unset). Every hc call mux-agent makes
//! inherits the caller's environment, so a member runs on the caller's core; but a pane mux-agent opens gets the
//! multiplexer session's environment, which may name another core. A view's `hc attach <address>` and the side bar's
//! `watch` then asked that other core: the view attached to nothing, or to the other core's terminal at the same
//! address (`t1` names a terminal only on its own core), and the bar listed nothing. So every pane mux-agent opens is
//! given the caller's core (`pane_vars`), and a view records the core it attaches to (`view::descriptor`) so a pane
//! attached to another core is never taken for it.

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

    /// `NAME=value` for a multiplexer's `-e`: the socket, which wins over whatever the pane inherits, and the session
    /// when one is named. Never an empty value (whether rmux 0.10 on Windows passes one is not known).
    pub fn pane_vars(&self) -> Vec<String> {
        [("HC_SESSION", &self.session), ("HC_SOCKET", &self.socket)]
            .into_iter()
            .filter_map(|(k, v)| v.as_ref().map(|v| format!("{k}={v}")))
            .collect()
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
/// `subjectHcCore`): only one that names an absolute socket, which wins over whatever the pane inherits. Otherwise the
/// pane keeps the session's environment, as before: a session name may resolve to another core in the multiplexer
/// server's runtime folders, and a relative socket names a path in the folder hc runs in (home for mux-agent's calls,
/// the member's folder for a view).
pub fn for_view(record: &Value) -> Option<CoreKey> {
    record
        .get(crate::agents::team_state::SUBJECT_CORE)
        .and_then(CoreKey::from_json)
        .filter(|c| c.socket.as_deref().is_some_and(absolute))
}

/// Whether a presented record names a subject core that is present but not a core (a damaged `subjectHcCore`). Such a
/// record is no legacy record: its view must never be made or found as if it named none (`view::view_locked` refuses
/// it), since that view would attach whatever core the session's environment names.
pub fn damaged(record: &Value) -> bool {
    record
        .get(crate::agents::team_state::SUBJECT_CORE)
        .is_some_and(|v| CoreKey::from_json(v).is_none())
}

/// Whether a pane of a presented record may be adopted by its `hc attach <address>` command alone: only when its
/// subject's view is given no core because the subject names none, by session alone, or the default core (0.5.1's
/// rule, as for its view: see Limits in the wiki). A view that is given a core, and a subject core that is present but
/// damaged, never are: a pane attaching another core's terminal at the same address runs the same command.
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

    #[test]
    fn panes_get_the_socket_and_a_named_session_never_an_empty_value() {
        assert!(CoreKey::default().pane_vars().is_empty());
        assert_eq!(
            key(Some("a b"), Some("/s")).pane_vars(),
            ["HC_SESSION=a b", "HC_SOCKET=/s"]
        );
        assert_eq!(key(None, Some("/s")).pane_vars(), ["HC_SOCKET=/s"]);
    }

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
