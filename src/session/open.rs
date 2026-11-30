//! The multiplexer side of `open` (spec B decision 1, the plan's R1): the session `=<name>` made in one command
//! sequence with its core, its mark and its first pane's token, and every `HC_*` scrubbed from the server's global environment and the
//! session's after it (a server takes the environment of the client that started it). Argument lists only;
//! the caller runs them.

use std::ffi::OsString;

use crate::session::panes::Launch;

/// How long the first pane's standby waits for the guarded swap to the board before it ends by itself.
pub const STANDBY: std::time::Duration = std::time::Duration::from_secs(20);

/// `mux-agent standby`, exactly: the session's inert first program (never a shell), until the swap replaces it.
pub fn is_standby(args: &[String]) -> bool {
    matches!(args, [verb] if verb == "standby")
}

/// The standby's process: it waits `STANDBY` on `clock` and exits 0. None for any other arguments.
pub fn standby_main(args: &[String], clock: &dyn crate::ctx::Clock) -> Option<u8> {
    if !is_standby(args) {
        return None;
    }
    clock.sleep(standby_bound());
    Some(0)
}

/// `STANDBY`; a test build takes `MUX_AGENTS_STANDBY_MS` (at most `STANDBY`), as `hold` takes its own.
fn standby_bound() -> std::time::Duration {
    #[cfg(feature = "test-panic")]
    if let Some(ms) = std::env::var("MUX_AGENTS_STANDBY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return std::time::Duration::from_millis(ms).min(STANDBY);
    }
    STANDBY
}

/// `new-session` of `name` for its core in `folder` (its own argument, never part of a command string; a canonical
/// absolute folder), with `MUX_AGENTS_STATE` the opener's state root (so `mark` in its panes reads the spec `open`
/// wrote, whatever root the server's own environment names), its first pane the inert `standby` launch, in one sequence with the mark (`@swarm-session
/// <core>`), `destroy-unattached off`, the first window's `remain-on-exit off` and the pane's token (`@swarm-nonce`);
/// `-P -F '#{pane_id}'` prints the first pane's id alone. `location` is the opener's core location (`verb::core_location`):
/// each variable set is passed with `-e`, each unset one is marked removed in the session. Refused, with why, when the
/// name, the core, the folder or the token is not one, or the folder, the state root or a location value fails
/// `quote::mux_value`.
pub fn create_first(
    name: &str,
    core: &str,
    folder: &str,
    state_root: &str,
    standby: &Launch,
    nonce: &str,
    location: &[(&str, Option<String>)],
) -> Result<Vec<OsString>, &'static str> {
    use crate::session::quote::mux_value;
    if crate::session::check_name(name).is_err()
        || !crate::session::is_core_name(core)
        || !crate::session::quote::is_nonce(nonce)
        || !crate::session::is_folder(std::path::Path::new(folder))
        || !crate::session::is_folder(std::path::Path::new(state_root))
    {
        return Err("the session cannot be made from these values");
    }
    // The free values reach tmux, which reads `-c` and `-e` values as formats: each passes the one value check.
    let folder = mux_value(folder)?;
    let state_root = mux_value(state_root)?;
    let target = format!("={name}:");
    let env = format!("HC_SESSION={core}");
    let state = format!("MUX_AGENTS_STATE={state_root}");
    // The core's location, exactly as the opener has it: each set variable passed, each unset one marked removed in the
    // session (`-r`), so the server's own copy never stands in.
    let mut set: Vec<String> = Vec::new();
    let mut removed: Vec<&str> = Vec::new();
    for (k, v) in location {
        match v {
            Some(v) => set.push(format!("{k}={}", mux_value(v)?)),
            None => removed.push(k),
        }
    }
    let mut args: Vec<String> = [
        "new-session",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-s",
        name,
        "-c",
        folder,
        "-e",
        &env,
        "-e",
        &state,
    ]
    .into_iter()
    .map(String::from)
    .collect();
    for e in &set {
        args.extend(["-e".to_string(), e.clone()]);
    }
    for word in [
        standby.line(),
        ";",
        "set-option",
        "-t",
        &target,
        "@swarm-session",
        core,
        ";",
        "set-option",
        "-t",
        &target,
        "destroy-unattached",
        "off",
        ";",
        "set-option",
        "-w",
        "-t",
        &target,
        "remain-on-exit",
        "off",
        ";",
        "set-option",
        "-p",
        "-t",
        &target,
        "@swarm-nonce",
        nonce,
    ] {
        args.push(word.to_string());
    }
    for k in removed {
        args.extend([";", "set-environment", "-t", &target, "-r", k].map(String::from));
    }
    Ok(args.into_iter().map(OsString::from).collect())
}

/// The first pane's id from `create_first`'s output: one line holding `%` and digits, or None.
pub fn pane_of(out: &[u8], windows: bool) -> Option<String> {
    let body = line(out, windows)?;
    let pane = std::str::from_utf8(body).ok()?;
    crate::session::panes::pane_id(pane).then(|| pane.to_string())
}

/// The swap of the first pane to the board: the guarded refresh, which respawns `pane` with `board` only while its
/// whole start command is the standby's report and its token is `nonce`. A person who typed into the pane or replaced
/// it in the meantime is never overwritten.
pub fn swap(
    pane: &str,
    standby: &Launch,
    nonce: &str,
    board: &Launch,
) -> Result<Vec<String>, crate::session::panes::Refused> {
    crate::session::panes::refresh(pane, standby, nonce, board)
}

