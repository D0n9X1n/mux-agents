use super::registry::{Launch, Pane, Row};
use crate::caller::Caller;
use crate::hc::Terminal;
use crate::state::root::{HOST, OsKind};
use serde_json::Value;
pub fn generation(g: &str) -> bool {
    !g.is_empty()
        && g.len() <= 64
        && g.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
}
/// launch-1 G2: `m` and 8 lowercase hex digits, the shape of a generation-0 name (`m` and the first 8 of the id)
/// and of each new generation name (`m` and 8 random hex digits, A3 Task 9).
pub fn is_hc_name(name: &str) -> bool {
    name.len() == 9
        && name.strip_prefix("m").is_some_and(|hex| {
            hex.bytes()
                .all(|b| b.is_ascii_digit() || b"abcdef".contains(&b))
        })
}
/// views-6f V1: the presentation key a view was made under: the multiplexer server and session that show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub server: String,
    pub session: String,
}

impl Key {
    pub fn of(caller: &Caller) -> Key {
        Key {
            server: caller.server_key.clone(),
            session: caller.session.clone(),
        }
    }
}

/// Whether a presented record's view was given another hc core than its subject generation's view is given
/// (`viewHcCore` against `hc_core::for_view`): an hc address names a terminal only on its own core, so such a pane
/// attaches another core's terminal. Neither given (an earlier build's generation, or a core not named by its
/// socket) is not a mismatch.
fn other_core(r: &Value) -> bool {
    !crate::hc_core::descriptor_is(r, "viewHcCore", crate::hc_core::for_view(r).as_ref())
        && !crate::hc_core::descriptor_is(
            r,
            "viewHcCore",
            crate::hc_core::of_existing_view(r).as_ref(),
        )
}

/// v6f calls 6, 14, 18: the program of a pane's start command when it is exactly `<program> attach <address>`
/// (`attachment.rs`), else None. A whitelist recognizer, not a shell parser: tokens are separated by single ASCII
/// spaces; an unquoted program is drawn from `[A-Za-z0-9_./:+-]` (and `\` on Windows) and does not start with `-`; a
/// quoted one (`"`, and `'` on Unix) may also hold spaces; the address is exactly one unquoted token from
/// `[A-Za-z0-9_.:-]`, then the end. The program's file name is an hc install name (`hc::INSTALL_NAMES`), at any path
/// (case-insensitive and without `.exe` on Windows). Everything else is "not an attach".
pub fn attach_program(command: &str, address: &str, os: OsKind) -> Option<String> {
    attach_of(command, address, os).map(|(program, _)| program)
}

/// `attach_program`, with the core the command gives its `hc attach` (`hc_core::CoreKey::in_command`): a Unix start
/// command may begin `/usr/bin/env [HC_SESSION=<v>] HC_SOCKET=<path> ` before the program, each value unquoted. None
/// for the core when it begins otherwise.
pub fn attach_of(
    command: &str,
    address: &str,
    os: OsKind,
) -> Option<(String, Option<crate::hc_core::CoreKey>)> {
    if os == OsKind::Unix {
        // rmux renders the whole command in one pair of double quotes; its inside is the bare form.
        let bare = command
            .strip_prefix('"')
            .and_then(|c| c.strip_suffix('"'))
            .and_then(rmux_unquoted)
            .unwrap_or_else(|| command.to_string());
        if bare.starts_with(&format!("{} ", crate::hc_core::CoreKey::ENV)) {
            // `/usr/bin/env [HC_SESSION=..] HC_SOCKET=.. <program> attach <address>`: two or three plain words, then
            // the attach in either form the multiplexers render a program in (rmux quotes a spaced one in `'`).
            for n in [3, 2] {
                let words: Vec<String> = bare.splitn(n + 1, ' ').map(str::to_string).collect();
                if words.len() != n + 1 {
                    continue;
                }
                if let Some((core, _)) = crate::hc_core::CoreKey::from_command(&words[..n])
                    && core.in_command().as_deref() == Some(&words[..n])
                {
                    return plain_attach(&words[n], address, os).map(|p| (p, Some(core)));
                }
            }
            return None;
        }
    }
    plain_attach(command, address, os).map(|p| (p, None))
}

fn plain_attach(command: &str, address: &str, os: OsKind) -> Option<String> {
    let unix = os == OsKind::Unix;
    let path = |c: char| c.is_ascii_alphanumeric() || "_./:+-".contains(c) || (!unix && c == '\\');
    let token = |c: char| c.is_ascii_alphanumeric() || "_.:-".contains(c);
    if address.is_empty() || !address.chars().all(token) {
        return None;
    }
    let quotes: &[char] = if unix { &['"', '\''] } else { &['"'] };
    // rmux renders a start command of several arguments as its argv, encoded (`rmux_argv`). Exactly
    // `<program> attach <address>` is read as the quoted bare form, so the program checks below apply unchanged; a
    // program holding a quote is not one.
    if command.contains('\u{1f}') {
        return match rmux_argv(command)?.as_slice() {
            [program, verb, addr]
                if verb == "attach" && addr == address && !program.contains(quotes) =>
            {
                plain_attach(&format!("\"{program}\" attach {address}"), address, os)
            }
            _ => None,
        };
    }
    // rmux renders the whole argv in one pair of double quotes, `\` as `\\` and `"` as `\"` inside. Its inside,
    // unescaped and holding no quote, is read as the bare form; any other backslash, or anything else, falls through
    // to the forms below, which refuse it.
    if let Some(inner) = command
        .strip_prefix('"')
        .and_then(|c| c.strip_suffix('"'))
        .and_then(rmux_unquoted)
        .filter(|i| !i.is_empty() && !i.contains(quotes))
    {
        return plain_attach(&inner, address, os);
    }
    let first = command.chars().next()?;
    let (program, tail) = if quotes.contains(&first) {
        let end = 1 + command[1..].find(first)?;
        let program = &command[1..end];
        if !program.chars().all(|c| path(c) || c == ' ') {
            return None;
        }
        (program, &command[end + 1..])
    } else {
        let at = command.find(' ')?;
        let program = &command[..at];
        if !program.chars().all(path) {
            return None;
        }
        (program, &command[at..])
    };
    if program.is_empty()
        || program.starts_with('-')
        || tail.strip_prefix(" attach ") != Some(address)
    {
        return None;
    }
    let file = program.rsplit(['/', '\\']).next()?;
    let file = if unix {
        file.to_string()
    } else {
        let lower = file.to_ascii_lowercase();
        lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
    };
    crate::hc::INSTALL_NAMES
        .contains(&file.as_str())
        .then(|| program.to_string())
}

