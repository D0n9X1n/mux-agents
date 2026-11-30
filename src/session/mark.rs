//! `mux-agent mark <nonce> <spec file>` (spec B decision 3, the plan's R3): the program of every pane the board
//! starts. It reads its spec, checks the spec is the one its token names and that the pane it runs in is the one the
//! spec was written for, then becomes the spec's program. This module holds the spec and its checks; nothing here
//! starts a process.

use std::path::Path;

use serde_json::{Value, json};

use crate::session::quote;

/// What a pane the board starts runs: its program and arguments, and the pane it was written for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub nonce: String,
    /// The multiplexer pane id (`%3`): `mark` runs the program only in this pane.
    pub pane: String,
    pub argv: Vec<String>,
}

impl Spec {
    pub fn to_json(&self) -> Value {
        json!({"nonce": self.nonce, "pane": self.pane, "argv": self.argv})
    }

    pub fn from_json(v: &Value) -> Option<Spec> {
        let argv: Vec<String> = v["argv"]
            .as_array()?
            .iter()
            .map(|a| a.as_str().map(String::from))
            .collect::<Option<_>>()?;
        Some(Spec {
            nonce: v["nonce"].as_str()?.to_string(),
            pane: v["pane"].as_str()?.to_string(),
            argv,
        })
    }
}

/// Why `mark` refuses to run: the spec is not the one its token names (its path or its own token), or this is not the
/// pane it was written for (`TMUX_PANE`), or it has no program. None: run `spec.argv`.
pub fn refusal(
    nonce: &str,
    path: &Path,
    spec: Option<&Spec>,
    pane: Option<&str>,
) -> Option<&'static str> {
    if !quote::is_nonce(nonce) {
        return Some("the pane token is not one");
    }
    let named = path.file_name().and_then(|n| n.to_str()) == Some(&format!("{nonce}.json"));
    if !named
        || path
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            != Some("specs")
    {
        return Some("the spec file is not the token's");
    }
    let Some(spec) = spec else {
        return Some("the spec file is not readable");
    };
    if spec.nonce != nonce {
        return Some("the spec names another token");
    }
    if pane != Some(spec.pane.as_str()) {
        return Some("this is not the pane the spec was written for");
    }
    if spec.argv.is_empty() {
        return Some("the spec has no program");
    }
    None
}

/// `mark <nonce> <spec>`: the spec read, checked, and run in place of this process by `exec` (which returns only
/// on failure). `None` for anything else; otherwise the exit code of a refusal or a failed exec, with what to say.
pub fn main_with(
    args: &[String],
    pane: Option<&str>,
    exec: impl FnOnce(&[String]) -> std::io::Error,
) -> Option<(i32, String)> {
    let [verb, nonce, path] = args else {
        return None;
    };
    if verb != "mark" {
        return None;
    }
    let path = Path::new(path);
    let spec = crate::state::fs::read_json(path)
        .ok()
        .flatten()
        .and_then(|v| Spec::from_json(&v));
    if let Some(why) = refusal(nonce, path, spec.as_ref(), pane) {
        return Some((2, format!("mux-agent mark: {why}")));
    }
    let spec = spec.expect("checked");
    let error = exec(&spec.argv);
    Some((
        127,
        format!("mux-agent mark: {} did not start: {error}", spec.argv[0]),
    ))
}

/// The process entry: `mark <nonce> <spec>` in this pane (`TMUX_PANE`, which tmux and rmux both set), its program
/// found on PATH when it names no folder, then run in place of this process. `None` for anything else.
#[cfg(unix)]
pub fn main(args: &[String]) -> Option<i32> {
    let pane = std::env::var("TMUX_PANE").ok();
    let (code, why) = main_with(args, pane.as_deref(), |argv| {
        let program = Path::new(&argv[0]);
        let found = if program.components().count() > 1 {
            Some(program.to_path_buf())
        } else {
            std::env::var("PATH")
                .ok()
                .and_then(|p| crate::mux::find_on_path(&argv[0], &p))
        };
        match found {
            Some(path) => crate::spawn::replace(&path, &argv[1..]),
            None => std::io::Error::new(std::io::ErrorKind::NotFound, "not on PATH"),
        }
    })?;
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{why}");
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn spec(nonce: &str) -> Spec {
        Spec {
            nonce: nonce.into(),
            pane: "%3".into(),
            argv: vec!["hc".into(), "attach".into(), "t1".into()],
        }
    }

    #[test]
    fn a_spec_round_trips() {
        let s = spec("swn-0");
        assert_eq!(Spec::from_json(&s.to_json()), Some(s));
        assert_eq!(
            Spec::from_json(&json!({"nonce": "n", "pane": "%1", "argv": [1]})),
            None
        );
        assert_eq!(Spec::from_json(&json!({"nonce": "n", "argv": []})), None);
    }

    #[test]
    fn mark_runs_only_its_own_spec_in_its_own_pane() {
        let n = format!("swn-{}", "b".repeat(32));
        let path = PathBuf::from("/s/specs").join(format!("{n}.json"));
        let s = spec(&n);
        assert_eq!(refusal(&n, &path, Some(&s), Some("%3")), None);
        assert_eq!(
            refusal("swn-x", &path, Some(&s), Some("%3")),
            Some("the pane token is not one")
        );
        let other = PathBuf::from("/s/specs/other.json");
        assert_eq!(
            refusal(&n, &other, Some(&s), Some("%3")),
            Some("the spec file is not the token's")
        );
        let outside = PathBuf::from("/s/elsewhere").join(format!("{n}.json"));
        assert_eq!(
            refusal(&n, &outside, Some(&s), Some("%3")),
            Some("the spec file is not the token's")
        );
        assert_eq!(
            refusal(&n, &path, None, Some("%3")),
            Some("the spec file is not readable")
        );
        let mut wrong = s.clone();
        wrong.nonce = format!("swn-{}", "c".repeat(32));
        assert_eq!(
            refusal(&n, &path, Some(&wrong), Some("%3")),
            Some("the spec names another token")
        );
        assert_eq!(
            refusal(&n, &path, Some(&s), Some("%4")),
            Some("this is not the pane the spec was written for")
        );
        assert_eq!(
            refusal(&n, &path, Some(&s), None),
            Some("this is not the pane the spec was written for")
        );
        let mut empty = s.clone();
        empty.argv.clear();
        assert_eq!(
            refusal(&n, &path, Some(&empty), Some("%3")),
            Some("the spec has no program")
        );
    }

    #[test]
    fn main_runs_the_checked_program_or_says_why_not() {
        let d = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("mxm-{}", crate::util::hex_id().unwrap()));
        std::fs::create_dir_all(d.join("specs")).unwrap();
        let n = format!("swn-{}", "d".repeat(32));
        let path = d.join("specs").join(format!("{n}.json"));
        std::fs::write(&path, spec(&n).to_json().to_string()).unwrap();
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let p = path.to_str().unwrap();
        let mut ran = None;
        let out = main_with(&args(&["mark", &n, p]), Some("%3"), |argv| {
            ran = Some(argv.to_vec());
            std::io::Error::other("no such program")
        });
        assert_eq!(ran.as_deref(), Some(&spec(&n).argv[..]));
        assert_eq!(out.map(|(c, _)| c), Some(127));
        let refused = main_with(&args(&["mark", &n, p]), Some("%9"), |_| unreachable!());
        assert_eq!(refused.map(|(c, _)| c), Some(2));
        assert_eq!(main_with(&args(&["board"]), None, |_| unreachable!()), None);
        assert_eq!(
            main_with(&args(&["mark", &n]), None, |_| unreachable!()),
            None
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