/// The check after the swap: the guard of the board's own launch on `pane`, evaluated inside the server.
pub fn took(pane: &str, board: &Launch, nonce: &str) -> Option<Vec<OsString>> {
    if !crate::session::panes::pane_id(pane) {
        return None;
    }
    let guard = crate::session::quote::guard(board.line(), nonce)?;
    Some(
        ["display-message", "-p", "-t", pane, &guard]
            .iter()
            .map(OsString::from)
            .collect(),
    )
}

/// Whether `took`'s output says the swap took: exactly `1` on its one line.
pub fn swap_took(out: &[u8], windows: bool) -> bool {
    line(out, windows) == Some(b"1")
}

/// `attach-session` of exactly `name` (a client outside the server), with `-E`: update-environment is not applied, so
/// the client's environment never puts back, or removes, the HC_SESSION the scrub left.
pub fn attach(name: &str) -> Vec<OsString> {
    ["attach-session", "-E", "-t", &format!("={name}")]
        .iter()
        .map(OsString::from)
        .collect()
}

/// `switch-client` to exactly `name` (a client already on the server), with `-E` as `attach`.
pub fn switch(name: &str) -> Vec<OsString> {
    ["switch-client", "-E", "-t", &format!("={name}")]
        .iter()
        .map(OsString::from)
        .collect()
}

/// The running server's own socket path (`#{socket_path}`): for a default server named by label, the path written into
/// its board's spec, which `mark` then compares with what its pane was given.
pub fn socket_path() -> Vec<OsString> {
    ["display-message", "-p", "#{socket_path}"]
        .iter()
        .map(OsString::from)
        .collect()
}

/// The probe of one session, compared inside the server: two bytes, whether a session is named exactly `name`
/// (`#{session_name}` against the literal, so `=en:` never answers for `eng` and a client's name never does) and
/// whether its effective `@swarm-session` is exactly `core`. Nothing the client prints is compared here: a C-locale
/// client without `-u` rewrites a tab or drops a zero-width character in what it prints, but the comparison is made
/// before printing (tmux 3.8, tmux 3.2a and rmux 0.10, measured). The effective value includes a global mark, so
/// `mark` must also find a local one. None when the name or the core is not one: neither needs a format escape then.
pub fn probe(name: &str, core: &str) -> Option<Vec<OsString>> {
    if crate::session::check_name(name).is_err() || !crate::session::is_core_name(core) {
        return None;
    }
    let format = format!("#{{==:#{{session_name}},{name}}}#{{==:#{{@swarm-session}},{core}}}");
    Some(
        ["display-message", "-p", "-t", &format!("={name}:"), &format]
            .iter()
            .map(OsString::from)
            .collect(),
    )
}

/// `probe` for the session pane `pane` is in (the board's own pane): the same two bytes, compared inside the server.
pub fn probe_pane(pane: &str, name: &str, core: &str) -> Option<Vec<OsString>> {
    if !crate::session::panes::pane_id(pane) {
        return None;
    }
    let mut args = probe(name, core)?;
    args[3] = pane.into();
    Some(args)
}

/// `mark` read through `pane`: the mark of the session that pane is in (a pane target resolves its session; tmux 3.8,
/// tmux 3.2a and rmux 0.10, measured), never a global one.
pub fn mark_pane(pane: &str) -> Option<Vec<OsString>> {
    crate::session::panes::pane_id(pane).then(|| {
        ["show-options", "-q", "-v", "-t", pane, "@swarm-session"]
            .iter()
            .map(OsString::from)
            .collect()
    })
}

/// The session's own `@swarm-session`: no `-g` and no `-A`, so a global mark never shows (on tmux 3.8, tmux 3.2a and
/// rmux 0.10 `#{@swarm-session}` shows a global one in every session; this is empty there, measured); `-q`, so an
/// unset mark is empty, not an error. Only whether it is empty is used: its bytes are compared by `probe`.
pub fn mark(name: &str) -> Vec<OsString> {
    [
        "show-options",
        "-q",
        "-v",
        "-t",
        &format!("={name}:"),
        "@swarm-session",
    ]
    .iter()
    .map(OsString::from)
    .collect()
}

const UNREADABLE_PROBE: &str = "the multiplexer's answer about the session is not readable";

/// `(exists, ours)` from `probe`'s output and `mark`'s (None: the call failed). It exists only when the probe says the
/// name matched; it is ours only when, besides, the server matched its core AND its local mark is set (not empty).
/// A probe that is not exactly two bytes of `0`/`1` and its line end (CRLF only on a Windows server) is refused,
/// never read as absent.
pub fn lookup(
    probe_out: Option<&[u8]>,
    mark_out: Option<&[u8]>,
    windows: bool,
) -> Result<(bool, bool), &'static str> {
    let body = probe_out
        .and_then(|out| line(out, windows))
        .ok_or(UNREADABLE_PROBE)?;
    let [named, matched] = body else {
        return Err(UNREADABLE_PROBE);
    };
    if ![named, matched].iter().all(|b| matches!(b, b'0' | b'1')) {
        return Err(UNREADABLE_PROBE);
    }
    if *named == b'0' {
        return Ok((false, false));
    }
    let local = mark_out
        .and_then(|out| {
            if out.is_empty() {
                Some(&out[..0])
            } else {
                line(out, windows)
            }
        })
        .is_some_and(|value| !value.is_empty());
    Ok((true, *matched == b'1' && local))
}

/// The one line `out` holds, without its line end (`\n`, or CRLF on a Windows server): None when it holds anything
/// else.
fn line(out: &[u8], windows: bool) -> Option<&[u8]> {
    let body = out.strip_suffix(b"\n")?;
    let body = match body.strip_suffix(b"\r") {
        Some(rest) if windows => rest,
        _ => body,
    };
    (!body.contains(&b'\n')).then_some(body)
}

