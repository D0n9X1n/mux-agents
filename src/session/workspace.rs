//! The workspace of a folder (R10, slice 3a): `mux-agent open` with no name opens the session recorded for the
//! current folder, or makes one named after it. The name comes from the folder's last part by the session name
//! rules; a name another folder holds gets the first free `-2`, `-3`, …; an explicit name is opened as it is, with a
//! notice when it is recorded for another folder. Pure: the caller reads the registry and canonicalizes the folder.

use std::path::Path;

use crate::session::{DEFAULT, check_name};

/// The longest session name (`check_name`).
pub const MAX: usize = 24;

/// The name a folder's workspace takes when nothing is recorded for it: its last part lowercased, every run of
/// anything outside `a-z0-9` one `-`, no `-` at either end, at most `MAX` characters. A part that leaves nothing,
/// or a name the rules refuse (`default`, a Windows device name), becomes `ws`.
pub fn stem(folder: &Path) -> String {
    let last = folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut out = String::new();
    let mut dash = false;
    for c in last.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(c);
        } else {
            dash = true;
        }
    }
    out.truncate(MAX);
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() || check_name(&out).is_err() {
        return "ws".into();
    }
    out
}

/// The first of `stem`, `stem-2`, `stem-3`, … that `taken` does not hold, trimming the stem so it stays within
/// `MAX`. `taken` says whether a name is registered (to any folder).
pub fn pick(stem: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(stem) {
        return stem.to_string();
    }
    for n in 2u32.. {
        let suffix = format!("-{n}");
        let room = MAX - suffix.len();
        let base = stem[..stem.len().min(room)].trim_end_matches('-');
        let name = format!("{base}{suffix}");
        if check_name(&name).is_ok() && !taken(&name) {
            return name;
        }
    }
    unreachable!("a free suffix exists")
}

/// One registered workspace, as `for_folder` needs it: its name and the folder it records (None: none recorded).
pub struct Known<'a> {
    pub name: &'a str,
    pub folder: Option<&'a Path>,
}

/// The registered workspace whose recorded folder is exactly `folder` (both canonical), never `default`.
pub fn for_folder<'a>(folder: &Path, known: &[Known<'a>]) -> Option<&'a str> {
    known
        .iter()
        .find(|k| k.name != DEFAULT && k.folder == Some(folder))
        .map(|k| k.name)
}

/// What `open` does for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Open this registered session.
    Open(String),
    /// Open this registered session, recorded for another folder: say so in one line.
    OpenElsewhere(String, String),
    /// Make this session for the folder.
    Make(String),
}

/// The plan for `open [<name>]` in `folder`: an explicit name is that session (made for the folder when it is not
/// registered); no name is the folder's own workspace, or a new one named after the folder.
pub fn plan(name: Option<&str>, folder: &Path, known: &[Known<'_>]) -> Result<Plan, &'static str> {
    match name {
        Some(n) => {
            check_name(n)?;
            match known.iter().find(|k| k.name == n) {
                Some(k) => match k.folder {
                    Some(f) if f != folder => Ok(Plan::OpenElsewhere(
                        n.into(),
                        f.to_string_lossy().into_owned(),
                    )),
                    _ => Ok(Plan::Open(n.into())),
                },
                None => Ok(Plan::Make(n.into())),
            }
        }
        None => match for_folder(folder, known) {
            Some(n) => Ok(Plan::Open(n.into())),
            None => Ok(Plan::Make(pick(&stem(folder), |c| {
                c == DEFAULT || known.iter().any(|k| k.name == c)
            }))),
        },
    }
}

/// The notice `open` prints for `OpenElsewhere`.
pub fn elsewhere(name: &str, folder: &str) -> String {
    format!("session {name} is recorded for {}", printable(folder))
}

/// `text` with every control character written as its escape (`\\n`, `\\u{1b}`): a newline never starts a line, an
/// escape sequence never reaches the terminal.
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_debug().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// The state of one workspace in `open -List`: its multiplexer session up or down, or its recorded folder gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Up,
    Down,
    /// The recorded folder no longer exists. `open` still reattaches its session, and `c` refuses with
    /// `MISSING`.
    Missing,
}

/// What `c` (and anything else that starts in the workspace's folder) refuses with when the folder is gone.
pub const MISSING: &str = "the workspace folder is missing";

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Up => "up",
            State::Down => "down",
            State::Missing => "missing",
        }
    }
}