/// rmux's encoded argv (rmux-server lifecycle_state.rs `encode_command_field`): parts joined by 0x1F, every byte but
/// `[A-Za-z0-9-_./: =+]` written `%XX` in upper-case hex. Only the canonical form decodes (each part re-encodes to
/// itself, so no needless or lower-case escape, no stray `%`), to UTF-8; anything else: none.
fn rmux_argv(command: &str) -> Option<Vec<String>> {
    let kept = |b: u8| b.is_ascii_alphanumeric() || b"-_./: =+".contains(&b);
    let hex = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    command
        .split('\u{1f}')
        .map(|part| {
            let (mut bytes, mut it) = (Vec::new(), part.bytes());
            while let Some(b) = it.next() {
                bytes.push(if b == b'%' {
                    hex(it.next()?)? * 16 + hex(it.next()?)?
                } else {
                    b
                });
            }
            let canonical: String = bytes
                .iter()
                .map(|&b| {
                    if kept(b) {
                        char::from(b).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect();
            (canonical == part).then(|| String::from_utf8(bytes).ok())?
        })
        .collect()
}

/// The inside of rmux's quoted start command with its two escapes undone (`\\` is `\`, `\"` is `"`); any other
/// backslash is not rmux's form: none.
fn rmux_unquoted(inner: &str) -> Option<String> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                e @ ('\\' | '"') => out.push(e),
                _ => return None,
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// V2: what a holder of the member lock found: the view's pane, whether it was adopted (no valid descriptor), and
/// how many other live panes of the caller's session attach the same address.
#[derive(Debug)]
pub struct Located {
    pub pane: Pane,
    pub adopted: bool,
    pub duplicates: usize,
}

/// `%12` -> 12; anything else sorts last.
fn pane_number(pane: &str) -> u64 {
    pane.strip_prefix('%')
        .and_then(|n| n.parse().ok())
        .unwrap_or(u64::MAX)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub id: String,
    pub name: String,
    pub address: String,
    pub generation: String,
    /// The hc name of the generation (G2): hcName; for generation 0 without one, m and the first 8 of the id.
    pub hc_name: String,
    pub team: String,
    pub session_id: String,
    pub launcher: Vec<String>,
}
impl Identity {
    pub fn read(r: &Value, id: &str, team: &str) -> Option<Self> {
        let s = |k: &str| r.get(k)?.as_str();
        if !super::agent_id(id)
            || s("id")? != id
            || s("team")? != team
            || s("session")? != team.rsplit_once(':')?.1
            || !super::agent_name(s("name")?)
            || !generation(s("generation")?)
            || !crate::checks::session_id(s("sessionId")?)
            || s("hcAddress")?.is_empty()
        {
            return None;
        }
        let launcher = r
            .get("launcherArgv")?
            .as_array()?
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()?;
        if launcher.is_empty() || launcher[0].is_empty() {
            return None;
        }
        Some(Self {
            id: id.into(),
            name: s("name")?.into(),
            address: s("hcAddress")?.into(),
            generation: s("generation")?.into(),
            hc_name: match (r.get("hcName"), s("generation")?) {
                // G2: only an existing generation-0 terminal keeps the derived name.
                (None, "0") => format!("m{}", &id[..8]),
                (None, _) => return None,
                (Some(v), _) => v.as_str().filter(|n| is_hc_name(n))?.to_owned(),
            },
            team: team.into(),
            session_id: s("sessionId")?.into(),
            launcher,
        })
    }
    /// A resume's successor that claimed its run (gen 0) and kept only its pre-run record: hc run's reply, and so
    /// its address and launcher, were lost. Its address is empty until hc's labels name its terminal; with no
    /// launcher it is never Running, so its life is Ended, Lost or Unknown, never "no member".
    pub fn pending(r: &Value, id: &str, team: &str) -> Option<Self> {
        let s = |k: &str| r.get(k)?.as_str();
        if !super::agent_id(id)
            || s("id")? != id
            || s("session")? != team.rsplit_once(':')?.1
            || !super::agent_name(s("name")?)
            || !crate::checks::session_id(s("sessionId")?)
            || !super::agent_id(s("resumedFrom")?)
            || r.get("hcAddress").is_some()
        {
            return None;
        }
        Some(Self {
            id: id.into(),
            name: s("name")?.into(),
            address: String::new(),
            generation: "0".into(),
            hc_name: format!("m{}", &id[..8]),
            team: team.into(),
            session_id: s("sessionId")?.into(),
            launcher: Vec::new(),
        })
    }
    /// R4 (ambiguity 4): the identity a held pending generation stands for; every generation field is the pending
    /// block's. Its address is `pending.hcAddress`, or empty until hc's labels name it; no launcher, never Running.
    pub fn held(r: &Value, id: &str, team: &str) -> Option<Self> {
        let s = |k: &str| r.get(k)?.as_str();
        let p = r.get("pending")?;
        let ps = |k: &str| p.get(k)?.as_str();
        if !super::agent_id(id)
            || s("id")? != id
            || s("session")? != team.rsplit_once(':')?.1
            || !super::agent_name(s("name")?)
            || !crate::checks::session_id(ps("sessionId")?)
            || !is_hc_name(ps("hcName")?)
        {
            return None;
        }
        Some(Self {
            id: id.into(),
            name: s("name")?.into(),
            address: ps("hcAddress").unwrap_or("").into(),
            generation: p.get("gen")?.as_u64()?.to_string(),
            hc_name: ps("hcName")?.into(),
            team: team.into(),
            session_id: ps("sessionId")?.into(),
            launcher: Vec::new(),
        })
    }
    /// a3c call 47: the address matches only when both are valid and equal; a held or pending identity's empty address
    /// never matches.
    pub fn matches(&self, t: &Terminal) -> bool {
        use super::ident;
        ident::same(ident::hc_address, Some(&t.address), Some(&self.address))
            && [
                ("mux.managed", "1"),
                ("mux.team", self.team.as_str()),
                ("mux.id", self.id.as_str()),
                ("mux.gen", self.generation.as_str()),
            ]
            .iter()
            .all(|(k, v)| t.labels.get(*k).map(String::as_str) == Some(*v))
    }
    /// V1, the one resolver: the pane the descriptor names, live, running exactly the recorded start command. A
    /// lifecycle descriptor (gen, hcAddress, hcName already the subject generation's: `presented`) also needs the
    /// caller's presentation key, its own window, and a start command that is exactly `<program> attach <address>`
    /// with the program the descriptor recorded (v6f calls 6, 13, 14, 18): never re-resolved through `PATH`. A
    /// pre-lifecycle record keeps main's rule (ambiguity 3).
    pub fn view(&self, r: &Value, rows: &[Row], key: &Key) -> Option<Pane> {
        let pane = r.get("pane")?.as_str()?;
        let command = r.get("startCommand")?.as_str()?;
        if command.is_empty() {
            return None;
        }
        let row = Self::live(rows, pane)?;
        if row.command != command {
            return None;
        }
        if super::gens::lifecycle(r) {
            let text = |k: &str| r.get(k).and_then(Value::as_str);
            let program = attach_program(command, &self.address, HOST)?;
            // v6f call 24: identity is key + pane + start command + attach program; the window is where the pane is
            // now (break-pane moves it), reported from the row, never matched.
            if text("viewServerKey") != Some(key.server.as_str())
                || text("viewSession") != Some(key.session.as_str())
                || text("viewAttachProgram") != Some(program.as_str())
                || other_core(r)
            {
                return None;
            }
        }
        Some(self.pane_of(row, r))
    }

    /// V2, ambiguity 6, only under the member lock (6f-R2): the live panes `attach_program` recognises for this
    /// address (an hc install name at any path, v6f call 13; never what `PATH` resolves today) are the candidates
    /// (generation n's attaches n's, so never). A valid descriptor keeps its pane; else the lowest numeric id is
    /// adopted. Every other candidate is a duplicate, counted and left alone.
    /// How many live panes attach this identity's address: `search`'s candidates.
    pub fn candidates(&self, rows: &[Row]) -> usize {
        rows.iter()
            .filter(|row| {
                attach_program(&row.command, &self.address, HOST).is_some()
                    && Self::live(rows, &row.pane).is_some()
            })
            .count()
    }

    /// `search`, where a command-only adoption skips the panes `claimed` names: other members' views, proven by their
    /// own descriptors. A tag alone does not show them (rmux moves tags off panes on `rotate-window`), so a pane
    /// another view's descriptor names is never adopted by command. `claimed` runs only when a pane would be adopted.
    pub fn search_unclaimed(
        &self,
        r: &Value,
        rows: &[Row],
        key: &Key,
        claimed: impl FnOnce() -> Vec<String>,
    ) -> Option<Located> {
        match self.search(r, rows, key) {
            Some(l) if l.adopted => {
                let claimed = claimed();
                if !claimed.contains(&l.pane.pane) {
                    return Some(l);
                }
                let free: Vec<Row> = rows
                    .iter()
                    .filter(|row| !claimed.contains(&row.pane))
                    .cloned()
                    .collect();
                let mut l = self.search(r, &free, key)?;
                l.duplicates = self.candidates(rows) - 1;
                Some(l)
            }
            found => found,
        }
    }

    pub fn search(&self, r: &Value, rows: &[Row], key: &Key) -> Option<Located> {
        let mut candidates: Vec<&Row> = rows
            .iter()
            .filter(|row| {
                attach_program(&row.command, &self.address, HOST).is_some()
                    && Self::live(rows, &row.pane).is_some()
            })
            .collect();
        candidates.sort_by_key(|row| pane_number(&row.pane));
        if let Some(pane) = self.view(r, rows, key) {
            let duplicates = candidates
                .iter()
                .filter(|row| row.pane != pane.pane)
                .count();
            return Some(Located {
                pane,
                adopted: false,
                duplicates,
            });
        }
        // A pane is adopted by its command alone only when its view is given no core (`hc_core::adoptable_by_command`):
        // with a core, another core's terminal at the same address runs the same command, so only a valid descriptor's
        // pane is the view. Nor is a pane another member's view tagged (`@agent-id`) as its own: it may attach that
        // member's terminal on another core. (rmux leaves tags in place on `rotate-window`, so a tag can name another
        // member's pane after one; such a pane is then only not adopted, and a new view is opened beside it.)
        if !crate::hc_core::adoptable_by_command(r) {
            return None;
        }
        // A pane whose own command gives it a core (`attach_of`) attaches that core, not the session's: never this
        // member's view, which is given none.
        let first = candidates.iter().find(|row| {
            (row.tag.is_empty() || row.tag == self.id)
                && attach_of(&row.command, &self.address, HOST)
                    .is_some_and(|(_, core)| core.is_none())
        })?;
        Some(Located {
            pane: self.pane_of(first, r),
            adopted: true,
            duplicates: candidates.len() - 1,
        })
    }

    /// Main's liveness: exactly one row at `pane`, not dead, a pid of at least 2, an `@` window.
    fn live<'r>(rows: &'r [Row], pane: &str) -> Option<&'r Row> {
        let mut found = rows.iter().filter(|row| row.pane == pane);
        let row = found.next()?;
        (found.next().is_none()
            && !row.dead
            && row.pid.parse::<u32>().is_ok_and(|p| p >= 2)
            && row.window.starts_with('@'))
        .then_some(row)
    }

    fn pane_of(&self, row: &Row, r: &Value) -> Pane {
        Pane {
            pane: row.pane.clone(),
            window: row.window.clone(),
            pid: row.pid.clone(),
            id: self.id.clone(),
            name: self.name.clone(),
            record: r.clone(),
            launch: Launch {
                command: row.command.clone(),
                pid: None,
            },
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;
    pub(crate) fn record() -> Value {
        json!({"id":"aaaaaaaaaaaa","name":"worker","session":"$3","sessionId":"0f11fc2f-2032-48ef-a920-4af2a8e5af50","team":"k:$3","generation":"0","hcAddress":"t1","launcherArgv":["/exe","launcher","/spec"],"pane":"%9","window":"@5","startCommand":"hc attach t1"})
    }
    pub(crate) fn identity() -> Identity {
        Identity::read(&record(), "aaaaaaaaaaaa", "k:$3").unwrap()
    }
    /// `record()` as a lifecycle record whose view `presented` overlaid under key `k`/`$3`.
    fn life_record() -> Value {
        let mut r = record();
        r["lifecycle"] = json!(1);
        r["viewServerKey"] = json!("k");
        r["viewSession"] = json!("$3");
        r["viewAttachProgram"] = json!("hc");
        r
    }
    /// The caller's key (`record()`'s `startCommand` `hc attach t1` runs the recorded program `hc`).
    fn key() -> Key {
        Key {
            server: "k".into(),
            session: "$3".into(),
        }
    }
    fn row9() -> Row {
        Row {
            pane: "%9".into(),
            window: "@5".into(),
            pid: "300".into(),
            dead: false,
            command: "hc attach t1".into(),
            tag: String::new(),
            name: String::new(),
        }
    }

    // V1: the key, the window and the attached address are each needed; K1's %9 reused on K2 is no view on K2.
    #[test]
    fn a_lifecycle_view_needs_its_key_window_and_attach() {
        let id = identity();
        let r = life_record();
        assert_eq!(
            id.view(&r, &[row9()], &key()).map(|p| p.pane),
            Some("%9".to_string()),
            "the whole descriptor"
        );
        for (case, field, value) in [
            ("server", "viewServerKey", json!("k2")),
            ("session", "viewSession", json!("$4")),
            ("no key", "viewServerKey", Value::Null),
        ] {
            let mut bad = r.clone();
            if value.is_null() {
                bad.as_object_mut().unwrap().remove(field);
            } else {
                bad[field] = value;
            }
            assert!(id.view(&bad, &[row9()], &key()).is_none(), "{case}");
        }
        // v6f call 24: the window is not identity. A view moved by break-pane (descriptor @6, pane now in @5) is still
        // the view, reported where the pane actually is.
        let mut moved = r.clone();
        moved["window"] = json!("@6");
        assert_eq!(
            id.view(&moved, &[row9()], &key())
                .map(|p| (p.pane, p.window)),
            Some(("%9".to_string(), "@5".to_string())),
            "a moved window"
        );
        let mut other = r.clone();
        other["startCommand"] = json!("hc attach t2");
        let mut row = row9();
        row.command = "hc attach t2".into();
        assert!(
            id.view(&other, &[row], &key()).is_none(),
            "attach: the row matches but attaches another address"
        );
        let mut other_program = r.clone();
        other_program["viewAttachProgram"] = json!("/usr/bin/herdr-core");
        assert!(
            id.view(&other_program, &[row9()], &key()).is_none(),
            "the recorded program: the pane runs another"
        );
        let k2 = Key {
            server: "k2".into(),
            ..key()
        };
        assert!(
            id.view(&r, &[row9()], &k2).is_none(),
            "server: K1's %9 on K2"
        );
    }

    // v6f calls 6, 14, 18: a whitelist recognizer: `<program> attach <address>`, ASCII spaces only; an unquoted
    // program from `[A-Za-z0-9_./:+-]` (and `\` on Windows) not starting with `-`; a quoted one (platform quotes) adds
    // the space; the address one unquoted token from `[A-Za-z0-9_.:-]`, then the end. The program's file name is an hc
    // install name (`hc`, `herdr-core`), any path. Everything else is "not an attach".
    // live (rmux): rmux 0.10.0 renders `#{pane_start_command}` as the whole argv in one pair of double quotes,
    // `\` written `\\` and `"` written `\"` inside (rmux-server lifecycle_state.rs `quote_single_shell_command`), where
    // tmux renders the argv bare. That one quoted token is an attach exactly when its inside, unescaped, holds no quote
    // and is the bare form. Any other backslash is not rmux's form; a space-holding program is not one (fail closed).
    #[test]
    fn attach_program_reads_a_wholly_quoted_attach() {
        use crate::state::root::OsKind::{Unix, Windows};
        let some = |p: &str| Some(p.to_string());
        for (os, command, want) in [
            (Unix, r#""/x/herdr-core attach t1""#, some("/x/herdr-core")),
            (Unix, r#""hc attach t1""#, some("hc")),
            (
                Windows,
                r#""C:\\hc\\herdr-core.exe attach t1""#,
                some(r"C:\hc\herdr-core.exe"),
            ),
            (Windows, r#""C:\hc\herdr-core.exe attach t1""#, None),
            (Windows, r#""C:\\hc\\herdr-core.exe attach t1\""#, None),
            (Windows, r#""C:\\hc\"x\\hc.exe attach t1""#, None),
            (Unix, r#""/opt/my hc/hc attach t1""#, None),
            (Unix, r#""hc attach t1" x"#, None),
            (Unix, r#""hc attach "t1""#, None),
            (Unix, r#""'hc' attach t1""#, None),
            (Unix, r#""hc attach t2""#, None),
            (Unix, r#""/x/other attach t1""#, None),
            (Unix, r#""""#, None),
            (Windows, r#""C:\Program Files\hc\hc.exe attach t1""#, None),
        ] {
            assert_eq!(
                attach_program(command, "t1", os),
                want,
                "{os:?} {command:?}"
            );
        }
    }

    // (CI integration-windows, f3c4c0a): rmux renders a start command of several arguments as each argument
    // percent-encoded (all but `[A-Za-z0-9-_./: =+]`, upper-case hex) and joined by 0x1F (rmux-server lifecycle_state.rs
    // `encode_command_field`). Windows spawns hc's attach as argv, so its view's start command is this form; read
    // nowhere, the bar's view was never proven and it left `view-closed`. Exactly three canonical parts are an attach.
    #[test]
    fn attach_program_reads_rmux_encoded_argv() {
        use crate::state::root::OsKind::{Unix, Windows};
        let ci = "D:%5Ca%5C_temp%5Chc-bundle.x3qzk8%5Cherdr-core.exe\u{1f}attach\u{1f}t1";
        let some = |p: &str| Some(p.to_string());
        for (os, command, want) in [
            (
                Windows,
                ci,
                some(r"D:\a\_temp\hc-bundle.x3qzk8\herdr-core.exe"),
            ),
            (
                Windows,
                "C:%5CProgram Files%5Chc%5Chc.exe\u{1f}attach\u{1f}t1",
                some(r"C:\Program Files\hc\hc.exe"),
            ),
            (
                Unix,
                "/x/herdr-core\u{1f}attach\u{1f}t1",
                some("/x/herdr-core"),
            ),
            (
                Windows,
                "D:%5Chc%5Cherdr-core.exe\u{1f}attach\u{1f}t2",
                None,
            ),
            (
                Windows,
                "D:%5Chc%5Cherdr-core.exe\u{1f}attach\u{1f}t1\u{1f}x",
                None,
            ),
            (Windows, "D:%5Chc%5Cherdr-core.exe\u{1f}attach", None),
            (Windows, "D:%5Chc%5Cother.exe\u{1f}attach\u{1f}t1", None),
            (
                Windows,
                "D:%5Chc%5Cherdr-core.exe\u{1f}detach\u{1f}t1",
                None,
            ),
            (
                Windows,
                "D:%5chc%5cherdr-core.exe\u{1f}attach\u{1f}t1",
                None,
            ),
            (
                Windows,
                "D:%5Chc%5Cherdr-core.exe\u{1f}%61ttach\u{1f}t1",
                None,
            ),
            (
                Windows,
                "D:%5Chc%5Cherdr-core.exe%5\u{1f}attach\u{1f}t1",
                None,
            ),
            (
                Windows,
                "D:%5Chc%5Cherdr-core.exe\u{1f}attach\u{1f}t%0A1",
                None,
            ),
            (Windows, "D:%22%5Chc.exe\u{1f}attach\u{1f}t1", None),
            (Windows, "%2Dhc.exe\u{1f}attach\u{1f}t1", None),
            (Unix, "\u{1f}attach\u{1f}t1", None),
        ] {
            assert_eq!(
                attach_program(command, "t1", os),
                want,
                "{os:?} {command:?}"
            );
        }
    }

    // A Unix view given a core runs `/usr/bin/env [HC_SESSION=<v>] HC_SOCKET=<path> <hc> attach <address>`: read in
    // tmux's form and rmux's quoted form, with the core it gives; a prefix that is not exactly that form is no attach.
    #[test]
    fn attach_of_reads_a_core_given_in_the_command() {
        use crate::state::root::OsKind::Unix;
        let socket = "/tmp/mxit-1/h.sock";
        let core = |session: Option<&str>| crate::hc_core::CoreKey {
            session: session.map(str::to_string),
            socket: Some(socket.into()),
        };
        for (command, session) in [
            (
                format!("/usr/bin/env HC_SOCKET={socket} /bin/hc attach t1"),
                None,
            ),
            (
                format!("\"/usr/bin/env HC_SOCKET={socket} /bin/hc attach t1\""),
                None,
            ),
            (
                format!("/usr/bin/env HC_SESSION=t-1 HC_SOCKET={socket} /bin/hc attach t1"),
                Some("t-1"),
            ),
            (
                format!("/usr/bin/env HC_SOCKET={socket} \"/opt/my hc/hc\" attach t1"),
                None,
            ),
            (
                format!("\"/usr/bin/env HC_SOCKET={socket} '/opt/my hc/hc' attach t1\""),
                None,
            ),
        ] {
            let got = attach_of(&command, "t1", Unix);
            assert_eq!(
                got.as_ref().map(|(_, c)| c.clone()),
                Some(Some(core(session))),
                "{command}"
            );
            assert!(attach_program(&command, "t1", Unix).is_some(), "{command}");
        }
        assert_eq!(
            attach_of("/bin/hc attach t1", "t1", Unix),
            Some(("/bin/hc".into(), None))
        );
        for not in [
            format!("/usr/bin/env HC_SOCKET={socket} /bin/sh -c x"),
            format!("/usr/bin/env FOO=1 HC_SOCKET={socket} /bin/hc attach t1"),
            "/usr/bin/env HC_SESSION=a /bin/hc attach t1".to_string(),
            format!("env HC_SOCKET={socket} /bin/hc attach t1"),
            format!("/usr/bin/env HC_SOCKET={socket} /bin/hc attach t2"),
        ] {
            assert_eq!(attach_of(&not, "t1", Unix), None, "{not}");
        }
    }

    #[test]
    fn attach_program_recognizes_only_an_hc_attach() {
        use crate::state::root::OsKind::{Unix, Windows};
        let some = |p: &str| Some(p.to_string());
        for (os, command, want) in [
            (Unix, "hc attach t1", some("hc")),
            (
                Unix,
                "/usr/bin/herdr-core attach t1",
                some("/usr/bin/herdr-core"),
            ),
            (Unix, r#""/opt/my hc/hc" attach t1"#, some("/opt/my hc/hc")),
            (Unix, "'/opt/my hc/hc' attach t1", some("/opt/my hc/hc")),
            (
                Windows,
                r#""C:\Program Files\hc\hc.exe" attach t1"#,
                some(r"C:\Program Files\hc\hc.exe"),
            ),
            (
                Windows,
                r"C:\hc\HERDR-CORE.EXE attach t1",
                some(r"C:\hc\HERDR-CORE.EXE"),
            ),
            (Unix, "sh -c 'sleep 3600' attach t1", None),
            (Unix, "/usr/bin/other attach t1", None),
            (Unix, "hc\nattach t1", None),
            (Unix, "hc\u{a0}attach t1", None),
            (Windows, "hc\u{a0}attach t1", None),
            (Unix, "hc attach t1; x", None),
            (Unix, "/x;/hc attach t1", None),
            (Unix, "/x\u{7}/hc attach t1", None),
            (Unix, "/x\u{a0}/hc attach t1", None),
            (Unix, r"/x\/hc attach t1", None),
            (Windows, "'/opt/hc' attach t1", None),
            (Unix, "#/hc attach t1", None),
            (Unix, "(/hc attach t1", None),
            (Unix, "-/hc attach t1", None),
            (Unix, r#""/x;/hc" attach t1"#, None),
            (Windows, r#""C:\x|y\hc.exe" attach t1"#, None),
            (Unix, "hc attach t1 extra", None),
            (Unix, "hc attach 't1'", None),
            (Unix, "hc attach t10", None),
            (Unix, "hc  attach t1", None),
            (Unix, "hc read t1", None),
            (Unix, "\"hc attach t1", None),
            (Unix, "", None),
        ] {
            assert_eq!(
                attach_program(command, "t1", os),
                want,
                "{os:?} {command:?}"
            );
        }
        assert_eq!(
            attach_program("hc attach ", "", Unix),
            None,
            "no address attaches nothing"
        );
        assert_eq!(
            attach_program("hc attach t1 extra", "t1 extra", Unix),
            None,
            "an address is one plain token"
        );
    }
    #[test]
    fn identity_rejects_legacy_and_mismatches() {
        let r = record();
        assert!(Identity::read(&r, "bbbbbbbbbbbb", "k:$3").is_none());
        assert!(Identity::read(&r, "aaaaaaaaaaaa", "k:$4").is_none());
        for (k, v) in [
            ("name", json!("Bad Name")),
            ("hcAddress", json!("")),
            ("generation", json!("../0")),
            ("generation", json!("A")),
            ("sessionId", json!("bad")),
            ("launcherArgv", json!([])),
            ("launcherArgv", json!(["", "launcher", "/spec"])),
            ("session", json!("$4")),
        ] {
            let mut bad = r.clone();
            bad[k] = v;
            assert!(
                Identity::read(&bad, "aaaaaaaaaaaa", "k:$3").is_none(),
                "{k}"
            );
        }
        for key in ["team", "generation", "hcAddress", "launcherArgv"] {
            let mut old = r.clone();
            old.as_object_mut().unwrap().remove(key);
            assert!(Identity::read(&old, "aaaaaaaaaaaa", "k:$3").is_none());
        }
        assert!(generation("g-1_ok"));
        assert!(!generation(&"a".repeat(65)));
    }
    #[test]
    fn matches_requires_each_label_and_address() {
        let id = identity();
        let t = Terminal {
            address: id.address.clone(),
            name: None,
            state: crate::hc::State::Live,
            reason: None,
            exit_code: None,
            argv: id.launcher.clone(),
            foreground: None,
            labels: [
                ("mux.managed", "1"),
                ("mux.team", "k:$3"),
                ("mux.id", "aaaaaaaaaaaa"),
                ("mux.gen", "0"),
            ]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .into_iter()
            .collect(),
            pid: None,
        };
        assert!(id.matches(&t));
        for (key, value) in [
            ("mux.managed", "0"),
            ("mux.team", "k:$4"),
            ("mux.id", "bbbbbbbbbbbb"),
            ("mux.gen", "1"),
        ] {
            let mut wrong = t.clone();
            wrong.labels.insert(key.into(), value.into());
            assert!(!id.matches(&wrong), "{key}");
        }
        let mut wrong = t;
        wrong.address = "t2".into();
        assert!(!id.matches(&wrong), "address");
    }
    #[test]
    fn optional_view_requires_exact_nonduplicated_live_command() {
        let r = record();
        let id = identity();
        let row = super::super::registry::Row {
            pane: "%9".into(),
            window: "@5".into(),
            pid: "300".into(),
            dead: false,
            command: "hc attach t1".into(),
            tag: "bbbbbbbbbbbb".into(),
            name: "wrong".into(),
        };
        assert_eq!(
            id.view(&r, std::slice::from_ref(&row), &key()).unwrap().id,
            "aaaaaaaaaaaa"
        );
        assert!(id.view(&r, &[], &key()).is_none());
        assert!(id.view(&r, &[row.clone(), row.clone()], &key()).is_none());
        let mut changed = row.clone();
        changed.command = "human shell".into();
        assert!(id.view(&r, &[changed], &key()).is_none());
        for pid in ["1", "0", ""] {
            let mut invalid = row.clone();
            invalid.pid = pid.into();
            assert!(id.view(&r, &[invalid], &key()).is_none(), "pid {pid:?}");
        }
        let mut invalid_window = row.clone();
        invalid_window.window = "1".into();
        assert!(
            id.view(&r, &[invalid_window], &key()).is_none(),
            "window without @"
        );
        let mut dead = row;
        dead.dead = true;
        assert!(id.view(&r, &[dead], &key()).is_none());
        // Ambiguity 3: a pre-lifecycle record keeps today's rule under any key.
        let anywhere = Key {
            server: "other".into(),
            session: "$9".into(),
        };
        assert!(
            id.view(&r, std::slice::from_ref(&row9()), &anywhere)
                .is_some(),
            "pre-lifecycle: today's rule"
        );
    }

    // An hc address names a terminal only on its own core. A view is given its subject generation's core when that core
    // names its socket (`hc_core::for_view`): a descriptor given another core is then no view of it, and no pane is
    // adopted by its `hc attach <address>` alone (another core's terminal at the same address runs the same command).
    // A subject whose core names no socket, or none at all (an earlier build's), keeps today's rules.
    #[cfg(unix)]
    #[test]
    fn a_view_on_another_core_than_its_subjects_is_never_its_view() {
        let id = identity();
        let b = json!({"session": null, "socket": crate::hc_core::tests::ABSOLUTE});
        let mut r = life_record();
        r["subjectHcCore"] = b.clone();
        r["viewHcCore"] = b.clone();
        assert_eq!(
            id.view(&r, &[row9()], &key()).map(|p| p.pane),
            Some("%9".to_string())
        );
        r["viewHcCore"] = json!({"session": null, "socket": crate::hc_core::tests::OTHER});
        assert!(
            id.view(&r, &[row9()], &key()).is_none(),
            "another core's descriptor"
        );
        r.as_object_mut().unwrap().remove("viewHcCore");
        assert!(
            id.view(&r, &[row9()], &key()).is_none(),
            "a view given no core, of a subject whose view gets one"
        );
        // A subject named by its session alone gives its view no core: an uncored descriptor is its view, a damaged one
        // is not.
        let mut by_session = life_record();
        by_session["subjectHcCore"] = json!({"session": "b", "socket": null});
        assert!(id.view(&by_session, &[row9()], &key()).is_some());
        by_session["viewHcCore"] = json!({"session": null, "socket": 42});
        assert!(
            id.view(&by_session, &[row9()], &key()).is_none(),
            "a damaged descriptor core"
        );
        // No valid descriptor: a subject whose view gets a core, or whose core is damaged, adopts nothing by command;
        // any other one still does, but never a pane another member's view tagged as its own.
        let mut bare = life_record();
        bare["viewServerKey"] = json!("gone");
        for core in [b, json!({"session": null, "socket": 42})] {
            bare["subjectHcCore"] = core.clone();
            assert!(
                id.search(&bare, &[row9()], &key()).is_none(),
                "adopted by command under {core}"
            );
        }
        for core in [
            Some(json!({"session": "b", "socket": null})),
            Some(json!({"session": null, "socket": null})),
            None,
        ] {
            match &core {
                Some(c) => bare["subjectHcCore"] = c.clone(),
                None => {
                    bare.as_object_mut().unwrap().remove("subjectHcCore");
                }
            }
            assert!(
                id.search(&bare, &[row9()], &key())
                    .is_some_and(|l| l.adopted),
                "not adopted under {core:?}"
            );
            let mut claimed = row9();
            claimed.tag = "bbbbbbbbbbbb".into();
            assert!(
                id.search(&bare, std::slice::from_ref(&claimed), &key())
                    .is_none(),
                "another member's view adopted under {core:?}"
            );
            claimed.tag = id.id.clone();
            assert!(id.search(&bare, &[claimed], &key()).is_some());
        }
        assert!(id.view(&life_record(), &[row9()], &key()).is_some());
    }

    // rmux moves `@agent-id` tags off panes on `rotate-window`, so an untagged pane may be another member's view. A
    // pane another member's descriptor proves (`claimed`) is never adopted by command; the next untagged candidate is,
    // and the claimed one counts as a duplicate. With nothing else, nothing is adopted.
    // A pane whose command gives it a core attaches that core's terminal: a member whose view is given none never adopts
    // it by command.
    #[cfg(unix)]
    #[test]
    fn a_pane_given_a_core_in_its_command_is_never_adopted_by_command() {
        let id = identity();
        let mut bare = life_record();
        bare["viewServerKey"] = json!("gone");
        bare.as_object_mut().unwrap().remove("subjectHcCore");
        let mut cored = row9();
        cored.command = format!(
            "/usr/bin/env HC_SOCKET={} hc attach t1",
            crate::hc_core::tests::ABSOLUTE
        );
        assert!(id.search(&bare, &[cored], &key()).is_none());
    }

    #[test]
    fn a_pane_another_members_view_claims_is_never_adopted_by_command() {
        let id = identity();
        let mut bare = life_record();
        bare["viewServerKey"] = json!("gone");
        bare.as_object_mut().unwrap().remove("subjectHcCore");
        let mut other = row9();
        other.pane = "%12".into();
        let rows = [row9(), other];
        let found = id
            .search_unclaimed(&bare, &rows, &key(), || vec!["%9".into()])
            .expect("the unclaimed pane");
        assert_eq!(
            (found.pane.pane.as_str(), found.adopted, found.duplicates),
            ("%12", true, 1)
        );
        assert!(
            id.search_unclaimed(&bare, &[row9()], &key(), || vec!["%9".into()])
                .is_none(),
            "another member's view adopted by command"
        );
        // A valid descriptor of this member keeps its pane whatever is claimed: the claim is never read.
        let found = id.search_unclaimed(&life_record(), &[row9()], &key(), || {
            panic!("claims read for a valid descriptor")
        });
        assert_eq!(
            found.map(|l| (l.pane.pane, l.adopted)),
            Some(("%9".into(), false))
        );
    }

    #[test]
    fn a_generation_carries_its_hc_name() {
        let mut r = record();
        let id = "aaaaaaaaaaaa";
        assert_eq!(
            Identity::read(&r, id, "k:$3").unwrap().hc_name,
            "maaaaaaaa",
            "generation 0: m and id[..8]"
        );
        r["hcName"] = json!("m0123abcd");
        r["generation"] = json!("1");
        let i = Identity::read(&r, id, "k:$3").unwrap();
        assert_eq!(
            (i.hc_name.as_str(), i.generation.as_str()),
            ("m0123abcd", "1")
        );
        for bad in [
            json!("m0123ABCD"),
            json!("m0123abcg"),
            json!("M0123abcd"),
            json!("m0123abc"),
            json!("m0123abcde"),
            json!("x0123abcd"),
            json!("../x"),
            json!(""),
            json!(null),
            json!(7),
        ] {
            r["hcName"] = bad.clone();
            assert!(Identity::read(&r, id, "k:$3").is_none(), "{bad}");
        }
        let mut p = record();
        for k in ["hcAddress", "generation", "launcherArgv", "team"] {
            p.as_object_mut().unwrap().remove(k);
        }
        p["resumedFrom"] = json!("bbbbbbbbbbbb");
        assert_eq!(
            Identity::pending(&p, id, "k:$3").unwrap().hc_name,
            "maaaaaaaa"
        );
    }

    // G2: only an existing generation-0 terminal keeps the derived name; a later generation must carry its own.
    #[test]
    fn a_later_generation_without_its_hc_name_is_refused() {
        let id = "aaaaaaaaaaaa";
        for g in ["1", "2", "10"] {
            let mut r = record();
            r["generation"] = json!(g);
            assert!(
                Identity::read(&r, id, "k:$3").is_none(),
                "generation {g}: no invented name"
            );
            r["hcName"] = json!("m0123abcd");
            assert_eq!(
                Identity::read(&r, id, "k:$3").unwrap().hc_name,
                "m0123abcd",
                "generation {g}"
            );
        }
        let mut r = record();
        r["hcName"] = json!("m0123abcd");
        assert_eq!(
            Identity::read(&r, id, "k:$3").unwrap().hc_name,
            "m0123abcd",
            "a recorded name wins at 0 too"
        );
    }

    // a3c call 47: an identity with no address (a held or pending one, `address: ""`) never matches a terminal by an
    // empty address, even with every label equal.
    #[test]
    fn an_empty_address_never_matches() {
        let mut id = identity();
        id.address = String::new();
        let t = Terminal {
            address: String::new(),
            name: None,
            state: crate::hc::State::Live,
            reason: None,
            exit_code: None,
            argv: id.launcher.clone(),
            foreground: None,
            labels: [
                ("mux.managed", "1"),
                ("mux.team", "k:$3"),
                ("mux.id", "aaaaaaaaaaaa"),
                ("mux.gen", "0"),
            ]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .into_iter()
            .collect(),
            pid: None,
        };
        assert!(!id.matches(&t));
    }
}