/// The listings the scrub of one scope reads: globally (`None`) or session `name`'s, the plain variables and then the
/// hidden ones (`-h`), which a plain listing never shows (tmux 3.8, tmux 3.2a and rmux 0.10, measured). `-u` unsets
/// a hidden variable as it does a plain one.
pub fn listings(session: Option<&str>) -> [Vec<OsString>; 2] {
    let os = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
    match session {
        None => [
            os(&["show-environment", "-g"]),
            os(&["show-environment", "-g", "-h"]),
        ],
        Some(name) => {
            let target = format!("={name}:");
            [
                os(&["show-environment", "-t", &target]),
                os(&["show-environment", "-h", "-t", &target]),
            ]
        }
    }
}

/// Whether `name` is one of hc's variables, as `windows` has names: any case there, exact bytes elsewhere.
fn is_hc(name: &[u8], windows: bool) -> bool {
    name.get(..3).is_some_and(|p| {
        if windows {
            p.eq_ignore_ascii_case(b"HC_")
        } else {
            p == b"HC_"
        }
    })
}

/// The `HC_*` variables of a `show-environment` listing, as bytes (`NAME=value`, or `-NAME` for one marked removed,
/// which has no value). A name is kept as its bytes, so `scrub` sees exactly what the listing held. A CR ends a line
/// only in a Windows listing (`windows`), where lines end in CRLF.
///
/// Only a listing of zero bytes is empty. Refused whole, naming the line, when any line is not `-NAME` or `NAME=value`
/// with NAME in `[A-Za-z0-9_]` (a blank line included), or the last line has no line end (a cut listing): a newline
/// in a name (`HC_A\nB=x`, which rmux lists raw as two lines, measured) must never pass as variables it is not.
pub fn hc_vars(listing: &[u8], windows: bool) -> Result<Vec<(OsString, Option<OsString>)>, String> {
    let mut out: Vec<(OsString, Option<OsString>)> = Vec::new();
    if listing.is_empty() {
        return Ok(out);
    }
    let Some(body) = listing.strip_suffix(b"\n") else {
        return Err(not_a_line(listing.split(|&b| b == b'\n').count()));
    };
    for (at, line) in body.split(|&b| b == b'\n').enumerate() {
        let n = at + 1;
        // Only a Windows listing ends its lines in CRLF; elsewhere a CR is a byte of the line.
        let line = match line.strip_suffix(b"\r") {
            Some(rest) if windows => rest,
            _ => line,
        };
        let (name, value) = match line.strip_prefix(b"-") {
            Some(name) => (name, None),
            None => match line.iter().position(|&b| b == b'=') {
                Some(at) => (&line[..at], Some(&line[at + 1..])),
                None => return Err(not_a_line(n)),
            },
        };
        if name.is_empty() || !name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
            return Err(not_a_line(n));
        }
        if is_hc(name, windows) && !out.iter().any(|(n, _)| n.as_encoded_bytes() == name) {
            out.push((os(name), value.map(os)));
        }
    }
    out.sort();
    Ok(out)
}

/// Why a listing was refused: its line `n` (from 1), never its bytes, which may hold anything.
fn not_a_line(n: usize) -> String {
    format!(
        "environment listing line {n} is not -NAME or NAME=value with NAME in A-Z, a-z, 0-9 and _, so no HC_ \
         variable was scrubbed"
    )
}

fn os(bytes: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(bytes).to_os_string()
    }
    #[cfg(not(unix))]
    {
        String::from_utf8_lossy(bytes).into_owned().into()
    }
}

const BAD_NAME: &str =
    "an HC_ variable name holds a byte outside A-Z, a-z, 0-9 and _, so nothing was scrubbed";

/// One command sequence that unsets every one of `vars`: globally (`None`), or in session `name`
/// (`Some((name, core))`), where the same sequence then sets that session's `HC_SESSION` to the registration's
/// `core`. Nothing is kept by its value, so no value (a CR in it, or one cut at a newline) passes as the core.
/// Refused whole, before any command is built, when a variable's name holds a byte outside `[A-Za-z0-9_]` (the
/// multiplexer would read `HC_SCOPE;` as the end of a command), or the session or the core is not one. Each name is
/// unset as `hc_vars` listed it, so the OS's name case (`_windows`) no longer changes the sequence.
pub fn scrub(
    vars: &[(OsString, Option<OsString>)],
    session: Option<(&str, &str)>,
    _windows: bool,
) -> Result<Vec<OsString>, String> {
    if vars.iter().any(|(n, _)| {
        !n.as_encoded_bytes()
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    }) {
        return Err(BAD_NAME.into());
    }
    if let Some((name, core)) = session {
        if name != crate::session::DEFAULT && crate::session::check_name(name).is_err() {
            return Err("the session to scrub is not a session name".into());
        }
        if !crate::session::is_core_name(core) {
            return Err("the core to set is not a session's core".into());
        }
    }
    let target = session.map(|(s, _)| format!("={s}:"));
    let mut out: Vec<OsString> = Vec::new();
    let mut command = |args: Vec<OsString>| {
        if !out.is_empty() {
            out.push(";".into());
        }
        out.push("set-environment".into());
        match &target {
            Some(t) => out.extend(["-t".into(), t.into()]),
            None => out.push("-g".into()),
        }
        out.extend(args);
    };
    for (n, _) in vars {
        command(vec!["-u".into(), n.clone()]);
    }
    if let Some((_, core)) = session {
        command(vec!["HC_SESSION".into(), core.into()]);
    }
    Ok(out)
}