/// One workspace's state: `missing` when it records a folder that is not there (whatever its session), else up or
/// down by its multiplexer session.
pub fn state(folder_exists: Option<bool>, session_up: bool) -> State {
    match (folder_exists, session_up) {
        (Some(false), _) => State::Missing,
        (_, true) => State::Up,
        (_, false) => State::Down,
    }
}

/// One `-List` row as JSON: name, folder (null when none is recorded), core and state.
pub fn row(
    name: &str,
    folder: Option<&Path>,
    core: Option<&str>,
    state: State,
) -> serde_json::Value {
    serde_json::json!({
        "name": name,
        "folder": folder.map(|f| f.to_string_lossy().into_owned()),
        "core": core,
        "state": state.word(),
    })
}

/// The `-List` text: one line per workspace, `<name>  <state>  <folder>`, names padded to the longest; `(no folder)`
/// when none is recorded. Sorted by name.
pub fn text(rows: &[serde_json::Value]) -> String {
    let mut rows: Vec<&serde_json::Value> = rows.iter().collect();
    rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let width = rows
        .iter()
        .filter_map(|r| r["name"].as_str())
        .map(str::len)
        .max()
        .unwrap_or(0);
    rows.iter()
        .map(|r| {
            format!(
                "{:width$}  {:7}  {}",
                printable(r["name"].as_str().unwrap_or("")),
                printable(r["state"].as_str().unwrap_or("")),
                printable(r["folder"].as_str().unwrap_or("(no folder)")),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_folder_names_its_workspace_by_the_session_rules() {
        let s = |p: &str| stem(Path::new(p));
        assert_eq!(s("/Users/u/code/My App"), "my-app");
        assert_eq!(s("/w/api_v2"), "api-v2");
        assert_eq!(s("/w/--x--"), "x");
        assert_eq!(s("/w/Ünïcode Dir"), "n-code-dir");
        assert_eq!(
            s("/w/a-very-long-folder-name-that-goes-on"),
            "a-very-long-folder-name"
        );
        assert!(s("/w/a-very-long-folder-name-x-y").len() <= MAX);
        assert_eq!(s("/"), "ws", "nothing left");
        assert_eq!(s("/w/..."), "ws");
        assert_eq!(s("/w/default"), "ws", "default is the user's own core");
        assert_eq!(s("/w/CON"), "ws", "a Windows device name");
        assert_eq!(s("/w/nul"), "ws");
        for p in [
            "/w/My App",
            "/w/x",
            "/",
            "/w/a-very-long-folder-name-that-goes-on",
        ] {
            assert_eq!(check_name(&s(p)), Ok(()), "{p}");
        }
    }

    #[test]
    fn a_taken_name_gets_the_first_free_suffix_within_the_limit() {
        let taken = |set: &'static [&'static str]| move |c: &str| set.contains(&c);
        assert_eq!(pick("api", taken(&[])), "api");
        assert_eq!(pick("api", taken(&["api"])), "api-2");
        assert_eq!(pick("api", taken(&["api", "api-2", "api-3"])), "api-4");
        let long = "a".repeat(MAX);
        let got = pick(&long, taken(&["aaaaaaaaaaaaaaaaaaaaaaaa"]));
        assert_eq!(got, format!("{}-2", "a".repeat(MAX - 2)));
        assert!(got.len() <= MAX);
        // A stem trimmed to a trailing dash never ends in "--2".
        let dashy = "abcdefghijklmnopqrstuv-w";
        let got = pick(dashy, |c| c == dashy);
        assert!(!got.contains("--"), "{got}");
        assert_eq!(check_name(&got), Ok(()));
    }

    fn known<'a>(rows: &'a [(&'a str, Option<&'a Path>)]) -> Vec<Known<'a>> {
        rows.iter()
            .map(|(n, f)| Known {
                name: n,
                folder: *f,
            })
            .collect()
    }

    #[test]
    fn a_folder_reopens_only_its_own_workspace() {
        let a = PathBuf::from("/w/a");
        let ab = PathBuf::from("/w/a/b");
        let a2 = PathBuf::from("/w/a2");
        let rows = [
            ("a", Some(a.as_path())),
            ("a-2", Some(a2.as_path())),
            ("default", Some(ab.as_path())),
        ];
        let k = known(&rows);
        assert_eq!(for_folder(&a, &k), Some("a"));
        assert_eq!(for_folder(&a2, &k), Some("a-2"));
        assert_eq!(for_folder(&ab, &k), None, "never default; never a parent's");
        assert_eq!(for_folder(Path::new("/w"), &k), None);
    }

    #[test]
    fn two_folders_two_workspaces_and_the_same_folder_the_same_one() {
        let a = PathBuf::from("/x/app");
        let b = PathBuf::from("/y/app");
        // Nothing yet: the first folder makes `app`.
        assert_eq!(plan(None, &a, &[]), Ok(Plan::Make("app".into())));
        // `app` is a's: b makes `app-2`; a again opens `app`.
        let rows = [("app", Some(a.as_path()))];
        assert_eq!(
            plan(None, &b, &known(&rows)),
            Ok(Plan::Make("app-2".into()))
        );
        assert_eq!(plan(None, &a, &known(&rows)), Ok(Plan::Open("app".into())));
    }

    #[test]
    fn an_explicit_name_opens_as_it_is_and_says_where_it_is_recorded() {
        let a = PathBuf::from("/x/app");
        let b = PathBuf::from("/y/other");
        let rows = [("app", Some(a.as_path())), ("bare", None)];
        let k = known(&rows);
        assert_eq!(plan(Some("app"), &a, &k), Ok(Plan::Open("app".into())));
        assert_eq!(
            plan(Some("app"), &b, &k),
            Ok(Plan::OpenElsewhere("app".into(), "/x/app".into()))
        );
        assert_eq!(
            elsewhere("app", "/x/app"),
            "session app is recorded for /x/app"
        );
        assert_eq!(
            plan(Some("bare"), &b, &k),
            Ok(Plan::Open("bare".into())),
            "no folder recorded"
        );
        assert_eq!(plan(Some("new"), &b, &k), Ok(Plan::Make("new".into())));
        assert!(plan(Some("default"), &b, &k).is_err());
        assert!(plan(Some("Bad Name"), &b, &k).is_err());
    }

    #[test]
    fn a_derived_name_never_takes_default() {
        // `ws` is the fallback; when taken it is suffixed like any other.
        let rows = [("ws", Some(Path::new("/elsewhere")))];
        assert_eq!(
            plan(None, Path::new("/"), &known(&rows)),
            Ok(Plan::Make("ws-2".into()))
        );
    }
    #[test]
    fn a_missing_folder_is_missing_whatever_its_session() {
        assert_eq!(state(Some(false), true), State::Missing);
        assert_eq!(state(Some(false), false), State::Missing);
        assert_eq!(state(Some(true), true), State::Up);
        assert_eq!(state(None, false), State::Down, "no folder recorded");
        assert_eq!(MISSING, "the workspace folder is missing");
    }

    // A folder is printed with every control byte escaped: a newline never fakes a row, an escape never reaches the
    // terminal; JSON keeps it as it is.
    #[test]
    fn text_output_escapes_control_bytes() {
        let rows = vec![row(
            "web",
            Some(Path::new("/w/a\nb  up  /x\u{1b}[31m")),
            Some("sw-0"),
            State::Up,
        )];
        let t = text(&rows);
        assert_eq!(t.lines().count(), 1, "{t:?}");
        assert!(!t.contains('\u{1b}'), "{t:?}");
        assert!(t.contains("\\n") && t.contains("\\u{1b}"), "{t:?}");
        assert_eq!(rows[0]["folder"], "/w/a\nb  up  /x\u{1b}[31m");
        let n = elsewhere("web", "/w/a\nb");
        assert_eq!(n.lines().count(), 1, "{n:?}");
    }

    #[test]
    fn the_list_shows_every_workspace_and_its_folder_as_text_and_json() {
        let rows = vec![
            row(
                "web",
                Some(Path::new("/w/web app")),
                Some("sw-0123abcd"),
                State::Up,
            ),
            row("api", None, Some("sw-89abcdef"), State::Down),
            row(
                "old",
                Some(Path::new("/gone")),
                Some("sw-00000000"),
                State::Missing,
            ),
        ];
        assert_eq!(rows[0]["folder"], "/w/web app", "a space kept exactly");
        assert!(rows[1]["folder"].is_null());
        assert_eq!(rows[2]["state"], "missing");
        assert_eq!(
            text(&rows),
            "api  down     (no folder)\nold  missing  /gone\nweb  up       /w/web app"
        );
        assert_eq!(text(&[]), "");
    }
}