/// The proof that `name` exists in a scope under exactly its bytes: `show-environment` of that name alone, which
/// exits 0 for a variable of that name (plain, hidden or marked removed) and 1 for any other, a name the client
/// rewrote in its listing included (a tab printed as `_` without `-u`; tmux 3.8, tmux 3.2a and rmux 0.10, measured).
/// The client sends the name as argv bytes, so the server compares them.
pub fn exists(
    session: Option<&str>,
    hidden: bool,
    name: impl AsRef<std::ffi::OsStr>,
) -> Vec<OsString> {
    let mut out: Vec<OsString> = vec!["show-environment".into()];
    if session.is_none() {
        out.push("-g".into());
    }
    if hidden {
        out.push("-h".into());
    }
    if let Some(s) = session {
        out.extend(["-t".into(), format!("={s}:").into()]);
    }
    out.push(name.as_ref().to_os_string());
    out
}

/// The whole scrub of one scope (globally, or `Some((name, core))` for a session), through `run` (a call's exit code
/// and stdout; None when it did not run): both listings read and parsed, every HC_ name each gives proven to exist
/// under exactly its bytes (`exists`), then the one sequence that unsets them (and sets the session's core). Refused
/// whole, before anything is unset, when a listing cannot be read or parsed, or a name does not exist as listed.
pub fn scrub_scope(
    session: Option<(&str, &str)>,
    windows: bool,
    mut run: impl FnMut(&[OsString]) -> Option<(i32, Vec<u8>)>,
) -> Result<Vec<OsString>, String> {
    let scope = session.map(|(s, _)| s);
    let mut vars: Vec<(OsString, Option<OsString>)> = Vec::new();
    for (hidden, listing) in [false, true].into_iter().zip(listings(scope)) {
        let out = match run(&listing) {
            Some((0, out)) => out,
            _ => {
                return Err(
                    "an environment listing could not be read, so nothing was scrubbed".into(),
                );
            }
        };
        for (name, value) in hc_vars(&out, windows)? {
            if !matches!(run(&exists(scope, hidden, &name)), Some((0, _))) {
                return Err(format!(
                    "the listed variable {} does not exist under that name, so nothing was scrubbed",
                    name.to_string_lossy()
                ));
            }
            if !vars.iter().any(|(n, _)| *n == name) {
                vars.push((name, value));
            }
        }
    }
    vars.sort();
    scrub(&vars, session, windows)
}

/// What `open` does with the multiplexer session of a registered name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// None of that name: make it.
    Create,
    /// Ours, on this server: attach or switch to it.
    Ours,
    /// Refused, with why: a session of that name that is not marked ours, or ours on another server.
    Refused(&'static str),
}

/// From `lookup` of the session's name and registered core (`exists`, `marked`), and whether this server is the one
/// the registry records for it (`same_server`; true when nothing is recorded yet).
pub fn found((exists, marked): (bool, bool), same_server: bool) -> Found {
    match (exists, marked, same_server) {
        (false, _, true) => Found::Create,
        (false, _, false) => Found::Refused("that session lives on another multiplexer server"),
        (true, false, _) => Found::Refused("a session of that name is not one of ours"),
        (true, true, false) => Found::Refused("that session lives on another multiplexer server"),
        (true, true, true) => Found::Ours,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(v: &[OsString]) -> Vec<&str> {
        v.iter().map(|a| a.to_str().unwrap()).collect()
    }

    #[test]
    fn the_mark_is_read_from_the_session_alone() {
        assert_eq!(
            strs(&mark("eng")),
            ["show-options", "-q", "-v", "-t", "=eng:", "@swarm-session"]
        );
        let c = create_first(
            "eng",
            "sw-0123abcd",
            &abs("/w"),
            &abs("/s"),
            &inert(),
            NONCE,
            &[],
        )
        .unwrap();
        assert!(
            strs(&c)
                .windows(5)
                .any(|w| w == ["set-option", "-t", "=eng:", "@swarm-session", "sw-0123abcd"]),
            "the mark is the core: {c:?}"
        );
    }

    const NONCE: &str = "swn-0123456789abcdef0123456789abcdef";

    /// An absolute folder on this OS: `/w` on Unix, `C:\w` on Windows.
    fn abs(unix: &str) -> String {
        if cfg!(windows) {
            format!("C:{}", unix.replace('/', "\\"))
        } else {
            unix.to_string()
        }
    }

    fn inert() -> Launch {
        Launch::new(&["/x/mux-agent", "standby"], false).unwrap()
    }

    // The first pane runs mux-agent's own bounded standby, never a shell: the session, its mark, its first window's
    // `remain-on-exit off` and the pane's token are set in one sequence, which reports the pane id alone.
    #[test]
    fn the_first_pane_is_an_inert_standby_with_its_token_in_one_sequence() {
        let (folder, state) = (abs("/w/web app"), abs("/s"));
        let state_env = format!("MUX_AGENTS_STATE={state}");
        let c = create_first("eng", "sw-0123abcd", &folder, &state, &inert(), NONCE, &[]).unwrap();
        let c = strs(&c);
        assert_eq!(
            &c[..15],
            [
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-s",
                "eng",
                "-c",
                folder.as_str(),
                "-e",
                "HC_SESSION=sw-0123abcd",
                "-e",
                state_env.as_str(),
                inert().line(),
                ";"
            ]
        );
        for want in [
            &["set-option", "-t", "=eng:", "@swarm-session", "sw-0123abcd"][..],
            &["set-option", "-t", "=eng:", "destroy-unattached", "off"],
            &["set-option", "-w", "-t", "=eng:", "remain-on-exit", "off"],
            &["set-option", "-p", "-t", "=eng:", "@swarm-nonce", NONCE],
        ] {
            assert!(
                c.windows(want.len()).any(|w| w == want),
                "{want:?} in {c:?}"
            );
        }
        assert!(
            create_first(
                "eng",
                "sw-0123abcd",
                &abs("/w"),
                &abs("/s"),
                &inert(),
                "swn-x",
                &[]
            )
            .is_err()
        );
        assert!(
            create_first(
                "Eng",
                "sw-0123abcd",
                &abs("/w"),
                &abs("/s"),
                &inert(),
                NONCE,
                &[]
            )
            .is_err()
        );
        assert!(create_first("eng", "sw-1", &abs("/w"), &abs("/s"), &inert(), NONCE, &[]).is_err());
        assert!(
            create_first(
                "eng",
                "sw-0123abcd",
                "w/x",
                &abs("/s"),
                &inert(),
                NONCE,
                &[]
            )
            .is_err()
        );
        assert!(create_first("eng", "sw-0123abcd", &abs("/w"), "s", &inert(), NONCE, &[]).is_err());
    }

    // The folder and the state root are free values: each goes through `quote::mux_value`, so a `#` (a tmux format),
    // a `;` or a control byte refuses the whole sequence, with that value's reason, before anything is built.
    #[test]
    fn a_folder_tmux_would_read_as_a_format_refuses_the_create() {
        let st = abs("/s");
        for (bad, why) in [
            ("/w/#{pid}", crate::session::quote::HAS_HASH),
            ("/w/#(echo x)", crate::session::quote::HAS_HASH),
            ("/w/a;b", crate::session::quote::HAS_SEMICOLON),
            ("/w/a\nb", crate::session::quote::HAS_CONTROL),
        ] {
            assert_eq!(
                create_first("eng", "sw-0123abcd", &abs(bad), &st, &inert(), NONCE, &[]),
                Err(why),
                "{bad:?}"
            );
        }
        assert_eq!(
            create_first(
                "eng",
                "sw-0123abcd",
                &abs("/w"),
                &abs("/s#x"),
                &inert(),
                NONCE,
                &[]
            ),
            Err(crate::session::quote::HAS_HASH)
        );
        assert!(
            create_first(
                "eng",
                "sw-0123abcd",
                &abs("/w/a b"),
                &st,
                &inert(),
                NONCE,
                &[]
            )
            .is_ok()
        );
    }

    // Item 6: the session carries exactly the opener's values of the variables its core's endpoint is derived from,
    // so a board in it reaches that core: each one set is passed with `-e`, each one unset is unset in the session
    // (the server's own copy never stands in). Two openers with two runtime folders give two sessions, each its own.
    #[test]
    fn the_session_carries_the_openers_core_location() {
        for run in ["/r/one", "/r/two"] {
            let loc = [
                ("XDG_RUNTIME_DIR", Some(abs(run))),
                ("HOME", Some(abs("/h"))),
            ];
            let c = create_first(
                "eng",
                "sw-0123abcd",
                &abs("/w"),
                &abs("/s"),
                &inert(),
                NONCE,
                &loc,
            )
            .unwrap();
            let c = strs(&c);
            let at = c.iter().position(|a| *a == ";").unwrap();
            let want = format!("XDG_RUNTIME_DIR={}", abs(run));
            assert!(
                c[..at].windows(2).any(|w| w == ["-e", want.as_str()]),
                "{c:?}"
            );
            assert!(
                !c.iter()
                    .any(|a| a.contains("XDG_RUNTIME_DIR") && !a.ends_with(&abs(run))),
                "{c:?}"
            );
        }
        let loc = [("XDG_RUNTIME_DIR", None), ("HOME", Some(abs("/h")))];
        let c = create_first(
            "eng",
            "sw-0123abcd",
            &abs("/w"),
            &abs("/s"),
            &inert(),
            NONCE,
            &loc,
        )
        .unwrap();
        let c = strs(&c);
        assert!(
            c.windows(5)
                .any(|w| w == ["set-environment", "-t", "=eng:", "-r", "XDG_RUNTIME_DIR"]),
            "{c:?}"
        );
        // A location value that cannot reach the multiplexer safely refuses.
        let loc = [("HOME", Some(abs("/h#x")))];
        assert!(
            create_first(
                "eng",
                "sw-0123abcd",
                &abs("/w"),
                &abs("/s"),
                &inert(),
                NONCE,
                &loc
            )
            .is_err()
        );
    }

    // The pane id `-P` printed is only a target: `%` and digits on its one line, or nothing.
    #[test]
    fn the_first_pane_id_is_one_line_of_a_pane_id() {
        assert_eq!(pane_of(b"%12\n", false).as_deref(), Some("%12"));
        assert_eq!(pane_of(b"%12\r\n", true).as_deref(), Some("%12"));
        for bad in [
            &b""[..],
            b"\n",
            b"%\n",
            b"%1x\n",
            b"%1\n%2\n",
            b"%1",
            b"%12\r\n",
        ] {
            assert_eq!(pane_of(bad, false), None, "{bad:?}");
        }
    }

    // The swap to the board is the guarded refresh (the inert launch and its token, or nothing runs), and it took only
    // when the pane's guard for the board's own launch is then exactly `1`.
    #[test]
    fn the_swap_is_guarded_and_checked_inside_the_server() {
        let board =
            Launch::new(&["/x/mux-agent", "mark", NONCE, "/s/specs/a.json"], false).unwrap();
        let swap = swap("%3", &inert(), NONCE, &board).unwrap();
        assert_eq!(
            swap,
            crate::session::panes::refresh("%3", &inert(), NONCE, &board).unwrap()
        );
        let check = took("%3", &board, NONCE).unwrap();
        assert_eq!(
            strs(&check),
            [
                "display-message",
                "-p",
                "-t",
                "%3",
                crate::session::quote::guard(board.line(), NONCE)
                    .unwrap()
                    .as_str()
            ]
        );
        assert!(swap_took(b"1\n", false));
        for no in [&b"0\n"[..], b"", b"1", b"11\n", b"1\r\n"] {
            assert!(!swap_took(no, false), "{no:?}");
        }
        assert!(swap_took(b"1\r\n", true));
    }

    #[test]
    fn attach_and_switch_name_the_session_exactly() {
        // A session target as `up`'s switch names one (`=<name>`, live-tested there): exact, never a prefix.
        // `-E`: the client's environment is never copied into the session (update-environment would put back, or
        // remove, the HC_SESSION the scrub left).
        assert_eq!(strs(&attach("eng")), ["attach-session", "-E", "-t", "=eng"]);
        assert_eq!(strs(&switch("eng")), ["switch-client", "-E", "-t", "=eng"]);
    }

    // The standby process waits its whole bound on the clock, once, then exits 0 by itself.
    #[test]
    fn the_standby_waits_its_bound_and_ends_by_itself() {
        let fakes = crate::testing::Fakes::default();
        let ctx = fakes.ctx();
        assert_eq!(
            standby_main(&["standby".into()], ctx.clock.as_ref()),
            Some(0)
        );
        assert_eq!(fakes.slept(), [STANDBY.as_millis() as u64]);
        assert_eq!(standby_main(&["board".into()], ctx.clock.as_ref()), None);
        assert_eq!(
            fakes.slept().len(),
            1,
            "a call that is not the standby slept"
        );
    }

    // The standby: `standby` alone, never longer than its limit, and nothing else is it.
    #[test]
    fn the_standby_is_bounded() {
        assert!(STANDBY < std::time::Duration::from_secs(30));
        assert!(is_standby(&["standby".to_string()]));
        assert!(!is_standby(&["standby".to_string(), "x".to_string()]));
        assert!(!is_standby(&["board".to_string()]));
    }

    const CORE: &str = "sw-0123abcd";

    // The scrub reads both listings of a scope, the plain one and the hidden one (`-h`): a hidden HC_* is unset too.
    #[test]
    fn the_scrub_lists_plain_and_hidden_variables() {
        let global = listings(None);
        let got: Vec<Vec<&str>> = global.iter().map(|l| strs(l)).collect();
        assert_eq!(
            got,
            [
                vec!["show-environment", "-g"],
                vec!["show-environment", "-g", "-h"]
            ]
        );
        let session = listings(Some("eng"));
        let got: Vec<Vec<&str>> = session.iter().map(|l| strs(l)).collect();
        assert_eq!(
            got,
            [
                vec!["show-environment", "-t", "=eng:"],
                vec!["show-environment", "-h", "-t", "=eng:"]
            ]
        );
    }

    #[test]
    fn every_hc_variable_is_scrubbed_globally() {
        let listing = b"PATH=/bin\nHC_SCOPE=x\nHC_TERMINAL_ID=t1\n-HC_SOCKET\nHC_SESSION=sw-1\nXHC_A=1\nHC_SCOPE=y\n";
        let vars = hc_vars(listing, false).unwrap();
        let names: Vec<&str> = vars.iter().map(|(n, _)| n.to_str().unwrap()).collect();
        assert_eq!(
            names,
            ["HC_SCOPE", "HC_SESSION", "HC_SOCKET", "HC_TERMINAL_ID"]
        );
        assert_eq!(
            strs(&scrub(&vars, None, false).unwrap()),
            [
                "set-environment",
                "-g",
                "-u",
                "HC_SCOPE",
                ";",
                "set-environment",
                "-g",
                "-u",
                "HC_SESSION",
                ";",
                "set-environment",
                "-g",
                "-u",
                "HC_SOCKET",
                ";",
                "set-environment",
                "-g",
                "-u",
                "HC_TERMINAL_ID",
            ]
        );
        assert!(scrub(&[], None, false).unwrap().is_empty());
        // Exact bytes on Unix: lower case is not hc's there.
        assert!(hc_vars(b"hc_scope=x\n", false).unwrap().is_empty());
    }

    // The session scrub keeps nothing by its value: every HC_* goes, HC_SESSION included, and the same sequence
    // then sets the registration's core. A value with a CR, or one cut at a newline, can never pass as the core.
    #[test]
    fn the_session_scrub_unsets_every_hc_variable_then_sets_its_core() {
        let ours = hc_vars(b"HC_SESSION=sw-0123abcd\nHC_SCOPE=x\n", false).unwrap();
        assert_eq!(
            strs(&scrub(&ours, Some(("eng", "sw-0123abcd")), false).unwrap()),
            [
                "set-environment",
                "-t",
                "=eng:",
                "-u",
                "HC_SCOPE",
                ";",
                "set-environment",
                "-t",
                "=eng:",
                "-u",
                "HC_SESSION",
                ";",
                "set-environment",
                "-t",
                "=eng:",
                "HC_SESSION",
                "sw-0123abcd",
            ]
        );
        // Nothing to unset: the core is set all the same.
        assert_eq!(
            strs(&scrub(&[], Some(("eng", "sw-0123abcd")), false).unwrap()),
            [
                "set-environment",
                "-t",
                "=eng:",
                "HC_SESSION",
                "sw-0123abcd"
            ]
        );
        // A CR is a byte of the value on Unix: never stripped, and the variable is unset and set again.
        let cr = hc_vars(b"HC_SESSION=sw-0123abcd\r\n", false).unwrap();
        assert_eq!(cr, [("HC_SESSION".into(), Some("sw-0123abcd\r".into()))]);
        let s = scrub(&cr, Some(("eng", "sw-0123abcd")), false).unwrap();
        assert!(
            strs(&s)
                .windows(4)
                .any(|w| w == ["-t", "=eng:", "-u", "HC_SESSION"]),
            "{s:?}"
        );
        // Windows: any case is hc's and is unset by its own name; its listing's CRLF is the line end.
        let win = hc_vars(b"hc_session=sw-1\r\nHc_Scope=x\r\nPATH=/x\r\n", true).unwrap();
        assert_eq!(
            win,
            [
                ("Hc_Scope".into(), Some("x".into())),
                ("hc_session".into(), Some("sw-1".into()))
            ]
        );
        let s = scrub(&win, Some(("eng", "sw-0123abcd")), true).unwrap();
        let s = strs(&s);
        assert_eq!(s.iter().filter(|a| **a == "-u").count(), 2);
        assert_eq!(
            s[s.len() - 5..],
            [
                "set-environment",
                "-t",
                "=eng:",
                "HC_SESSION",
                "sw-0123abcd"
            ]
        );
        // Only a registration's core, and only a session's name, is ever set.
        assert!(scrub(&[], Some(("eng", "sw-1;")), false).is_err());
        assert!(scrub(&[], Some(("eng;", "sw-0123abcd")), false).is_err());
    }

    // A name the multiplexer could read as more than a name (`HC_SCOPE;` ends a command there) refuses the whole
    // scrub, with a message that does not echo the name: no half scrub is ever built.
    #[test]
    fn a_name_with_a_byte_outside_the_name_set_refuses_the_scrub() {
        for listing in [
            &b"HC_A=1\nHC_SCOPE;=x\n"[..],
            b"HC_A=1\nHC_SCOPE x=1\n",
            b"HC_A=1\n-HC_SOCKET;\n",
            b"HC_A=1\nHC_X\r=1\n",
            b"HC_A=1\nHC_\xff=1\n",
            b"HC_A=1\nHC_{x}=1\n",
        ] {
            for session in [None, Some(("eng", "sw-0123abcd"))] {
                let why = hc_vars(listing, false)
                    .and_then(|vars| scrub(&vars, session, false))
                    .unwrap_err();
                assert!(why.contains("HC_"), "{why}");
                assert!(
                    why.is_ascii() && !why.contains(';') && !why.contains('\r'),
                    "{why:?}"
                );
            }
        }
        assert!(scrub(&hc_vars(b"HC_A_9z=1\n", false).unwrap(), None, false).is_ok());
        // A name scrub is given directly is checked there too.
        let bad = [(OsString::from("HC_SCOPE;"), None)];
        assert!(scrub(&bad, None, false).is_err());
    }

    // A listing line that is not `-NAME` or `NAME=value` with NAME in [A-Za-z0-9_] refuses the whole scrub: a newline
    // in a name (`HC_A\nB=x`, which rmux lists raw as two lines) must never pass as two variables, one of them `HC_A`.
    #[test]
    fn a_listing_line_that_is_no_variable_refuses_the_scrub() {
        for listing in [
            &b"PATH=/bin\nHC_A\nB=x\n"[..],
            b"HC_A=1\n\nPATH=/bin\n",
            b"\n",
            b"HC_A=1\n=x\n",
            b"HC_A=1\n-\n",
            b"HC_A=1\nA B=1\n",
            b"HC_A=1\nX;=1\n",
        ] {
            assert!(
                hc_vars(listing, false).is_err(),
                "{:?}",
                String::from_utf8_lossy(listing)
            );
        }
        assert_eq!(
            hc_vars(b"PATH=/bin\n-HC_B\nHC_A=x=y\n", false).unwrap(),
            [("HC_A".into(), Some("x=y".into())), ("HC_B".into(), None)]
        );
        assert!(hc_vars(b"", false).unwrap().is_empty());
        assert!(hc_vars(b"HC_A=1\r\n", true).unwrap().len() == 1);
    }

    // The lookup is decided inside the server: one probe prints two bytes, whether a session is named exactly `name`
    // and whether its `@swarm-session` (inherited or not) is exactly `core`; the session-local mark must also be set.
    // Measured on tmux 3.8, tmux 3.2a and rmux 0.10 from a C-locale client with and without -u.
    #[test]
    fn the_probe_compares_the_name_and_the_core_inside_the_server() {
        assert_eq!(
            strs(&probe("eng", CORE).unwrap()),
            [
                "display-message",
                "-p",
                "-t",
                "=eng:",
                "#{==:#{session_name},eng}#{==:#{@swarm-session},sw-0123abcd}"
            ]
        );
        assert!(probe("Eng", CORE).is_none());
        assert!(probe("eng", "sw-1;x").is_none());
    }

    // The board's own pane: the same two bytes, evaluated for the session that pane is in, and that session's own mark
    // read through the pane (show-options of a pane target resolves its session; measured on all three).
    #[test]
    fn the_pane_probe_asks_about_the_session_the_pane_is_in() {
        assert_eq!(
            strs(&probe_pane("%4", "eng", CORE).unwrap()),
            [
                "display-message",
                "-p",
                "-t",
                "%4",
                "#{==:#{session_name},eng}#{==:#{@swarm-session},sw-0123abcd}"
            ]
        );
        assert_eq!(
            strs(&mark_pane("%4").unwrap()),
            ["show-options", "-q", "-v", "-t", "%4", "@swarm-session"]
        );
        assert!(probe_pane("eng", "eng", CORE).is_none());
        assert!(probe_pane("%4", "Eng", CORE).is_none());
        assert!(mark_pane("=eng:").is_none());
    }

    #[test]
    fn a_session_is_ours_only_with_a_local_mark_and_the_core_matched_in_the_server() {
        let mark = Some(&b"sw-0123abcd\n"[..]);
        assert_eq!(lookup(Some(b"11\n"), mark, false), Ok((true, true)));
        assert_eq!(lookup(Some(b"00\n"), None, false), Ok((false, false)));
        // No session: whatever a global mark says.
        assert_eq!(lookup(Some(b"01\n"), mark, false), Ok((false, false)));
        // The global mark set to the core itself, no local mark: the server's comparison holds, the local read is empty.
        assert_eq!(lookup(Some(b"11\n"), Some(b""), false), Ok((true, false)));
        assert_eq!(lookup(Some(b"11\n"), Some(b"\n"), false), Ok((true, false)));
        // A local mark of the core and a zero-width space: a C-locale client without -u prints it as the core, the
        // server's comparison does not hold.
        assert_eq!(lookup(Some(b"10\n"), mark, false), Ok((true, false)));
        // The mark could not be read: not ours.
        assert_eq!(lookup(Some(b"11\n"), None, false), Ok((true, false)));
        // Anything else is unreadable: refused, never read as absent.
        for bad in [
            &b""[..],
            b"\n",
            b"1\n",
            b"11",
            b"111\n",
            b"1 1\n",
            b"11\r\n",
            b"x1\n",
            b"11\n11\n",
        ] {
            assert!(lookup(Some(bad), mark, false).is_err(), "{bad:?}");
        }
        assert!(lookup(None, mark, false).is_err());
        // A Windows server ends its line in CRLF.
        assert_eq!(lookup(Some(b"11\r\n"), mark, true), Ok((true, true)));
    }

    // Each HC_ name a listing gives is proven to exist under exactly those bytes before anything is unset: a name the
    // client rewrote (a tab printed as `_` without -u) does not exist, so the whole scrub is refused, naming it.
    #[test]
    fn every_listed_name_must_exist_exactly_or_nothing_is_scrubbed() {
        assert_eq!(
            strs(&exists(None, false, "HC_A")),
            ["show-environment", "-g", "HC_A"]
        );
        assert_eq!(
            strs(&exists(None, true, "HC_A")),
            ["show-environment", "-g", "-h", "HC_A"]
        );
        assert_eq!(
            strs(&exists(Some("eng"), true, "HC_A")),
            ["show-environment", "-h", "-t", "=eng:", "HC_A"]
        );
        // A fake server: its plain and hidden listings, and the names that exist.
        let server =
            |plain: &'static [u8], hidden: &'static [u8], real: &'static [&'static str]| {
                move |args: &[OsString]| -> Option<(i32, Vec<u8>)> {
                    let a = strs(args);
                    let listing = !a.last().unwrap().starts_with("HC_");
                    if listing {
                        let h = a.contains(&"-h");
                        return Some((0, if h { hidden } else { plain }.to_vec()));
                    }
                    let name = *a.last().unwrap();
                    Some(if real.contains(&name) {
                        (0, Vec::new())
                    } else {
                        (1, b"unknown variable".to_vec())
                    })
                }
            };
        let ok = scrub_scope(
            None,
            false,
            server(b"PATH=/bin\nHC_A=1\n", b"HC_H=2\n", &["HC_A", "HC_H"]),
        )
        .unwrap();
        assert_eq!(
            strs(&ok),
            [
                "set-environment",
                "-g",
                "-u",
                "HC_A",
                ";",
                "set-environment",
                "-g",
                "-u",
                "HC_H"
            ]
        );
        // `HC_A\tB` listed as `HC_A_B` by a C-locale client: that name does not exist.
        let why =
            scrub_scope(None, false, server(b"HC_A_B=x\nHC_OK=v\n", b"", &["HC_OK"])).unwrap_err();
        assert!(why.contains("HC_A_B"), "{why}");
        // The session scrub sets its core after the unsets, once every name is proven.
        let s = scrub_scope(
            Some(("eng", CORE)),
            false,
            server(b"HC_SESSION=sw-1\n", b"", &["HC_SESSION"]),
        )
        .unwrap();
        assert_eq!(&strs(&s)[s.len() - 2..], ["HC_SESSION", "sw-0123abcd"]);
        // A listing that cannot be read refuses.
        let none = |_: &[OsString]| -> Option<(i32, Vec<u8>)> { None };
        assert!(scrub_scope(None, false, none).is_err());
        let failed = |_: &[OsString]| -> Option<(i32, Vec<u8>)> { Some((1, Vec::new())) };
        assert!(scrub_scope(None, false, failed).is_err());
    }

    // Only a zero-byte listing is empty: a blank line matches neither form and refuses, and the refusal names its line.
    #[test]
    fn a_blank_line_refuses_and_the_refusal_names_the_line() {
        assert!(hc_vars(b"\n", false).is_err());
        assert!(hc_vars(b"HC_A=1\n\n", false).is_err());
        assert!(hc_vars(b"\r\n", true).is_err());
        assert!(hc_vars(b"", false).unwrap().is_empty());
        // A listing whose last line has no line end was cut: refused.
        assert!(hc_vars(b"HC_A=1", false).is_err());
        let why = hc_vars(b"PATH=/bin\nHC_A\nB=x\n", false).unwrap_err();
        assert!(why.contains("line 2"), "{why}");
    }

    #[test]
    fn open_takes_only_its_own_session_on_its_own_server() {
        assert_eq!(found((false, false), true), Found::Create);
        assert_eq!(found((true, true), true), Found::Ours);
        assert!(
            matches!(found((true, false), true), Found::Refused(w) if w.contains("not one of ours"))
        );
        assert!(matches!(found((true, true), false), Found::Refused(w) if w.contains("another")));
        assert!(matches!(found((false, false), false), Found::Refused(w) if w.contains("another")));
        // From the probe: no session of that name is made, whatever a global mark says.
        assert_eq!(
            found(lookup(Some(b"01\n"), None, false).unwrap(), true),
            Found::Create
        );
    }
}
