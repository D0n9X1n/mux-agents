//! Repository rules checked over the source text (spec D3: one module starts processes).
//!
//! The rule: outside `#[cfg(test)]` items, `Command::new` and `process::Command` appear only in `src/spawn.rs`.
//! Every `.rs` file under `src/` is scanned except `src/bin/fake-client.rs` (the live tests' stand-in client, built
//! only with the `live` feature). An item is test-only when `#[cfg(test)]` (exactly) stands before it at any depth;
//! the item runs to its first `;` or its matching `}` outside brackets. Comments, strings and char literals are
//! blanked first, so a brace or the name inside them neither counts nor hides code.

use std::path::{Path, PathBuf};

const ALLOWED: &str = "src/spawn.rs";
const EXCLUDED: &str = "src/bin/fake-client.rs";
const NAMES: [&str; 2] = ["Command::new", "process::Command"];

fn ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The byte after a string, raw string or char literal starting at `i`, or none when none starts there.
fn literal_end(b: &[u8], i: usize) -> Option<usize> {
    let at = |k: usize| b.get(k).copied();
    match b[i] {
        b'"' => {
            let mut k = i + 1;
            while k < b.len() && b[k] != b'"' {
                k += if b[k] == b'\\' { 2 } else { 1 };
            }
            Some((k + 1).min(b.len()))
        }
        // r"..", r#".."#, br"..", cr"..", any number of `#`; not the end of an identifier such as `for`. A `b"..",
        // c"..", b'.' prefix needs nothing: the literal is read from its quote.
        b'r' if i == 0
            || !ident(b[i - 1])
            || (matches!(b[i - 1], b'b' | b'c') && (i < 2 || !ident(b[i - 2]))) =>
        {
            let hashes = b[i + 1..].iter().take_while(|&&c| c == b'#').count();
            if at(i + 1 + hashes) != Some(b'"') {
                return None;
            }
            let close: Vec<u8> = std::iter::once(b'"')
                .chain(std::iter::repeat_n(b'#', hashes))
                .collect();
            let body = i + 2 + hashes;
            let end = b[body..]
                .windows(close.len())
                .position(|w| w == close.as_slice())
                .map_or(b.len(), |p| body + p + close.len());
            Some(end)
        }
        // '\n', '\u{..}', '\'' or one char; anything else is a lifetime.
        b'\'' => {
            if at(i + 1) == Some(b'\\') {
                let close = b[i + 3..].iter().position(|&c| c == b'\'')?;
                return Some(i + 3 + close + 1);
            }
            let lead = at(i + 1)?;
            let len = match lead {
                0x00..=0x7f => 1,
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                _ => 4,
            };
            (at(i + 1 + len) == Some(b'\'')).then_some(i + 2 + len)
        }
        _ => None,
    }
}

/// `src` with comments, and string and char literals when `strings`, turned to spaces (line ends kept), byte for
/// byte. A literal is always stepped over whole, so a `//` or `/*` inside one never starts a comment.
fn blanked(src: &str, strings: bool) -> String {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for c in &mut out[from..to] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    };
    let mut i = 0;
    while i < b.len() {
        let next = b.get(i + 1).copied();
        let end = if b[i] == b'/' && next == Some(b'/') {
            b[i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(b.len(), |p| i + p)
        } else if b[i] == b'/' && next == Some(b'*') {
            // Block comments nest.
            let (mut depth, mut k) = (0, i);
            while k < b.len() {
                if b[k..].starts_with(b"/*") {
                    depth += 1;
                    k += 2;
                } else if b[k..].starts_with(b"*/") {
                    depth -= 1;
                    k += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    k += 1;
                }
            }
            k
        } else if let Some(end) = literal_end(b, i) {
            if !strings {
                i = end; // kept, but stepped over whole: a `//` inside it starts no comment
                continue;
            }
            end
        } else {
            i += 1;
            continue;
        };
        blank(&mut out, i, end);
        i = end;
    }
    String::from_utf8(out).expect("only whole literals and comments are blanked")
}

/// `src` with comments, strings and char literals turned to spaces (line ends kept), byte for byte.
fn mask(src: &str) -> String {
    blanked(src, true)
}

/// The spans of the `#[cfg(test)]` items of masked `code`: from the attribute to the item's first `;` or its
/// matching `}`, outside `()` and `[]`. An item inside a test item is inside its span.
fn test_spans(code: &[u8]) -> Vec<(usize, usize)> {
    const GATE: &str = "#[cfg(test)]";
    let mut spans = Vec::new();
    let mut from = 0;
    while let Some(found) = String::from_utf8_lossy(&code[from..]).find(GATE) {
        let start = from + found;
        let (mut depth, mut end) = (0i32, code.len());
        for (k, &c) in code.iter().enumerate().skip(start + GATE.len()) {
            match c {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' => depth -= 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = k + 1;
                        break;
                    }
                }
                b';' if depth == 0 => {
                    end = k + 1;
                    break;
                }
                _ => {}
            }
        }
        spans.push((start, end));
        from = end;
    }
    spans
}

fn blank_spans(text: &mut [u8], spans: &[(usize, usize)]) {
    for &(start, end) in spans {
        for c in &mut text[start..end] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    }
}

/// The code of `src` (masked) with every `#[cfg(test)]` item blanked.
fn without_tests(src: &str) -> String {
    let mut code = mask(src).into_bytes();
    let spans = test_spans(&code);
    blank_spans(&mut code, &spans);
    String::from_utf8(code).expect("only whole items are blanked")
}

/// The spans of the `use` declarations in masked `code`: the keyword to its `;`, holding only a use tree's
/// characters (so `impl Trait + use<'a>` is not one).
fn use_decls(code: &[u8]) -> Vec<(usize, usize)> {
    let tree = |c: &u8| ident(*c) || c.is_ascii_whitespace() || b":{},*".contains(c);
    let mut spans = Vec::new();
    let mut i = 0;
    while let Some(found) = code[i..].windows(3).position(|w| w == b"use") {
        let start = i + found;
        i = start + 3;
        let word =
            (start == 0 || !ident(code[start - 1])) && code.get(i).is_some_and(|c| !ident(*c));
        let Some(semi) = code[i..].iter().position(|&c| c == b';') else {
            break;
        };
        if word && code[i..i + semi].iter().all(tree) {
            spans.push((start, i + semi + 1));
            i += semi + 1;
        }
    }
    spans
}

/// A use tree with whitespace dropped, except one space between two identifiers (`Command as Other`).
fn compact(tree: &[u8]) -> String {
    let mut out = String::new();
    let mut gap = false;
    for &c in tree {
        if c.is_ascii_whitespace() {
            gap = true;
            continue;
        }
        if gap && ident(c) && out.bytes().last().is_some_and(ident) {
            out.push(' ');
        }
        gap = false;
        out.push(c as char);
    }
    out
}

/// Whether the word `name` starts at byte `at` of `text`.
fn word_at(text: &str, at: usize, name: &str) -> bool {
    let b = text.as_bytes();
    text[at..].starts_with(name)
        && (at == 0 || !ident(b[at - 1]))
        && b.get(at + name.len()).is_none_or(|c| !ident(*c))
}

/// Whether a compacted use tree imports `Command` from `process`: by name (aliased or not, grouped or nested at
/// any depth), by a glob, or through a renamed `process` module whose later paths the scan cannot follow.
fn imports_command(tree: &str) -> bool {
    let renamed = tree
        .match_indices("process as ")
        .any(|(at, _)| at == 0 || !ident(tree.as_bytes()[at - 1]));
    renamed
        || tree.match_indices("process::").any(|(at, _)| {
            if at > 0 && ident(tree.as_bytes()[at - 1]) {
                return false;
            }
            let rest = &tree[at + "process::".len()..];
            if !rest.starts_with('{') {
                return rest.starts_with('*') || word_at(rest, 0, "Command");
            }
            // The group's own braces, to the one that closes it.
            let mut depth = 0;
            let close = rest
                .char_indices()
                .find(|&(_, c)| {
                    depth += match c {
                        '{' => 1,
                        '}' => -1,
                        _ => 0,
                    };
                    depth == 0
                })
                .map_or(rest.len(), |(k, _)| k);
            let group = &rest[..close];
            group.contains('*')
                || group
                    .match_indices("Command")
                    .any(|(k, _)| word_at(group, k, "Command"))
        })
}

/// How many process-spawn sites the non-test code of `src` holds: each `use` that imports `std::process::Command`
/// in any form (named, aliased, grouped, glob), and each `Command::new` or `process::Command` path outside one.
fn spawn_sites(src: &str) -> usize {
    let mut code = without_tests(src).into_bytes();
    let mut imports = 0;
    for (start, end) in use_decls(&code) {
        if imports_command(&compact(&code[start..end])) {
            imports += 1;
        }
        code[start..end].fill(b' ');
    }
    let code = String::from_utf8(code).expect("only whole declarations are blanked");
    imports
        + NAMES
            .iter()
            .map(|name| code.matches(name).count())
            .sum::<usize>()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn scanner_skips_test_items_comments_and_strings() {
    let src = r##"
use std::process::Command;
// Command::new in a comment
/* nested /* Command::new */ still a comment */
fn real<'a>(x: &'a str) -> [u8; 2] {
    let _ = "Command::new {";
    let _ = r#"process::Command }"#;
    let _ = '{';
    Command::new(x);
    [0; 2]
}
#[cfg(test)]
use std::process::Command as Std;
#[cfg(test)]
mod tests {
    fn f() { let s = "}"; std::process::Command::new("x"); }
}
mod inner {
    #[cfg(test)]
    fn helper() { Command::new("y"); }
    fn kept() { Command::new("z"); }
}
"##;
    // `use std::process::Command`, `Command::new(x)` and `Command::new("z")`.
    assert_eq!(spawn_sites(src), 3);
    assert_eq!(
        mask("a \"b{\" 'c' // d\ne").len(),
        "a \"b{\" 'c' // d\ne".len()
    );
    assert!(!mask("x = \"{\";").contains('{'));
}

// Every way a `use` can bring in `Command` (aliased, grouped, nested, spaced, glob) is a site; other imports from
// std::process and names that only start with `Command` are not.
#[test]
fn scanner_flags_every_command_import() {
    for src in [
        "use std::process::{Command as Other};\nfn run() { Other::new(\"x\"); }",
        "use std::process::{self, Command};",
        "use std::process::*;",
        "pub(crate) use std::process::{\n    Child,\n    Command,\n};",
        "use std :: process :: { Stdio, Command as C };",
        "use std::{io, process::{Command, Stdio}};",
        "use std::process::{*};",
        "use std::{ process :: Command };",
        // A renamed module hides a later `use p::Command as Other`, so the rename itself is the site.
        "use std::process as p;\nuse p::Command as Other;\nfn f() { Other::new(\"x\"); }",
        "use std::{io, process as p};",
    ] {
        assert_eq!(spawn_sites(src), 1, "{src}");
    }
    for src in [
        "use std::process::{ExitCode, Stdio};",
        "use std::process::{self};\nfn f() -> process::ExitCode { process::ExitCode::SUCCESS }",
        "fn reuse() { let used = 1; }",
        "#[cfg(test)]\nuse std::process::{Command as Other};",
    ] {
        assert_eq!(spawn_sites(src), 0, "{src}");
    }
}

// On Windows every captured call starts in its own process group (CREATE_NEW_PROCESS_GROUP, which starts with Ctrl-C
// ignored), so a Ctrl-C at the console never ends take's hc checks. A live check would have to send a console Ctrl-C,
// which can reach the test runner itself; so it is pinned here, as the board's job list is. The Windows `own_group`
// sets the flag. `captured_kill` (every captured call) and the Unix stream's `start` each call it on a line of their
// own, at the function's top level (never under a condition), before they spawn. Either function missing fails too.
#[test]
fn every_captured_call_starts_in_its_own_process_group_on_windows() {
    let text = repo_file("src/spawn.rs");
    let code = rust_code_lines(&text);
    let squashed: String = code.join("\n").split_whitespace().collect();
    let windows = squashed
        .find("#[cfg(windows)]fnown_group(command:&mutCommand){")
        .expect("the Windows own_group takes the command");
    let body = &squashed[windows..];
    let body = &body[..body.find('}').expect("its end")];
    // Exactly these two statements: no condition inside can skip the flag for some binaries.
    assert_eq!(
        body,
        "#[cfg(windows)]fnown_group(command:&mutCommand){usestd::os::windows::process::CommandExt;command.creation_flags(OWN_GROUP);",
        "the Windows own_group is not exactly the flag"
    );
    assert!(
        squashed.contains(
            "constOWN_GROUP:u32=windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;"
        ),
        "OWN_GROUP is not CREATE_NEW_PROCESS_GROUP"
    );
    for (start, inner) in [("fn captured_kill(", 4), ("    fn start(", 8)] {
        if let Err(e) = own_group_pin(&text, start, inner) {
            panic!("{e}");
        }
    }
}

// The lines of `text` without their comments, strings and char literals, and trailing blanks, one per line of `text`:
// `mask` turns a `//` comment (doc comments included), a `/* ... */` comment (nested ones too, over several lines) and
// every string and char literal to spaces, so a bracket or `//` inside a literal is neither a bracket nor a comment.
fn rust_code_lines(text: &str) -> Vec<String> {
    mask(text)
        .lines()
        .map(|l| l.trim_end().to_string())
        .collect()
}

// The pin of one function of `text`: the function that starts at the line `start` calls `own_group(&mut command);` on a
// line of its own, indented `inner` (its top level), as a statement of its own, before it spawns, and no attribute
// takes the call away.
fn own_group_pin(text: &str, start: &str, inner: usize) -> Result<(), String> {
    let code = rust_code_lines(text);
    // The body of the function, by its indentation: up to the line that closes it.
    let at = code
        .iter()
        .position(|l| l == start)
        .ok_or_else(|| format!("no function starts with {start:?}"))?;
    let indent = start.len() - start.trim_start().len();
    let close = format!("{}}}", " ".repeat(indent));
    let body: Vec<&String> = code[at + 1..].iter().take_while(|l| **l != close).collect();
    let call = format!("{}own_group(&mut command);", " ".repeat(inner));
    let spawn = body
        .iter()
        .position(|l| l.contains("command.spawn()"))
        .ok_or_else(|| format!("{start} spawns nothing"))?;
    let at = body[..spawn]
        .iter()
        .position(|l| **l == call)
        .ok_or_else(|| {
            format!("{start} does not call own_group at its top level before it spawns")
        })?;
    // No attribute takes the call away on some target (`#[cfg(unix)]` above it). Rust applies an attribute across
    // comment and blank lines (comments are blank here), and its tokens may be split by whitespace and comments over
    // several lines, so the check is on the code above the call as one text.
    let above: Vec<&str> = body[..at].iter().map(|l| l.as_str()).collect();
    let above = above.join("\n");
    if let Some(attribute) = attribute_before(&above) {
        return Err(format!(
            "{start}'s own_group call has an attribute: {attribute}"
        ));
    }
    // The call is its own statement: from it back to the previous statement boundary there is only whitespace, so no
    // `let () =` (and no attribute above that) holds it.
    let prefix = above
        .rfind([';', '{', '}'])
        .map_or(above.as_str(), |b| &above[b + 1..]);
    if !prefix.trim().is_empty() {
        return Err(format!(
            "{start}'s own_group call is not its own statement: {}",
            prefix.split_whitespace().collect::<Vec<_>>().join(" ")
        ));
    }
    Ok(())
}

// The attribute that ends `code` (comments already blanked), if one does: the code ends with `]`, and the `[` that
// opens that bracket follows a `#` (or `#` and `!`), with only whitespace between those tokens.
fn attribute_before(code: &str) -> Option<String> {
    let chars: Vec<char> = code.trim_end().chars().collect();
    if chars.last() != Some(&']') {
        return None;
    }
    let mut depth = 0usize;
    let mut open = None;
    for at in (0..chars.len()).rev() {
        match chars[at] {
            ']' => depth += 1,
            '[' => {
                depth -= 1;
                if depth == 0 {
                    open = Some(at);
                    break;
                }
            }
            _ => {}
        }
    }
    let before = |at: usize| (0..at).rev().find(|&i| !chars[i].is_whitespace());
    let mut mark = before(open?)?;
    if chars[mark] == '!' {
        mark = before(mark)?;
    }
    (chars[mark] == '#').then(|| {
        chars[mark..]
            .iter()
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    })
}

// The pin refuses an attribute above the call however far up it is: Rust applies it across comment and blank lines, so
// `#[cfg(unix)]`, then a line, doc or block comment (one line or several), then the call still takes the call away on
// Windows.
#[test]
fn the_own_group_pin_refuses_an_attribute_above_comment_lines() {
    let source = |between: &str| {
        format!(
            "fn captured_kill(\n    let mut command = Command::new(path);\n    #[cfg(unix)]\n{between}    own_group(&mut command);\n    command.spawn()\n}}\n"
        )
    };
    assert_eq!(
        own_group_pin(&source(""), "fn captured_kill(", 4).map_err(|_| ()),
        Err(())
    );
    for between in [
        "    // Its own group.\n",
        "    /// Its own group.\n",
        "\n",
        "    // One.\n\n    //! Two.\n",
        "    /* process group */\n",
        "    /* Its own\n       process group. */\n",
        "    /*\n     * One.\n     */\n    // Two.\n",
    ] {
        let refused = own_group_pin(&source(between), "fn captured_kill(", 4);
        assert!(
            refused.as_ref().is_err_and(|e| e.contains("attribute")),
            "an attribute above {between:?} was let through: {refused:?}"
        );
    }
    let plain = "fn captured_kill(\n    let mut command = Command::new(path);\n    // Its own group.\n\n    own_group(&mut command);\n    command.spawn()\n}\n";
    assert_eq!(own_group_pin(plain, "fn captured_kill(", 4), Ok(()));
}

// An attribute is `#`, then `[` (or `!` and `[`), with whitespace and comments allowed between the tokens, and may run
// over several lines: the pin refuses every such spelling above the call, not only a line that starts with `#[`.
#[test]
fn the_own_group_pin_refuses_an_attribute_however_it_is_spelled() {
    let source = |attribute: &str| {
        format!(
            "fn captured_kill(\n    let mut command = Command::new(path);\n{attribute}\n    // Its own group.\n\n    own_group(&mut command);\n    command.spawn()\n}}\n"
        )
    };
    for attribute in [
        "    # /* c */ [cfg(unix)]",
        "    #\n    [cfg(unix)]",
        "    #[cfg(all(\n        unix,\n    ))]",
        "    # ! [cfg(unix)]",
    ] {
        let refused = own_group_pin(&source(attribute), "fn captured_kill(", 4);
        assert!(
            refused.as_ref().is_err_and(|e| e.contains("attribute")),
            "the attribute {attribute:?} was let through: {refused:?}"
        );
    }
    let indexed = "fn captured_kill(\n    let mut command = Command::new(path);\n    let mode = modes[0];\n    own_group(&mut command);\n    command.spawn()\n}\n";
    assert_eq!(own_group_pin(indexed, "fn captured_kill(", 4), Ok(()));
}

// A bracket or `//` inside a string or char literal of an attribute is not code: `reason = "["` must not end the scan
// for the `[` that opens that attribute early, and `reason = "//"` must not cut the attribute short, so the attribute
// (and any attribute above it) is still seen.
#[test]
fn the_own_group_pin_sees_an_attribute_with_a_bracket_in_a_literal() {
    let source = |attribute: &str| {
        format!(
            "fn captured_kill(\n    let mut command = Command::new(path);\n    #[cfg(unix)]\n{attribute}\n    own_group(&mut command);\n    command.spawn()\n}}\n"
        )
    };
    for attribute in [
        r#"    #[cfg_attr(unix, allow(unused, reason = "["))]"#,
        r#"    #[cfg_attr(unix, allow(unused, reason = "]"))]"#,
        r#"    #[cfg_attr(unix, allow(unused, reason = r"["))]"#,
        r#"    #[cfg_attr(unix, allow(unused, reason = "//"))]"#,
        "    #[cfg_attr(unix, doc = ['[' as u8])]",
    ] {
        let refused = own_group_pin(&source(attribute), "fn captured_kill(", 4);
        assert!(
            refused.as_ref().is_err_and(|e| e.contains("attribute")),
            "the attribute {attribute:?} was let through: {refused:?}"
        );
    }
    let literal = "fn captured_kill(\n    let mut command = Command::new(path);\n    let open = \"[\";\n    own_group(&mut command);\n    command.spawn()\n}\n";
    assert_eq!(own_group_pin(literal, "fn captured_kill(", 4), Ok(()));
}

// The call is its own statement: a statement it is part of can carry an attribute the pin cannot see above the call
// (`#[cfg(unix)]`, then `let () =`, then the call), so from the call back to the previous `;`, `{` or `}` there is
// only whitespace.
#[test]
fn the_own_group_pin_refuses_a_call_inside_a_statement() {
    let source = |prefix: &str| {
        format!(
            "fn captured_kill(\n    let mut command = Command::new(path);\n    #[cfg(unix)]\n{prefix}\n    own_group(&mut command);\n    command.spawn()\n}}\n"
        )
    };
    for prefix in [
        "    let () =",
        "    let _x =",
        "    let\n        _x\n        // the call follows\n        =",
    ] {
        let refused = own_group_pin(&source(prefix), "fn captured_kill(", 4);
        assert!(
            refused.as_ref().is_err_and(|e| e.contains("own statement")),
            "the call after {prefix:?} was let through: {refused:?}"
        );
    }
    let alone = "fn captured_kill(\n    let mut command = Command::new(path);\n    // Its own group.\n\n    own_group(&mut command);\n    command.spawn()\n}\n";
    assert_eq!(own_group_pin(alone, "fn captured_kill(", 4), Ok(()));
}

// Every Rust string literal form (plain, raw with any number of `#`, byte, raw byte, C, raw C) and every char and
// byte-char literal is masked whole, with a `[` inside: in a statement above an attribute it neither hides the
// attribute nor swallows the call, inside the attribute it does not end the scan for the `[` that opens it, and a
// lifetime is not taken for a char. Each literal also holds a `"` or `\` that a parse not knowing its form misreads.
#[test]
fn the_own_group_pin_masks_every_literal_form() {
    let forms = [
        r#""a\"[""#,
        r#"r"[\""#,
        r###"r##"a"#["##"###,
        r#"b"\"[""#,
        r#"br"[\""#,
        r###"br#"a"["#"###,
        r#"c"\"[""#,
        r#"cr"[\""#,
        r###"cr##"a"#["##"###,
        "'['",
        r"'\''",
        "('\"', '[')",
        "b'['",
        r"(b'\'', b'[')",
    ];
    let pin = |body: &str| {
        own_group_pin(
            &format!(
                "fn captured_kill(\n    let mut command = Command::new(path);\n{body}    command.spawn()\n}}\n"
            ),
            "fn captured_kill(",
            4,
        )
    };
    for form in forms {
        let above = pin(&format!(
            "    let s = {form};\n    #[cfg(unix)]\n    own_group(&mut command);\n"
        ));
        assert!(
            above.as_ref().is_err_and(|e| e.contains("attribute")),
            "an attribute below {form} was let through: {above:?}"
        );
        let inside = pin(&format!(
            "    #[cfg(unix)]\n    #[cfg_attr(unix, doc = {form})]\n    own_group(&mut command);\n"
        ));
        assert!(
            inside.as_ref().is_err_and(|e| e.contains("attribute")),
            "the attribute holding {form} was let through: {inside:?}"
        );
        let plain = pin(&format!(
            "    let s = {form};\n    own_group(&mut command);\n"
        ));
        assert_eq!(plain, Ok(()), "{form} above a plain call");
        assert_eq!(mask(form).len(), form.len(), "{form} masked byte for byte");
        assert!(
            !mask(form).contains('['),
            "{form} left a bracket: {:?}",
            mask(form)
        );
    }
    // A lifetime is code, not a char: `'a [u8]` keeps its brackets, and a char after it is still masked.
    let lifetimes = "fn f<'a>(x: &'a [u8], y: &'static [u8]) -> char { '[' }";
    assert_eq!(
        mask(lifetimes),
        "fn f<'a>(x: &'a [u8], y: &'static [u8]) -> char {     }"
    );
    let typed =
        pin("    let s: &'a [u8] = &[b'['];\n    #[cfg(unix)]\n    own_group(&mut command);\n");
    assert!(
        typed.as_ref().is_err_and(|e| e.contains("attribute")),
        "an attribute below a lifetime was let through: {typed:?}"
    );
}

// Spec A decision 3: the board's feed processes join their kill-on-close job at creation, never after it. That
// cannot be watched from outside (an assignment right after creation wins every race a probe could run), so it is
// pinned here: the Windows `streamed` creates its process with the job in PROC_THREAD_ATTRIBUTE_JOB_LIST and never
// calls AssignProcessToJobObject.
#[test]
fn the_feed_joins_its_job_at_creation() {
    let text = repo_file("src/spawn.rs");
    let start = text
        .find("mod win_stream {")
        .expect("the Windows streamed module");
    let module = &text[start..];
    let end = module.find("\n}\n").expect("its end");
    // The code alone: comments say nothing about what runs.
    let code: String = module[..end]
        .lines()
        .map(|l| l.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let squashed: String = code.split_whitespace().collect();
    // The job list set on the attribute list the process is created with, and that list passed to CreateProcessW.
    assert!(
        squashed.contains("UpdateProcThreadAttribute(list.0,0,PROC_THREAD_ATTRIBUTE_JOB_LIST"),
        "the job is not set on the creation's attribute list"
    );
    assert!(
        squashed.contains("info.lpAttributeList=list.0;"),
        "the attribute list is not the creation's"
    );
    assert!(
        squashed.contains("CreateProcessW(") && squashed.contains("EXTENDED_STARTUPINFO_PRESENT"),
        "not created with the extended startup info"
    );
    assert!(
        !squashed.contains("AssignProcessToJobObject"),
        "assigned after creation"
    );
}

// Every process `spawn.rs` creates is created while the creation lock is held (`alone()`), so no child inherits pipes
// another thread has just made for its own child.
#[test]
fn every_creation_holds_the_creation_lock() {
    let text = repo_file("src/spawn.rs");
    let code = &text[..text
        .find("#[cfg(test)]\nmod tests {")
        .expect("the tests module")];
    let lines: Vec<&str> = code
        .lines()
        .map(|l| l.split("//").next().unwrap_or("").trim())
        .collect();
    let mut sites = 0;
    for (at, line) in lines.iter().enumerate() {
        if line.contains(".spawn()") || line.contains(".exec()") {
            sites += 1;
            // The guard is bound (not `let _ = ...`, which drops it at once) on the line just before.
            assert_eq!(
                lines[at - 1],
                "let _alone = alone();",
                "src/spawn.rs:{}: a process created without the creation lock held",
                at + 1
            );
        }
        if line.contains("CreateProcessW(") {
            sites += 1;
            // Taken before the first inheritable handle, released only after the child's ends are closed.
            let taken = (0..at)
                .rev()
                .find(|&i| lines[i] == "let alone = super::alone();")
                .expect("the creation lock before CreateProcessW");
            assert!(
                !lines[taken..at].iter().any(|l| l.contains("drop(alone)")),
                "released before CreateProcessW"
            );
            let released = (at..lines.len())
                .find(|&i| lines[i] == "drop(alone);")
                .expect("the creation lock released");
            assert!(
                lines[at..released]
                    .iter()
                    .any(|l| l.contains("drop((stdin_read, out_write, err_write))")),
                "released before the child's pipe ends are closed"
            );
            assert!(
                lines[taken..at].iter().any(|l| l.contains("in_pipe()")),
                "pipes made outside the lock"
            );
        }
    }
    assert!(sites >= 7, "only {sites} creation sites found");
}

#[test]
fn process_spawn_only_in_spawn_rs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    files.sort();
    let mut found = Vec::new();
    for file in files {
        let name = file
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if name == EXCLUDED {
            continue;
        }
        let sites = spawn_sites(&std::fs::read_to_string(&file).unwrap());
        if sites > 0 {
            found.push(name);
        }
    }
    // spawn.rs itself must be found, or the scan proves nothing.
    assert_eq!(found, [ALLOWED]);
}

/// reentry-6a 6a-R1 (re6a calls 10, 30): a read of `.server_key` on anything, or of `.session` on a caller, is
/// allowed only inside a listed (file, enclosing fn, reason). The scan is over masked tokens, so `cargo fmt` cannot
/// break it. A later task adds its rows in the commit that adds the read.
const SCOPE_READS_ALLOWED: &[(&str, &str, &str)] = &[
    (
        "src/agents/scope.rs",
        "state",
        "the anchor pair, else the own pair",
    ),
    ("src/agents/scope.rs", "shown", "the presentation pair"),
    (
        "src/agents/scope.rs",
        "admit",
        "admission compares the caller's own server",
    ),
    (
        "src/agents/mail.rs",
        "elsewhere",
        "V3: the shown key off the anchor",
    ),
    (
        "src/agents/up/index.rs",
        "server_of",
        "the caller's own server tuple",
    ),
    (
        "src/agents/attachment.rs",
        "attach",
        "the view opens in the caller's session",
    ),
    (
        "src/agents/budget.rs",
        "rate",
        "a session option of the shown session",
    ),
    (
        "src/agents/placement.rs",
        "read_placement",
        "a session option of the shown session",
    ),
    (
        "src/agents/split.rs",
        "window",
        "a session option of the shown session (the bar closed)",
    ),
    (
        "src/agents/placement.rs",
        "choose",
        "the shown session's windows",
    ),
    (
        "src/agents/message.rs",
        "live_pane",
        "proves a pane of the shown session",
    ),
    (
        "src/agents/message.rs",
        "notify_as",
        "displays in the shown session",
    ),
    (
        "src/agents/registry.rs",
        "rows",
        "lists the shown session's panes",
    ),
    (
        "src/agents/team_mail.rs",
        "notices",
        "displays in the shown session",
    ),
    (
        "src/agents/up/publish.rs",
        "ensure",
        "reuse only a view on the caller's own server",
    ),
    (
        "src/agents/up/publish.rs",
        "start",
        "a lost reply publishes only on the caller's own server",
    ),
    (
        "src/agents/up/publish.rs",
        "sessions_on",
        "the caller's own server is listed natively",
    ),
    (
        "src/agents/up/publish.rs",
        "answered",
        "the caller's own server is proven by server::same",
    ),
    (
        "src/agents/up/mod.rs",
        "bind_anchor_server",
        "call 33: the anchor is bound only from its own server",
    ),
    ("src/agents/up/server.rs", "same", "proves the shown server"),
    (
        "src/agents/core_identity.rs",
        "of",
        "views-6f: a view is keyed by the server and session showing it",
    ),
    (
        "src/agents/view.rs",
        "descriptor",
        "views-6f: the descriptor names the showing server and session",
    ),
    ("src/sidebar.rs", "sidebar", "the bar of the shown session"),
    (
        "src/sidebar.rs",
        "open_locked",
        "the bar of the shown session",
    ),
    (
        "src/sidebar.rs",
        "close_locked",
        "the bar of the shown session",
    ),
    (
        "src/sidebar.rs",
        "bar_window",
        "the leader's view must be in the shown session",
    ),
    (
        "src/sidebar.rs",
        "ensure_locked",
        "the bar of the shown session",
    ),
    (
        "src/sidebar.rs",
        "close_bar",
        "the bar of the shown session",
    ),
    (
        "src/sidebar.rs",
        "shown_pane",
        "the bar of the shown session",
    ),
    ("src/sidebar.rs", "alert", "the bar of the shown session"),
    (
        "src/sidebar.rs",
        "send_alert",
        "the bar of the shown session",
    ),
];

/// Names that hold a caller by convention, seen even when bound without a type (`let caller = resolve(ctx)?;`).
const SCOPE_CALLER_NAMES: &[&str] = &["caller", "dest", "person", "me"];

/// Masked code as tokens: identifiers whole, every other character alone, whitespace dropped (call 30).
fn tokens(code: &str) -> Vec<&str> {
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let (b, mut out, mut i) = (code.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        let n = if word(b[i]) {
            b[i..].iter().take_while(|&&c| word(c)).count()
        } else {
            code[i..].chars().next().map_or(1, char::len_utf8)
        };
        if !b[i].is_ascii_whitespace() {
            out.push(&code[i..i + n]);
        }
        i += n;
    }
    out
}

/// The binding typed `Caller` that ends at token `k` (`name: &'a mut crate::caller::Caller`), if any.
fn caller_binding<'a>(t: &[&'a str], k: usize) -> Option<&'a str> {
    let word = |s: &str| s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_');
    let mut j = k;
    loop {
        if j >= 3 && t[j - 1] == ":" && t[j - 2] == ":" {
            j -= 3;
        } else if j >= 1 && matches!(t[j - 1], "&" | "mut") {
            j -= 1;
        } else if j >= 2 && t[j - 2] == "'" {
            j -= 2;
        } else {
            break;
        }
    }
    let path = j >= 3 && t[j - 3] == ":";
    (j >= 2 && t[j - 1] == ":" && word(t[j - 2]) && !path).then(|| t[j - 2])
}

/// Each (enclosing fn, read) of `src` outside `#[cfg(test)]` items, comments and strings. `.server_key` is a read
/// on any receiver; `.session` only on a name bound as a `Caller` in the enclosing fn (a parameter, `let` or
/// closure parameter), in a struct field outside any fn, or named as in `SCOPE_CALLER_NAMES`. A nested fn has its own names and the outer fn's are
/// back after it ends (checklist R4, R5). It does not see a `Caller` bound without a type (`let a = f();`).
fn scope_reads(src: &str) -> Vec<(String, String)> {
    let code = without_tests(src);
    let t = tokens(&code);
    // Each open fn body: (name, brace depth of its body, its caller names).
    let mut open: Vec<(String, i32, Vec<String>)> = Vec::new();
    let mut pending: Option<(String, Vec<String>)> = None;
    let mut file_names: Vec<String> = Vec::new();
    let (mut depth, mut nest, mut out) = (0i32, 0i32, Vec::new());
    for k in 0..t.len() {
        match t[k] {
            "fn" => {
                if let Some(name) = t.get(k + 1) {
                    pending = Some((name.to_string(), Vec::new()));
                }
            }
            "(" | "[" => nest += 1,
            ")" | "]" => nest -= 1,
            "{" => {
                depth += 1;
                if nest == 0
                    && let Some((name, names)) = pending.take()
                {
                    open.push((name, depth, names));
                }
            }
            "}" => {
                if open.last().is_some_and(|f| f.1 == depth) {
                    open.pop();
                }
                depth -= 1;
            }
            ";" if nest == 0 => pending = None,
            "Caller" => {
                if let Some(name) = caller_binding(&t, k) {
                    let names = match (&mut pending, open.last_mut()) {
                        (Some((_, names)), _) | (None, Some((_, _, names))) => names,
                        (None, None) => &mut file_names,
                    };
                    names.push(name.to_string());
                }
            }
            _ => {}
        }
        if t[k] != "." || k == 0 {
            continue;
        }
        let names = open.last().map(|f| f.2.as_slice()).unwrap_or(&[]);
        let caller = |n: &str| {
            SCOPE_CALLER_NAMES.contains(&n) || names.iter().chain(&file_names).any(|c| c == n)
        };
        let read = match t.get(k + 1) {
            Some(&"server_key") => true,
            Some(&"session") => caller(t[k - 1]),
            _ => false,
        };
        if read {
            let within = open.last().map_or("-", |f| f.0.as_str());
            out.push((within.to_string(), format!("{}.{}", t[k - 1], t[k + 1])));
        }
    }
    out
}

fn scope_strays(rel: &str, src: &str) -> Vec<String> {
    scope_reads(src)
        .into_iter()
        .filter(|(within, _)| {
            !SCOPE_READS_ALLOWED
                .iter()
                .any(|(f, fun, _)| rel == *f && within == fun)
        })
        .map(|(within, read)| format!("{rel}: fn {within}: {read}"))
        .collect()
}

/// 6a-R1: no state read outside `scope::state`, in `src/agents` and `src/sidebar.rs` (the call-10 inventory's
/// scope; `src/caller*.rs` build the caller). The `TEST_ONLY` files are compiled only into tests.
#[test]
fn state_reads_go_through_scope() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src/agents"), &mut files);
    files.push(root.join("src/sidebar.rs"));
    files.sort();
    let mut found = Vec::new();
    for f in files {
        let name = rel(root, &f);
        if TEST_ONLY.iter().any(|(t, _, _)| *t == name) {
            continue;
        }
        found.extend(scope_strays(&name, &std::fs::read_to_string(&f).unwrap()));
    }
    assert!(
        found.is_empty(),
        "state read outside scope::state (6a-R1): {found:#?}"
    );
}

// Call 30 and checklist R4, R5 self-tests: a formatted allowed fn passes; a stray in another fn of an allowed file,
// a read split across lines, a spaced read, a renamed caller, a nested fn and the code after it are caught; a test
// module is excluded.
#[test]
fn the_scope_guard_catches_strays_in_allowed_files_and_split_reads() {
    let nl = char::from(10u8);
    let formatted = format!(
        "pub fn shown(c: &Caller) -> Scope {{{nl}    Scope {{{nl}        key: c.server_key.clone(),{nl}        session: c.session.clone(),{nl}    }}{nl}}}"
    );
    assert!(
        scope_strays("src/agents/scope.rs", &formatted).is_empty(),
        "an allowed fn, formatted over lines"
    );
    let more = format!(
        "{formatted}{nl}fn g(root: &Path, c: &Caller) -> PathBuf {{ root.join(&c.server_key) }}"
    );
    assert_eq!(
        scope_strays("src/agents/scope.rs", &more),
        vec!["src/agents/scope.rs: fn g: c.server_key".to_string()],
        "another fn of an allowed file"
    );
    let split = format!("fn h(c: &Caller) {{{nl}    let _ = &c.{nl}        server_key;{nl}}}");
    assert_eq!(
        scope_strays("src/agents/tree.rs", &split).len(),
        1,
        "a read split across lines"
    );
    assert_eq!(
        scope_strays(
            "src/agents/tree.rs",
            "fn i(caller: &Caller) { let _ = &caller . session; }"
        ),
        vec!["src/agents/tree.rs: fn i: caller.session".to_string()],
        "a spaced session"
    );
    assert_eq!(
        scope_strays(
            "src/agents/tree.rs",
            "fn i(who: &'a crate::caller::Caller, r: &Rec) { f(&who.session, &r.session); }"
        ),
        vec!["src/agents/tree.rs: fn i: who.session".to_string()],
        "R5: a renamed caller is seen; another type's session is not"
    );
    assert_eq!(
        scope_strays(
            "src/agents/tree.rs",
            "fn k() { let caller = f(); g(&caller.session); }"
        )
        .len(),
        1,
        "an untyped caller by its usual name"
    );
    let nested = "fn shown(c: &Caller) { fn inner(x: Caller) { x.session; } c.server_key; } fn after(c: &Caller) { c.session; }";
    assert_eq!(
        scope_strays("src/agents/scope.rs", nested),
        vec![
            "src/agents/scope.rs: fn inner: x.session".to_string(),
            "src/agents/scope.rs: fn after: c.session".to_string()
        ],
        "R4: a nested fn and the fn after an allowed one"
    );
    let gated =
        format!("#[cfg(test)]{nl}mod t {{ fn j(c: &Caller) {{ let _ = &c.server_key; }} }}");
    assert!(
        scope_strays("src/agents/tree.rs", &gated).is_empty(),
        "a test module"
    );
}

// state-0 S3, PM call 13: every writer token finds every member file. One shape per token, each holding only its own
// token, so removing one entry of `WRITER_TOKENS` or `MEMBER_FILES` (slices) fails exactly its own cases.
#[test]
fn every_writer_of_every_member_file_is_found() {
    let shapes = [
        ("write", "std :: fs :: write (f.join(FILE), b)?;"),
        ("create", "std::fs::File::create(f.join(FILE))?;"),
        ("rename", "std::fs::rename(&tmp, f.join(FILE))?;"),
        ("publish", "evidence::publish(&f.join(FILE), &v)?;"),
        ("claim", "claim_json(&f.join(FILE), &v)?;"),
        (
            "OpenOptions",
            "std::fs::OpenOptions::new().append(true).open(f.join(FILE))?;",
        ),
    ];
    for (token, shape) in shapes {
        for file in ["\"record.json\"", "\"desired.json\"", "\"view.json\""] {
            let src = format!("fn live() {{ {} }}\n", shape.replace("FILE", file));
            assert_eq!(member_writes(&src).len(), 1, "{token} {file}");
        }
    }
    let spaced = "fn live() { std::fs /* c */ :: write(f.join(\"record.json\"), b)?; }\n";
    assert_eq!(member_writes(spaced).len(), 1, "a comment inside the path");
    let url = "fn live() { let u = \"http://x\"; write_json(&f.join(\"record.json\"), &r)?; }\n";
    assert_eq!(member_writes(url).len(), 1, "url");
    let helper = "fn save(f: &Path) -> Res<()> { write_json(&f.join(\"view.json\"), &v) }\n";
    assert_eq!(member_writes(helper).len(), 1, "helper");
}

// W2: comments, literals and test items are never findings.
#[test]
fn the_guard_ignores_comments_literals_and_tests() {
    for (case, src) in [
        (
            "read",
            "fn read() { let r = read_json(&f.join(\"record.json\"))?; }\n",
        ),
        (
            "nested",
            "fn live() { write_json(&a, &b /* outer /* inner */ \"record.json\" */)?; }\n",
        ),
        (
            "line",
            "fn live() { write_json(&a, &b)?; // \"desired.json\"\n}\n",
        ),
        (
            "quoted",
            "fn quoted() { log(\"write_json(\", &f.join(\"desired.json\")); }\n",
        ),
        (
            "lead",
            "fn live() { #[cfg(test)] let p = \"record.json\"; write_json(&other, &r)?; }\n",
        ),
        (
            "test module",
            "#[cfg(test)]\nmod tests { fn t() { write_json(&f.join(\"record.json\"), &r); } }\n",
        ),
    ] {
        assert_eq!(member_writes(src), Vec::<String>::new(), "{case}");
    }
}

// PM call 13: the guard is conservative. A statement naming a member file and holding a writer token is a finding
// even when it writes nothing; such findings are resolved only through `MEMBER_WRITES_ALLOWED`. PM call 21: its blind
// spots are pinned as NOT detected.
#[test]
fn the_guard_is_conservative_and_misses_what_its_doc_says() {
    for (case, src) in [
        (
            "read-only open",
            "fn r() { OpenOptions::new().read(true).open(f.join(\"record.json\"))?; }\n",
        ),
        (
            "can_rename",
            "fn f() { can_rename(&f.join(\"record.json\")); }\n",
        ),
        (
            "options beside a path",
            "fn f() { let _ = (OpenOptions::new().write(true), f.join(\"record.json\")); }\n",
        ),
    ] {
        assert_eq!(member_writes(src).len(), 1, "conservative: {case}");
    }
    for (case, src) in [
        (
            "bound",
            "fn f() { let p = f.join(\"record.json\"); write_json(&p, &r)?; }\n",
        ),
        (
            "built",
            "fn f() { write_json(&f.join(format!(\"{}.json\", \"record\")), &r)?; }\n",
        ),
        (
            "braces",
            "fn f() { std::fs::write({ f.join(\"record.json\") }, b)?; }\n",
        ),
        (
            "if",
            "fn f() { std::fs::write(if c { f.join(\"record.json\") } else { f.join(\"view.json\") }, b)?; }\n",
        ),
    ] {
        assert_eq!(member_writes(src).len(), 0, "blind spot: {case}");
    }
}

// PM call 13: an allowlist entry explains only its own file and statement, must give a reason, and must still match.
#[test]
fn the_allowlist_explains_only_its_own_reviewed_statements() {
    let found = vec![
        ("src/a.rs".to_string(), "x".to_string()),
        ("src/b.rs".to_string(), "y".to_string()),
    ];
    let (unexplained, bad) = reconcile(&found, &[("src/a.rs", "x", "a read-only open")]);
    assert_eq!(
        (unexplained.as_slice(), bad.len()),
        (&["src/b.rs: y".to_string()][..], 0),
        "only its own statement"
    );
    let (unexplained, _) = reconcile(&found, &[("src/b.rs", "x", "a read-only open")]);
    assert_eq!(unexplained.len(), 2, "another file's statement");
    let (_, bad) = reconcile(&found, &[("src/a.rs", "z", "stale")]);
    assert_eq!(bad, ["src/a.rs: z"], "a stale entry");
    let (_, bad) = reconcile(&found, &[("src/a.rs", "x", " ")]);
    assert_eq!(bad, ["src/a.rs: x"], "no reason");
}

// PM call 14 (1to3re items 4, 5): an exempt file's module is declared exactly once across src/: `#[cfg(test)] mod x;` at
// its parent's file level, with no #[path], and no #[path] anywhere names the file. Comments and strings never count.
#[test]
fn each_exempt_file_is_declared_test_only() {
    assert!(!declares("// #[cfg(test)]\nmod x;\n", "x"), "a comment");
    assert!(
        !declares("#[cfg(test)] mod x;\n#[cfg(not(test))] mod x;\n", "x"),
        "two declarations (1to3re item 4)"
    );
    let doc = "#[cfg(test)]\n#[doc = r##\"#[path=\"x.rs\"]\"##]\n#[path = \"other.rs\"]\nmod x;\n";
    assert!(
        !declares(doc, "x"),
        "a path behind a doc string (1to3re item 5)"
    );
    assert!(
        !declares("#[cfg(test)] #[path = \"other.rs\"] mod x;\n", "x"),
        "a path (1to3re item 5)"
    );
    assert!(
        !declares("mod outer { use a; #[cfg(test)] mod x; }\n", "x"),
        "not at file level"
    );
    assert!(!declares("#[cfg(test)] mod amodx;\n", "x"), "a longer name");
    assert!(
        !declares("#[cfg(test)] mod x { }\n", "x"),
        "an inline module"
    );
    assert!(!declares("mod x;\n", "x"), "ungated");
    assert!(
        declares("#[cfg(test)]\npub(crate) mod x;\n", "x"),
        "a declaration"
    );
    assert!(
        paths_to("#[path = \"x/hc_tests.rs\"] mod y;\n", "src/x/hc_tests.rs"),
        "a path naming the file"
    );
    assert!(
        !paths_to(
            "const N: &str = r#\"#[path = \"hc_tests.rs\"]\"#;\n",
            "src/x/hc_tests.rs"
        ),
        "a string"
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    for (file, parent, name) in TEST_ONLY {
        assert!(root.join(file).is_file(), "{file} is missing");
        let src = std::fs::read_to_string(root.join(parent)).unwrap();
        assert!(
            declares(&src, name),
            "{file}: {parent} does not declare `#[cfg(test)] mod {name};` once, unpathed"
        );
        for f in &files {
            let text = std::fs::read_to_string(f).unwrap();
            assert!(
                !paths_to(&text, file),
                "{file}: named by a #[path] in {}",
                rel(root, f)
            );
        }
    }
}

// PM call 21: what the exemption check does NOT detect, pinned so its doc and behaviour change together.
#[test]
fn the_exemption_check_misses_what_its_doc_says() {
    let raw = "#[cfg(test)] mod x;\n#[cfg(not(test))] mod r#x;\n";
    assert!(declares(raw, "x"), "blind spot: a raw identifier in mod");
    let spaced = "#[cfg(not(test))] # [ path = \"x.rs\"] mod live;\n";
    assert!(
        !paths_to(spaced, "src/x.rs"),
        "blind spot: a spaced # [ path ]"
    );
    // Only the parent is read for declarations: src/main.rs's inline `mod a { pub mod x; }` loads src/a/x.rs.
    let (parent, elsewhere) = ("#[cfg(test)] mod x;\n", "mod a { pub mod x; }\n");
    assert!(
        declares(parent, "x") && !paths_to(elsewhere, "src/a/x.rs"),
        "blind spot: an inline mod elsewhere"
    );
}

// W2: no test file is scanned as production by accident, and none is exempt by its name alone.
#[test]
fn every_test_file_is_exempt_by_name() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    let missing: Vec<String> = files
        .iter()
        .map(|f| rel(root, f))
        .filter(|n| n.ends_with("_tests.rs") || n.ends_with("/tests.rs"))
        .filter(|n| !TEST_ONLY.iter().any(|(f, _, _)| f == n))
        .collect();
    assert!(
        missing.is_empty(),
        "test files missing from TEST_ONLY: {missing:?}"
    );
}

/// state-0 S3, a regression lint (PM calls 13, 21), not a proof: only team_state writes member files because the
/// shared writers (`Tx::record_write`, `gens::publish_once`, `team_state::view_held`) are the only writers, checked in
/// review. Outside `src/agents/team_state.rs` and the `TEST_ONLY` files, every statement that names a member file
/// (`MEMBER_FILES`, in the text: comments and `#[cfg(test)]` items blank) and holds a writer token (`WRITER_TOKENS`,
/// in the code: comments and literals blank) is a finding, writing or not; one that writes nothing is resolved only
/// by a reviewed `MEMBER_WRITES_ALLOWED` entry (file, statement, reason). It does NOT see (pinned by
/// `the_guard_is_conservative_and_misses_what_its_doc_says` and `the_exemption_check_misses_what_its_doc_says`): a
/// path bound in another statement; a built file name; a path inside braces or an `if`; `mod r#x`; a spaced
/// `# [ path ]`; a declaration in another file's inline `mod a { .. }`.
#[test]
fn only_team_state_writes_member_records() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    files.sort();
    let mut found = Vec::new();
    for file in files {
        let name = rel(root, &file);
        if name == TEAM_STATE || TEST_ONLY.iter().any(|(f, _, _)| *f == name) {
            continue;
        }
        for s in member_writes(&std::fs::read_to_string(&file).unwrap()) {
            found.push((name.clone(), s));
        }
    }
    let (unexplained, bad) = reconcile(&found, MEMBER_WRITES_ALLOWED);
    assert!(
        unexplained.is_empty(),
        "a member file written outside team_state.rs: {unexplained:#?}"
    );
    assert!(
        bad.is_empty(),
        "MEMBER_WRITES_ALLOWED entries that are stale or give no reason: {bad:#?}"
    );
    // The scanner sees team_state.rs write each file, or the scan above proves nothing.
    let own = member_writes(&std::fs::read_to_string(root.join(TEAM_STATE)).unwrap()).join("\n");
    for file in MEMBER_FILES {
        assert!(own.contains(file), "team_state.rs writes {file}: {own}");
    }
}

const TEAM_STATE: &str = "src/agents/team_state.rs";
const MEMBER_FILES: &[&str] = &["\"record.json\"", "\"desired.json\"", "\"view.json\""];
/// PM call 13: a statement whose code holds any of these is a writer. The code is masked, so whitespace and comments
/// inside a path (`std :: fs /* c */ :: write`) never hide one.
const WRITER_TOKENS: &[&str] = &[
    "write",
    "create",
    "rename",
    "publish",
    "claim",
    "OpenOptions",
];
/// PM call 13: reviewed false findings, (file, the statement as `member_writes` prints it, why it writes nothing).
/// Starts empty; an entry is added only with its reason, in review.
const MEMBER_WRITES_ALLOWED: &[(&str, &str, &str)] = &[];

/// The statements of `src` that name a member file and hold a writer token (PM call 13). The token is read from the
/// code (`mask`: comments and literals blank, test items kept, so their `;` still ends them); the file name from the
/// text (comments and every `#[cfg(test)]` item blank, literals kept). Both keep every byte position, and every
/// boundary is an ASCII `;`, `{` or `}`, so one slice of each is the same statement.
fn member_writes(src: &str) -> Vec<String> {
    let code = mask(src);
    let mut text = blanked(src, false).into_bytes();
    let spans = test_spans(code.as_bytes());
    blank_spans(&mut text, &spans);
    let text = String::from_utf8(text).expect("whole characters became spaces");
    let mut found = Vec::new();
    let mut start = 0;
    for (k, c) in code.bytes().chain(std::iter::once(b';')).enumerate() {
        if !matches!(c, b';' | b'{' | b'}') {
            continue;
        }
        let end = k.min(code.len());
        let (stmt, live) = (&code[start..end], &text[start..end]);
        if WRITER_TOKENS.iter().any(|w| stmt.contains(w))
            && MEMBER_FILES.iter().any(|f| live.contains(f))
        {
            found.push(live.split_whitespace().collect::<Vec<_>>().join(" "));
        }
        start = end + 1;
    }
    found
}

/// The findings (file, statement) no `allowed` entry explains, and the `allowed` entries that are stale (explain no
/// finding) or give no reason.
fn reconcile(
    found: &[(String, String)],
    allowed: &[(&str, &str, &str)],
) -> (Vec<String>, Vec<String>) {
    let unexplained = found
        .iter()
        .filter(|(f, s)| !allowed.iter().any(|(af, a, _)| f == af && s == a))
        .map(|(f, s)| format!("{f}: {s}"))
        .collect();
    let bad = allowed
        .iter()
        .filter(|(af, a, why)| {
            why.trim().is_empty() || !found.iter().any(|(f, s)| f == af && s == a)
        })
        .map(|(af, a, _)| format!("{af}: {a}"))
        .collect();
    (unexplained, bad)
}

/// `file` under `root`, with `/` separators.
fn rel(root: &Path, file: &Path) -> String {
    file.strip_prefix(root)
        .unwrap()
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

/// PM call 14: `parent` declares module `name` exactly once at file level, and that once is `#[cfg(test)] mod <name>;`
/// with no `#[path]`. Read from the code (comments and literals blank): a comment or a string never declares.
fn declares(parent: &str, name: &str) -> bool {
    let code = mask(parent);
    let squeeze = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let target = format!("mod{name}");
    let (mut depth, mut start, mut items) = (0i32, 0usize, Vec::new());
    for (k, c) in code.bytes().enumerate() {
        match c {
            b'{' => {
                if depth == 0 {
                    items.push(squeeze(&code[start..k]) + "{");
                }
                depth += 1;
            }
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    start = k + 1;
                }
            }
            b';' if depth == 0 => {
                items.push(squeeze(&code[start..=k]));
                start = k + 1;
            }
            _ => {}
        }
    }
    let named: Vec<&String> = items
        .iter()
        .filter(|i| {
            let body = i
                .strip_suffix(';')
                .or_else(|| i.strip_suffix('{'))
                .unwrap_or(i);
            let head = body.strip_suffix(&target);
            head.is_some_and(|h| {
                h.is_empty() || h.ends_with(']') || h.ends_with(')') || h.ends_with("pub")
            })
        })
        .collect();
    named.len() == 1
        && named[0].ends_with(';')
        && named[0].contains("#[cfg(test)]")
        && !named[0].contains("#[path")
}

/// True when `src`'s code (comments and literals blank) holds a `#[path]` attribute whose literal names `file`.
fn paths_to(src: &str, file: &str) -> bool {
    let (code, text) = (mask(src), blanked(src, false));
    let base = file.rsplit('/').next().unwrap_or(file);
    code.match_indices("#[path").any(|(at, _)| {
        let end = code[at..].find(']').map_or(code.len(), |e| at + e);
        text[at..end]
            .split('"')
            .nth(1)
            .is_some_and(|lit| lit.rsplit('/').next() == Some(base))
    })
}

/// Files compiled only into tests (W2, PM call 14): (file, its parent, its module name). None is declared with
/// `#[path]`: the twelve that were beside their parent live in the parent's own folder.
const TEST_ONLY: &[(&str, &str, &str)] = &[
    ("src/agents/scope/tests.rs", "src/agents/scope.rs", "tests"),
    ("src/session/tests.rs", "src/session/mod.rs", "tests"),
    ("src/goals/tests.rs", "src/goals/mod.rs", "tests"),
    (
        "src/agents/outcome_fixture.rs",
        "src/agents/mod.rs",
        "outcome_fixture",
    ),
    (
        "src/agents/board/hc_tests.rs",
        "src/agents/board.rs",
        "hc_tests",
    ),
    (
        "src/agents/core_fixture.rs",
        "src/agents/mod.rs",
        "core_fixture",
    ),
    ("src/agents/board/tests.rs", "src/agents/board.rs", "tests"),
    (
        "src/agents/notebook/news/tests.rs",
        "src/agents/notebook/news.rs",
        "tests",
    ),
    (
        "src/agents/notebook/news/notice_tests.rs",
        "src/agents/notebook/news.rs",
        "notice_tests",
    ),
    (
        "src/agents/notebook/tests.rs",
        "src/agents/notebook.rs",
        "tests",
    ),
    (
        "src/agents/notebook/fault_tests.rs",
        "src/agents/notebook.rs",
        "fault_tests",
    ),
    (
        "src/agents/notebook/rebuild_tests.rs",
        "src/agents/notebook.rs",
        "rebuild_tests",
    ),
    (
        "src/agents/notebook/verb_tests.rs",
        "src/agents/notebook.rs",
        "verb_tests",
    ),
    (
        "src/agents/notebook/notes_tests.rs",
        "src/agents/notebook.rs",
        "notes_tests",
    ),
    (
        "src/agents/message/peek_tests.rs",
        "src/agents/message.rs",
        "peek_tests",
    ),
    (
        "src/agents/cascade/tests.rs",
        "src/agents/cascade.rs",
        "tests",
    ),
    (
        "src/agents/cascade/crash.rs",
        "src/agents/cascade.rs",
        "crash",
    ),
    (
        "src/agents/cascade_fixture.rs",
        "src/agents/mod.rs",
        "cascade_fixture",
    ),
    (
        "src/agents/core_launch/forward_tests.rs",
        "src/agents/core_launch.rs",
        "forward_tests",
    ),
    (
        "src/agents/core_launch/crash.rs",
        "src/agents/core_launch.rs",
        "crash",
    ),
    (
        "src/agents/core_launch/hooks.rs",
        "src/agents/core_launch.rs",
        "hooks",
    ),
    (
        "src/agents/gens/publish_tests.rs",
        "src/agents/gens.rs",
        "publish_tests",
    ),
    (
        "src/agents/gens/ready_tests.rs",
        "src/agents/gens.rs",
        "ready_tests",
    ),
    (
        "src/agents/gens/held_tests.rs",
        "src/agents/gens.rs",
        "held_tests",
    ),
    (
        "src/agents/occupancy/caller_tests.rs",
        "src/agents/occupancy.rs",
        "caller_tests",
    ),
    (
        "src/agents/occupancy/managed_tests.rs",
        "src/agents/occupancy.rs",
        "managed_tests",
    ),
    (
        "src/agents/occupancy/reserve_tests.rs",
        "src/agents/occupancy.rs",
        "reserve_tests",
    ),
    (
        "src/agents/occupancy/table_tests.rs",
        "src/agents/occupancy.rs",
        "table_tests",
    ),
    (
        "src/agents/outcome/tests.rs",
        "src/agents/outcome.rs",
        "tests",
    ),
    ("src/agents/ping/tests.rs", "src/agents/ping.rs", "tests"),
    (
        "src/agents/life_fixture.rs",
        "src/agents/mod.rs",
        "life_fixture",
    ),
    (
        "src/agents/member_target/tests.rs",
        "src/agents/member_target.rs",
        "tests",
    ),
    (
        "src/agents/membership/tests.rs",
        "src/agents/membership.rs",
        "tests",
    ),
    (
        "src/agents/registry/hc_tests.rs",
        "src/agents/registry.rs",
        "hc_tests",
    ),
    (
        "src/agents/resume/tests.rs",
        "src/agents/resume.rs",
        "tests",
    ),
    (
        "src/agents/reconcile_await_tests.rs",
        "src/agents/mod.rs",
        "reconcile_await_tests",
    ),
    (
        "src/agents/reconcile_observe_tests.rs",
        "src/agents/mod.rs",
        "reconcile_observe_tests",
    ),
    (
        "src/agents/reconcile_restore_tests.rs",
        "src/agents/mod.rs",
        "reconcile_restore_tests",
    ),
    (
        "src/agents/reconcile_run_tests.rs",
        "src/agents/mod.rs",
        "reconcile_run_tests",
    ),
    (
        "src/agents/reconcile_tests.rs",
        "src/agents/mod.rs",
        "reconcile_tests",
    ),
    (
        "src/agents/reconcile_up_tests.rs",
        "src/agents/mod.rs",
        "reconcile_up_tests",
    ),
    (
        "src/agents/reconcile_verb_race_tests.rs",
        "src/agents/mod.rs",
        "reconcile_verb_race_tests",
    ),
    (
        "src/agents/reconcile_verb_tests.rs",
        "src/agents/mod.rs",
        "reconcile_verb_tests",
    ),
    (
        "src/agents/recover_crash_tests.rs",
        "src/agents/mod.rs",
        "recover_crash_tests",
    ),
    (
        "src/agents/recover_fresh_tests.rs",
        "src/agents/mod.rs",
        "recover_fresh_tests",
    ),
    (
        "src/agents/recover_gate_tests.rs",
        "src/agents/mod.rs",
        "recover_gate_tests",
    ),
    (
        "src/agents/recover_tests.rs",
        "src/agents/mod.rs",
        "recover_tests",
    ),
    (
        "src/agents/session_report_tests.rs",
        "src/agents/mod.rs",
        "session_report_tests",
    ),
    (
        "src/agents/spawn/hc_tests.rs",
        "src/agents/spawn.rs",
        "hc_tests",
    ),
    (
        "src/agents/stop_hc_tests.rs",
        "src/agents/mod.rs",
        "stop_hc_tests",
    ),
    (
        "src/agents/team_mail/tests.rs",
        "src/agents/team_mail.rs",
        "tests",
    ),
    (
        "src/agents/team_state/record_write_tests.rs",
        "src/agents/team_state.rs",
        "record_write_tests",
    ),
    (
        "src/agents/team_state/view_tests.rs",
        "src/agents/team_state.rs",
        "view_tests",
    ),
    ("src/agents/tree/tests.rs", "src/agents/tree.rs", "tests"),
    (
        "src/agents/kept_retire_tests.rs",
        "src/agents/mod.rs",
        "kept_retire_tests",
    ),
    (
        "src/agents/up/retire_tests.rs",
        "src/agents/up/mod.rs",
        "retire_tests",
    ),
    (
        "src/agents/up/existing_tests.rs",
        "src/agents/up/mod.rs",
        "existing_tests",
    ),
    (
        "src/agents/up/publish_tests/ensure.rs",
        "src/agents/up/publish_tests.rs",
        "ensure",
    ),
    (
        "src/agents/up/publish_tests.rs",
        "src/agents/up/mod.rs",
        "publish_tests",
    ),
    (
        "src/agents/up/leader_tests.rs",
        "src/agents/up/mod.rs",
        "leader_tests",
    ),
    (
        "src/agents/up/reenter_tests.rs",
        "src/agents/up/mod.rs",
        "reenter_tests",
    ),
    (
        "src/agents/up/tests/create.rs",
        "src/agents/up/tests.rs",
        "create",
    ),
    ("src/agents/up/tests.rs", "src/agents/up/mod.rs", "tests"),
    (
        "src/agents/up/index/tests.rs",
        "src/agents/up/index.rs",
        "tests",
    ),
    (
        "src/agents/kept_tests.rs",
        "src/agents/mod.rs",
        "kept_tests",
    ),
    (
        "src/agents/view_bind_tests.rs",
        "src/agents/mod.rs",
        "view_bind_tests",
    ),
    (
        "src/agents/view_hc_tests.rs",
        "src/agents/mod.rs",
        "view_hc_tests",
    ),
    (
        "src/agents/view_hc_tests/restore_tests.rs",
        "src/agents/view_hc_tests.rs",
        "restore_tests",
    ),
    ("src/caller_hc_tests.rs", "src/lib.rs", "caller_hc_tests"),
    (
        "src/caller_hc_tests/k2_tests.rs",
        "src/caller_hc_tests.rs",
        "k2_tests",
    ),
    (
        "src/caller_hc_tests/present_tests.rs",
        "src/caller_hc_tests.rs",
        "present_tests",
    ),
    (
        "src/caller_hc_tests/stop_tests.rs",
        "src/caller_hc_tests.rs",
        "stop_tests",
    ),
    (
        "src/caller_hc_tests/views_tests.rs",
        "src/caller_hc_tests.rs",
        "views_tests",
    ),
    ("src/sidebar/hc_tests.rs", "src/sidebar.rs", "hc_tests"),
    ("src/sidebar/kept_tests.rs", "src/sidebar.rs", "kept_tests"),
    ("src/sidebar/jobs/tests.rs", "src/sidebar/jobs.rs", "tests"),
    ("src/sidebar/keys/tests.rs", "src/sidebar/keys.rs", "tests"),
    ("src/sidebar/pick/tests.rs", "src/sidebar/pick.rs", "tests"),
    ("src/testing.rs", "src/lib.rs", "testing"),
    (
        "src/agents/leader_resume_tests.rs",
        "src/agents/mod.rs",
        "leader_resume_tests",
    ),
    (
        "src/agents/reconcile_pass_tests.rs",
        "src/agents/mod.rs",
        "reconcile_pass_tests",
    ),
    (
        "src/agents/stop_gen_tests.rs",
        "src/agents/mod.rs",
        "stop_gen_tests",
    ),
    (
        "src/agents/notebook/tests.rs",
        "src/agents/notebook.rs",
        "tests",
    ),
    (
        "src/agents/notebook/fault_tests.rs",
        "src/agents/notebook.rs",
        "fault_tests",
    ),
    (
        "src/agents/notebook/rebuild_tests.rs",
        "src/agents/notebook.rs",
        "rebuild_tests",
    ),
    (
        "src/agents/notebook/verb_tests.rs",
        "src/agents/notebook.rs",
        "verb_tests",
    ),
    (
        "src/agents/notebook/notes_tests.rs",
        "src/agents/notebook.rs",
        "notes_tests",
    ),
    (
        "src/agents/notebook/news/tests.rs",
        "src/agents/notebook/news.rs",
        "tests",
    ),
    (
        "src/agents/notebook/news/notice_tests.rs",
        "src/agents/notebook/news.rs",
        "notice_tests",
    ),
    (
        "src/agents/message/peek_tests.rs",
        "src/agents/message.rs",
        "peek_tests",
    ),
    ("src/agents/adopt/tests.rs", "src/agents/adopt.rs", "tests"),
    (
        "src/agents/adopt/replay_tests.rs",
        "src/agents/adopt.rs",
        "replay_tests",
    ),
    (
        "src/agents/adopt/from_tests.rs",
        "src/agents/adopt.rs",
        "from_tests",
    ),
    (
        "src/agents/adopt/order_tests.rs",
        "src/agents/adopt.rs",
        "order_tests",
    ),
    (
        "src/agents/adopt/bar_tests.rs",
        "src/agents/adopt.rs",
        "bar_tests",
    ),
    (
        "src/agents/adopt/view/tests.rs",
        "src/agents/adopt/view.rs",
        "tests",
    ),
    (
        "src/agents/board/adopt_tests.rs",
        "src/agents/board.rs",
        "adopt_tests",
    ),
    (
        "src/agents/message/prelife_stop_tests.rs",
        "src/agents/message.rs",
        "prelife_stop_tests",
    ),
    (
        "src/agents/prelife/tests.rs",
        "src/agents/prelife.rs",
        "tests",
    ),
    (
        "src/agents/team_state/life_guard_tests.rs",
        "src/agents/team_state.rs",
        "life_guard_tests",
    ),
    (
        "src/agents/spawn/role_tests.rs",
        "src/agents/spawn.rs",
        "role_tests",
    ),
    (
        "src/agents/tree/tests/role_tests.rs",
        "src/agents/tree/tests.rs",
        "role_tests",
    ),
    (
        "src/agents/spawn/hc_tests/race.rs",
        "src/agents/spawn/hc_tests.rs",
        "race",
    ),
    (
        "src/agents/prelife_tests.rs",
        "src/agents/mod.rs",
        "prelife_tests",
    ),
    (
        "src/agents/prelife_slot_tests.rs",
        "src/agents/mod.rs",
        "prelife_slot_tests",
    ),
    (
        "src/agents/adopt_fixture.rs",
        "src/agents/mod.rs",
        "adopt_fixture",
    ),
    (
        "src/agents/prelife_fixture.rs",
        "src/agents/mod.rs",
        "prelife_fixture",
    ),
    (
        "src/agents/adopt/route_tests.rs",
        "src/agents/adopt.rs",
        "route_tests",
    ),
    ("src/agents/adopt/crash.rs", "src/agents/adopt.rs", "crash"),
];

#[test]
fn windows_live_rmux_commands_share_the_private_environment() {
    let source = repo_file("tests/live_windows.rs");
    let constructor = r#"Command::new("rmux")"#;
    assert_eq!(
        source.matches(constructor).count(),
        1,
        "every Windows rmux invocation must use the private-environment helper"
    );
    let helper = source
        .split_once("fn rmux(&self) -> Command {")
        .expect("the Windows fixture needs an rmux command helper")
        .1
        .split_once("\n    }")
        .unwrap()
        .0;
    let lines: Vec<_> = helper
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(
        lines,
        [
            r#"let mut command = Command::new("rmux");"#,
            "self.core.apply(&mut command);",
            r#"command.arg("-L").arg(&self.socket);"#,
            "command",
        ]
    );
}

#[test]
fn windows_live_skips_missing_rmux_before_requiring_core() {
    let source = repo_file("tests/live_windows.rs");
    let before_core = source
        .split_once("private_core::PrivateCore::installed()")
        .unwrap()
        .0;
    assert!(
        before_core.contains(r#"if mux_agent::mux::find_on_path("rmux.exe", &path).is_none() {"#)
    );
    assert!(before_core.contains("return None;"));
}

// Release rules (spec D7): `main` is source-only; the marketplace installs the `dist` ref, which the release
// workflow writes as the tagged tree plus `scripts/bin/` and its `SHA256SUMS`.

fn repo_file(path: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
}

/// `line` without its `#` comment: a `#` that starts a word outside quotes, as in YAML and sh. Enough for
/// workflow lines; `${#x}` and `a#b` are not comments.
fn strip_comment(line: &str) -> &str {
    let (mut single, mut double) = (false, false);
    let mut prev = ' ';
    for (i, c) in line.char_indices() {
        match c {
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            '#' if !single && !double && prev.is_whitespace() => return &line[..i],
            _ => {}
        }
        prev = c;
    }
    line
}

/// The code lines of job `name` in a workflow: from `  name:` to the next two-space key, comments stripped,
/// trimmed, blanks dropped.
fn job_lines(workflow: &str, name: &str) -> Vec<String> {
    let head = format!("  {name}:");
    let mut lines = workflow.lines().skip_while(|l| l.trim_end() != head);
    assert!(lines.next().is_some(), "no job {name}");
    lines
        .take_while(|l| l.is_empty() || l.starts_with("   "))
        .map(|l| strip_comment(l).trim())
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

/// Index of the first code line holding `needle`, when it refuses: that line, or the next code line of the same
/// step, runs `exit 1`. None when no code line holds `needle` or it does not exit.
fn refusal(lines: &[String], needle: &str) -> Option<usize> {
    let at = lines.iter().position(|l| l.contains(needle))?;
    let step_end = lines[at + 1..]
        .iter()
        .position(|l| l.starts_with("- "))
        .map_or(lines.len(), |p| at + 1 + p);
    let exits = |l: &String| l.contains("exit 1");
    (exits(&lines[at]) || lines[at + 1..step_end].first().is_some_and(exits)).then_some(at)
}

/// Index of the first line of `lines` containing `needle`.
fn line_of(lines: &[String], needle: &str) -> usize {
    lines
        .iter()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no line contains {needle:?} in {lines:#?}"))
}

#[test]
fn marketplace_pins_dist_ref() {
    let market: serde_json::Value =
        serde_json::from_str(&repo_file(".claude-plugin/marketplace.json")).unwrap();
    let plugins = market["plugins"].as_array().unwrap();
    assert_eq!(plugins.len(), 1);
    assert_eq!(
        plugins[0]["source"],
        serde_json::json!({"source": "github", "repo": "D0n9X1n/mux-agents", "ref": "dist"})
    );
    // main never carries the packaged binaries.
    assert!(
        repo_file(".gitignore")
            .lines()
            .any(|l| l == "/scripts/bin/")
    );
}

#[test]
fn release_validate_checks_tag_sha() {
    let release = repo_file(".github/workflows/release.yml");
    let validate = job_lines(&release, "validate");
    let resolve = line_of(&validate, r#"git rev-parse "$TAG^{commit}""#);
    let refuse = refusal(&validate, r#"!= "$GITHUB_SHA""#).expect("validate refuses a moved tag");
    let gate = line_of(&validate, "scripts/release/gate.sh");
    assert!(resolve < refuse && refuse < gate, "{validate:#?}");
    // contents: write appears once, in publish; nothing runs PowerShell.
    assert_eq!(release.matches("contents: write").count(), 1);
    assert!(job_lines(&release, "publish").contains(&"contents: write".to_string()));
    assert!(!release.contains("pwsh") && !release.contains(".ps1"));
}

#[test]
fn release_publish_rechecks_remote_tag() {
    let release = repo_file(".github/workflows/release.yml");
    let publish = job_lines(&release, "publish");
    let assemble = line_of(&publish, "package.sh --assemble scripts/bin");
    let remote = line_of(
        &publish,
        r#"git ls-remote origin "refs/tags/$TAG" "refs/tags/$TAG^{}""#,
    );
    let refuse = refusal(&publish, "no longer points at").expect("publish refuses a moved tag");
    let add = line_of(&publish, "git add -f scripts/bin");
    let push = line_of(&publish, "git push");
    let create = line_of(&publish, "gh release create");
    assert!(
        assemble < remote && remote < refuse && refuse < add && add < push && push < create,
        "{publish:#?}"
    );
    // Every checkout leaves no credentials behind.
    let checkouts = release.matches("actions/checkout@").count();
    assert!(checkouts > 0);
    assert_eq!(
        release.matches("persist-credentials: false").count(),
        checkouts
    );
}

// The guard tests above must fail when a refusal is commented out or no longer exits.
#[test]
fn release_refusal_needs_live_exit() {
    let job = |body: &str| {
        let workflow =
            format!("jobs:\n  j:\n    steps:\n      - run: |\n{body}      - run: next\n");
        job_lines(&workflow, "j")
    };
    let needle = r#"!= "$GITHUB_SHA""#;
    let live = r#"          if [ "$sha" != "$GITHUB_SHA" ]; then echo refused; exit 1; fi"#;
    assert!(refusal(&job(&format!("{live}\n")), needle).is_some());
    assert!(
        refusal(
            &job(&format!("{}\n", live.replacen("if", "# if", 1))),
            needle
        )
        .is_none()
    );
    assert!(
        refusal(
            &job(&format!("{}\n", live.replace("exit 1", "true"))),
            needle
        )
        .is_none()
    );
    let split = "          if [ \"$sha\" != \"$GITHUB_SHA\" ]; then echo refused\n            exit 1\n          fi\n";
    assert!(refusal(&job(split), needle).is_some());
    let commented = "          if [ \"$sha\" != \"$GITHUB_SHA\" ]; then echo refused\n            # exit 1\n          fi\n";
    assert!(refusal(&job(commented), needle).is_none());
    // `${#x}`, a quoted `#` and a word holding `#` are code.
    assert_eq!(
        strip_comment(r#"n=${#x} "a # b" c#d # note"#),
        r#"n=${#x} "a # b" c#d "#
    );
}

#[test]
fn release_publish_keeps_dist_monotonic() {
    let release = repo_file(".github/workflows/release.yml");
    let publish = job_lines(&release, "publish");
    // One publish at a time, and a queued one is never cancelled.
    assert!(
        publish.contains(&"group: release-dist".to_string()),
        "{publish:#?}"
    );
    assert!(
        publish.contains(&"cancel-in-progress: false".to_string()),
        "{publish:#?}"
    );
    // The dist decision refuses before anything is added or pushed; the push leases the dist it read.
    let decide = refusal(&publish, "scripts/release/gate.sh --dist")
        .expect("publish refuses an older release");
    let add = line_of(&publish, "git add -f scripts/bin");
    let push = line_of(&publish, "git push");
    assert!(decide < add && add < push, "{publish:#?}");
    assert!(
        publish[push].contains("--force-with-lease=refs/heads/dist:"),
        "{}",
        publish[push]
    );
    assert!(!release.contains(" --force ") && !release.contains("push --force\n"));
}

// A token on a command line is visible to every process on the runner; git reads it from the environment instead.
fn assert_token_off_argv(path: &str) {
    for line in repo_file(path).lines().map(strip_comment) {
        for bad in ["x-access-token:$", "${{ secrets", "TOKEN@", "TOKEN}@"] {
            assert!(!line.contains(bad), "{path}: {bad:?} in {line}");
        }
        for (at, _) in line.match_indices("://") {
            let url: String = line[at..]
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\''))
                .collect();
            assert!(!url.contains('@'), "{path}: credentials in URL {url}");
        }
    }
}

#[test]
fn release_token_never_in_argv() {
    assert_token_off_argv(".github/workflows/release.yml");
}

// The wiki publish workflow: the sh publisher mirrors wiki/ into a plain clone; git reads the token from the
// credential helper environment on the clone and the push, never from a URL.
#[test]
fn wiki_publish_runs_sh_with_token_off_argv() {
    let wiki = repo_file(".github/workflows/publish-wiki.yml");
    let publish = job_lines(&wiki, "publish");
    let clone = line_of(
        &publish,
        r#"git clone "https://github.com/${GITHUB_REPOSITORY}.wiki.git" wiki-repo"#,
    );
    let mirror = line_of(
        &publish,
        r#"sh scripts/wiki/publish.sh wiki wiki-repo "$GITHUB_SHA""#,
    );
    let push = line_of(&publish, "git -C wiki-repo push origin HEAD:master");
    assert!(clone < mirror && mirror < push, "{publish:#?}");
    // The push runs exactly when the mirror step reports a change: its id and the push's condition must agree.
    let id = publish
        .iter()
        .position(|l| l == "id: mirror")
        .unwrap_or_else(|| panic!("no step has exactly `id: mirror`: {publish:#?}"));
    let gate = line_of(&publish, "if: steps.mirror.outputs.changed == 'true'");
    assert!(
        clone < id && id < mirror && mirror < gate && gate < push,
        "{publish:#?}"
    );
    // No other step condition can skip the clone, mirror or push.
    assert_eq!(
        publish
            .iter()
            .skip_while(|l| !l.starts_with("steps:"))
            .filter(|l| l.starts_with("if:"))
            .count(),
        1,
        "{publish:#?}"
    );
    // The helper is set on the clone's and the push's steps only, not the job: the publisher never sees the token.
    let helper = r#"GIT_CONFIG_VALUE_1: '!f() { echo username=x-access-token; echo "password=$GH_TOKEN"; }; f'"#;
    let helpers: Vec<usize> = publish
        .iter()
        .enumerate()
        .filter(|(_, l)| l.as_str() == helper)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(helpers.len(), 2, "{publish:#?}");
    assert!(
        helpers[0] < clone && clone < mirror && mirror < helpers[1] && helpers[1] < push,
        "{publish:#?}"
    );
    assert_token_off_argv(".github/workflows/publish-wiki.yml");
}

// Workflow rules over every file in .github/workflows, read as text: two-space YAML, one key per line. A block is a
// key line and every line after it indented deeper; comments are stripped and blank lines dropped first.

const CI: &str = ".github/workflows/ci.yml";
const RELEASE: &str = ".github/workflows/release.yml";
const WIKI: &str = ".github/workflows/publish-wiki.yml";

/// Every workflow as (path from the repo root, text), sorted by path.
fn workflows() -> Vec<(String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows");
    let mut out: Vec<(String, String)> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".yml") || n.ends_with(".yaml"))
        .map(|n| {
            let path = format!(".github/workflows/{n}");
            let text = repo_file(&path);
            (path, text)
        })
        .collect();
    out.sort();
    out
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The code lines of a workflow, indentation kept: comments stripped, trailing blanks trimmed, blank lines dropped.
fn code_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| strip_comment(l).trim_end().to_string())
        .filter(|l| !l.trim().is_empty())
        .collect()
}

/// The first block whose key line is exactly `head`, indentation included; empty when there is none.
fn block(lines: &[String], head: &str) -> Vec<String> {
    let Some(at) = lines.iter().position(|l| l == head) else {
        return Vec::new();
    };
    let depth = indent(head);
    lines[at..at + 1]
        .iter()
        .chain(lines[at + 1..].iter().take_while(|l| indent(l) > depth))
        .cloned()
        .collect()
}

/// The job names of a workflow, in order.
fn jobs(lines: &[String]) -> Vec<String> {
    block(lines, "jobs:")
        .iter()
        .skip(1)
        .filter(|l| indent(l) == 2)
        .map(|l| l.trim().trim_end_matches(':').to_string())
        .collect()
}

/// Job `name`'s block, looked up under `jobs:` only.
fn job(lines: &[String], name: &str) -> Vec<String> {
    let found = block(&block(lines, "jobs:"), &format!("  {name}:"));
    assert!(!found.is_empty(), "no job {name}");
    found
}

/// A job's steps, each its `- ` line and the lines under it.
fn steps(job: &[String]) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    for line in block(job, "    steps:").iter().skip(1) {
        if line.starts_with("      - ") {
            out.push(vec![line.clone()]);
        } else if let Some(step) = out.last_mut() {
            step.push(line.clone());
        }
    }
    out
}

/// The value of a step's own key (`uses`, `run`, `shell`, ...), not one nested under `with:` or `env:`.
fn step_value<'a>(step: &'a [String], key: &str) -> Option<&'a str> {
    let head = format!("{key}:");
    let first = step[0].trim_start().strip_prefix("- ").unwrap();
    std::iter::once(first)
        .chain(
            step[1..]
                .iter()
                .filter(|l| indent(l) == 8)
                .map(|l| l.trim()),
        )
        .find_map(|l| l.strip_prefix(head.as_str()).map(str::trim))
}

/// A job's `needs:`, as names.
fn needs(job: &[String]) -> Vec<String> {
    job.iter()
        .filter(|l| indent(l) == 4)
        .find_map(|l| l.trim().strip_prefix("needs:"))
        .map(|v| {
            v.trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

// A failing step that does not fail the job is a check that cannot go red.
#[test]
fn no_continue_on_error() {
    for (path, text) in workflows() {
        for line in code_lines(&text) {
            assert!(!line.contains("continue-on-error"), "{path}: {line}");
        }
    }
}

// Nothing is published unless the tag passed validate and every binary built.
#[test]
fn publish_needs_validate_and_build() {
    let release = code_lines(&repo_file(RELEASE));
    assert_eq!(jobs(&release), ["validate", "build", "publish"]);
    assert!(needs(&job(&release, "validate")).is_empty());
    assert_eq!(needs(&job(&release, "build")), ["validate"]);
    assert_eq!(needs(&job(&release, "publish")), ["validate", "build"]);
}

// Each workflow reads contents at the top; a write grant lives only on the one job that pushes.
#[test]
fn permissions_minimal_per_job() {
    const WRITERS: [(&str, &str); 2] = [(WIKI, "publish"), (RELEASE, "publish")];
    for (path, text) in workflows() {
        let lines = code_lines(&text);
        assert_eq!(
            block(&lines, "permissions:").join("\n"),
            "permissions:\n  contents: read",
            "{path}"
        );
        for line in &lines {
            assert!(
                !line.contains("write-all") && !line.contains("read-all"),
                "{path}: {line}"
            );
        }
        for name in jobs(&lines) {
            let grants = block(&job(&lines, &name), "    permissions:");
            let writes: Vec<&str> = grants
                .iter()
                .skip(1)
                .map(|l| l.trim())
                .filter(|g| !g.ends_with(": read") && !g.ends_with(": none"))
                .collect();
            let want: &[&str] = if WRITERS.contains(&(path.as_str(), name.as_str())) {
                &["contents: write"]
            } else {
                &[]
            };
            assert_eq!(writes, want, "{path} job {name}");
        }
    }
}

// A persisted checkout token is readable by every later step of the job.
#[test]
fn checkout_persist_credentials_false() {
    for (path, text) in workflows() {
        let lines = code_lines(&text);
        // Every checkout in the text is a step the parser found, so none escapes the check.
        let mut seen = 0;
        let total = lines
            .iter()
            .filter(|l| l.contains("actions/checkout@"))
            .count();
        for name in jobs(&lines) {
            for step in steps(&job(&lines, &name)) {
                if step_value(&step, "uses").is_some_and(|u| u.starts_with("actions/checkout@")) {
                    seen += 1;
                    let with = block(&step, "        with:");
                    assert!(
                        with.iter()
                            .any(|l| l.trim() == "persist-credentials: false"),
                        "{path} job {name}: {step:#?}"
                    );
                }
            }
        }
        assert!(
            seen > 0 && seen == total,
            "{path}: {seen} of {total} checkouts"
        );
    }
}

// CI runs on every pull request and every push to main; a release on a version tag; the wiki on main and by hand.
#[test]
fn required_triggers() {
    let paths: Vec<String> = workflows().into_iter().map(|(p, _)| p).collect();
    assert_eq!(paths, [CI, WIKI, RELEASE]);
    let on = |path: &str| block(&code_lines(&repo_file(path)), "on:").join("\n");
    assert_eq!(
        on(CI),
        "on:\n  pull_request:\n  push:\n    branches: [main]"
    );
    assert_eq!(
        on(RELEASE),
        "on:\n  push:\n    tags: ['v[0-9]+.[0-9]+.[0-9]+']"
    );
    assert_eq!(
        on(WIKI),
        "on:\n  push:\n    branches: [main]\n  workflow_dispatch:"
    );
}

// Branch protection requires lint, test (<os>) for three OSes and integration (<os>) for two: the job ids and matrices
// make those names, and a job-level name: would rename them.
#[test]
fn ci_test_job_named_test() {
    let ci = code_lines(&repo_file(CI));
    let names = jobs(&ci);
    for want in ["lint", "test", "integration"] {
        assert!(names.iter().any(|n| n == want), "{names:?}");
    }
    for name in &names {
        let renamed = job(&ci, name)
            .iter()
            .any(|l| indent(l) == 4 && l.trim_start().starts_with("name:"));
        assert!(!renamed, "job {name} has a name:");
    }
    let lint = job(&ci, "lint");
    assert!(lint.iter().any(|l| l == "    runs-on: ubuntu-latest"));
    assert!(block(&lint, "    strategy:").is_empty());
    for (name, oses) in [
        ("test", "[ubuntu-latest, macos-latest, windows-latest]"),
        ("plugin", "[ubuntu-latest, macos-latest, windows-latest]"),
        ("integration", "[ubuntu-latest, macos-latest]"),
    ] {
        let j = job(&ci, name);
        assert_eq!(
            block(&j, "    strategy:").join("\n"),
            format!("    strategy:\n      fail-fast: false\n      matrix:\n        os: {oses}"),
            "job {name}"
        );
        assert!(
            j.iter().any(|l| l == "    runs-on: ${{ matrix.os }}"),
            "job {name}"
        );
    }
}

#[test]
fn integration_runs_cli_tests_with_fake_client() {
    let ci = repo_file(CI);
    for (name, before, after) in [
        (
            "integration",
            "- name: Live preflight",
            "- name: Fake client tests",
        ),
        (
            "integration-windows",
            "- name: Clippy with the live tests",
            "- name: Fake client tests",
        ),
    ] {
        let lines = job_lines(&ci, name);
        let at = line_of(&lines, "- name: CLI tests that need the fake client");
        assert_eq!(lines[at + 1], "shell: bash", "{name}");
        assert_eq!(
            lines[at + 2],
            "run: cargo test --features live,test-panic --locked --test cli",
            "{name}"
        );
        let previous = lines[..at].iter().rfind(|line| line.starts_with("- name:"));
        assert_eq!(previous.map(String::as_str), Some(before), "{name}");
        assert_eq!(lines[at + 3], after, "{name}");
    }
}

// outcome-2 call 14, build checklist 4 (o2 call 23): no live-harness child runs unbounded. Every child the live
// harnesses and the fake client start goes through `tests/support/bounded.rs` (`output` or a watched `spawn`).
#[test]
fn live_harness_subprocesses_are_bounded() {
    let calls = [".output()", ".spawn()", ".status()"];
    for file in [
        "tests/live.rs",
        "tests/live_windows.rs",
        "tests/support/mod.rs",
        // The core's supervisor lives on, so the core is started under bounded's start lock too.
        "tests/support/private_core.rs",
        "src/bin/fake-client.rs",
        // a3c call 48: the crash-point children run through the same bounded runner.
        "tests/crash_point.rs",
    ] {
        let text = repo_file(file);
        let bare: Vec<&str> = text
            .lines()
            .filter(|l| calls.iter().any(|c| l.contains(c)))
            .collect();
        assert!(bare.is_empty(), "{file}: unbounded child: {bare:?}");
    }
}

// outcome-2 Task 7: every live job runs the fake client's own tests right after the CLI tests, then its live tests.
#[test]
fn integration_runs_the_fake_client_tests() {
    let ci = repo_file(CI);
    for (name, after) in [
        ("integration", "- name: Live tests"),
        ("integration-windows", "- name: Windows live tests"),
    ] {
        let lines = job_lines(&ci, name);
        let at = line_of(&lines, "- name: Fake client tests");
        assert_eq!(
            lines[at - 3],
            "- name: CLI tests that need the fake client",
            "{name}"
        );
        let run = [
            "shell: bash",
            "run: |",
            "cargo test --features live,test-panic --locked --test fake_client_bg",
            "cargo test --features live,test-panic --locked --bin fake-client",
        ];
        assert_eq!(&lines[at + 1..at + 5], run, "{name}");
        assert_eq!(lines[at + 5], after, "{name}");
    }
}

// What each CI job runs, in order: the Rust gates and the shims on every OS, the live, release and wiki suites on
// Linux and macOS, the scripts' lint, and a check of every release target.
#[test]
fn ci_jobs_run_cargo_and_sh() {
    let ci = repo_file(CI);
    let ordered = |name: &str, wants: &[&str]| {
        let lines = job_lines(&ci, name);
        let at: Vec<usize> = wants.iter().map(|w| line_of(&lines, w)).collect();
        assert!(at.windows(2).all(|p| p[0] < p[1]), "job {name}: {at:?}");
    };
    ordered(
        "test",
        &[
            "cargo fmt --check",
            "cargo clippy --all-targets --features test-panic --locked -- -D warnings",
            "cargo test --features test-panic --locked",
            "cargo test --locked --test crash_point",
            "cargo build --release --locked",
            "cargo test --release --features test-panic --locked --test panic",
        ],
    );
    let test = job_lines(&ci, "test");
    line_of(&test, "sh tests/shim.sh");
    // The shortcut cases run under bash and zsh on Linux and macOS, and under Git Bash on Windows.
    line_of(&test, "sudo apt-get install -y zsh");
    line_of(&test, "SHIM_SHELLS=bash bash tests/shim.sh");
    line_of(&test, r"cmd //d //c 'tests\shim.cmd'");
    line_of(
        &test,
        r#"exec cmd //d //c "scripts\mux-agent.cmd" list' sh "$PWD""#,
    );
    line_of(&test, r#"echo "TEMP=$RUNNER_TEMP" >> "$GITHUB_ENV""#);
    ordered(
        "integration",
        &[
            "sh scripts/dev/tmux32.sh",
            "cargo test --features live,test-panic --locked --test live",
            // occupy-3 call 24: the resume tests run alone, by their full registered names, after the runner's
            // self-test.
            "sh tests/serial_resume.sh check live",
            "sh tests/serial_resume.sh parallel live",
            "sh tests/serial_resume.sh serial live",
            "sh tests/release.sh",
            "sh tests/wiki.sh",
            "@anthropic-ai/claude-code@2.1.310",
            "sh tests/upgrade.sh",
        ],
    );
    ordered(
        "integration-windows",
        &[
            r#"echo "TEMP=$RUNNER_TEMP" >> "$GITHUB_ENV""#,
            "git fetch -q --depth 1 https://github.com/Helvesec/rmux dfd68c774ca0f4212139a21d37d09c90f75f8bd7",
            "cargo build --locked --bin rmux",
            "cargo clippy --all-targets --features live,test-panic --locked -- -D warnings",
            "sh tests/serial_resume.sh check live_windows",
            "sh tests/serial_resume.sh parallel live_windows --nocapture",
            "sh tests/serial_resume.sh serial live_windows --nocapture",
        ],
    );
    let windows = code_lines(&ci);
    let windows = job(&windows, "integration-windows");
    for want in [
        "    runs-on: windows-latest",
        "      RMUX_ALLOW_INTERNAL_DAEMON_IN_CALLER_JOB: '1'",
        "      MUX_AGENTS_LIVE_REQUIRE: rmux",
    ] {
        assert!(
            windows.iter().any(|l| l == want),
            "integration-windows: {want}"
        );
    }
    ordered(
        "lint",
        &[
            "./actionlint",
            "jq . .claude-plugin/plugin.json .claude-plugin/marketplace.json",
            "xargs -0 shellcheck",
        ],
    );
    let lint = job_lines(&ci, "lint");
    assert!(
        !lint
            .iter()
            .any(|l| l.contains("claude-code@") || l.contains("claude plugin")),
        "lint runs no plugin step: the plugin job does, on three OSes"
    );
    // The plugin tests run on three OSes at the engine the plugin is written against (4b-ii).
    ordered(
        "plugin",
        &[
            "@anthropic-ai/claude-code@2.1.325",
            "claude plugin validate .",
            "claude plugin test .",
        ],
    );
    let cross = job_lines(&ci, "cross");
    line_of(
        &cross,
        r#"cargo check --all-targets --locked --target "$target""#,
    );
    for target in [
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-musl",
        "x86_64-pc-windows-msvc",
        "aarch64-pc-windows-msvc",
    ] {
        line_of(&cross, target);
    }
}

// No PowerShell anywhere: none named, and none by default, since a Windows run step without a shell runs pwsh.
#[test]
fn no_pwsh_in_workflows() {
    for (path, text) in workflows() {
        let lower = text.to_lowercase();
        for bad in ["pwsh", "powershell", ".ps1", "install-module"] {
            assert!(!lower.contains(bad), "{path} names {bad}");
        }
        let lines = code_lines(&text);
        for name in jobs(&lines) {
            let j = job(&lines, &name);
            // A job runs on Windows when its runs-on or its matrix names a Windows runner.
            let on_windows = j
                .iter()
                .filter(|l| l.trim_start().starts_with("runs-on:"))
                .chain(block(&j, "    strategy:").iter())
                .any(|l| l.contains("windows-latest") || l.contains("windows-20"));
            if !on_windows {
                continue;
            }
            for step in steps(&j) {
                if step_value(&step, "run").is_some() {
                    assert_eq!(
                        step_value(&step, "shell"),
                        Some("bash"),
                        "{path} job {name}: {step:#?}"
                    );
                }
            }
        }
    }
}

// Docs, version and repo rules (0.2.0): one version everywhere, nothing needs PowerShell, the README and the skill
// name every platform, the wiki comes in English and Chinese twins, and the checks ported from the Pester suites of
// a96b866 (icons, action pins, export-ignore, merge procedure, old name, wiki) live on here.

const OWNER_WIKI: &str = "https://github.com/D0n9X1n/mux-agents/wiki/";

/// Runs git in the repository: (exit 0, stdout).
fn git(args: &[&str]) -> (bool, String) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(env!("CARGO_MANIFEST_DIR"))
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn tracked() -> Vec<String> {
    git(&["ls-files"]).1.lines().map(String::from).collect()
}

/// A file's lines, CR dropped.
fn file_lines(path: &str) -> Vec<String> {
    repo_file(path)
        .lines()
        .map(|l| l.trim_end_matches('\r').to_string())
        .collect()
}

fn json_file(path: &str) -> serde_json::Value {
    serde_json::from_str(&repo_file(path)).unwrap()
}

/// `version` of Cargo.toml's [package] table.
fn cargo_version() -> String {
    let mut in_package = false;
    for line in file_lines("Cargo.toml") {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
        } else if in_package && let Some(v) = line.strip_prefix("version = \"") {
            return v.trim_end_matches('"').to_string();
        }
    }
    panic!("no [package] version in Cargo.toml");
}

/// Whether a line names PowerShell in any spelling: the shell, its files, its module tooling or Pester.
fn names_powershell(line: &str) -> bool {
    let l = line.to_lowercase();
    [
        "pwsh",
        "powershell",
        ".ps1",
        ".psm1",
        "install-module",
        "pester",
    ]
    .iter()
    .any(|w| l.contains(w))
}

/// The README may name PowerShell only to say none is needed.
fn readme_line_ok(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("no powershell")
        && !["pwsh", ".ps1", ".psm1", "install-module", "pester"]
            .iter()
            .any(|w| l.contains(w))
}

/// The one PowerShell line the skill keeps: how a PowerShell caller runs the entry.
// PM calls 6, 18 (A3c Task 6): the skill names the `views` refusal, the view verbs it covers and what still runs.
#[test]
fn the_skill_names_the_views_refusal() {
    assert!(file_lines("skills/mux-agents/SKILL.md").contains(&SKILL_VIEWS.to_string()));
}
const SKILL_VIEWS: &str = "- `views`: you are an agent whose team's views are down (its multiplexer server is gone): `focus`, `spawn`, `resume`, `sidebar`, `watch` and `placement` refuse until the person runs `up`; `send`, `read`, `report`, `status`, `stop` and `list` (without panes) still work.";
const SKILL_PWSH_NOTE: &str = "The commands below, and the Reply and Listen lines, run as-is in the Bash tool. In PowerShell, prefix `& ` (`& \"<exe>\" send parent …`).";

/// The skill's other PowerShell line: the Shell shortcuts section's source line for a PowerShell profile.
const SKILL_SHORTCUT_PWSH_LINE: &str = "- PowerShell, in `$PROFILE` (the primary shell for the shortcuts on Windows): `. \"<plugin folder>/scripts/shell/mux-agents.ps1\"`";

/// prelife-1c p1c-calls 4 (Task 9): the skill's `limit` line says how a slot held by a pre-v0.3.0 member is freed.
const SKILL_LIMIT_LINE: &str = "- `limit`: the team already has 10 members besides the leader. The message names each member made before v0.3.0 that holds a slot: `mux-agent stop <name>` frees one whose shell is lost or ended (nothing is killed) and stops one that runs; one hc cannot show stays held.";

#[test]
fn the_skill_states_how_a_pre_lifecycle_slot_is_freed() {
    assert!(file_lines("skills/mux-agents/SKILL.md").contains(&SKILL_LIMIT_LINE.to_string()));
}

/// Hooks and their tests may name the old `mux-agent.ps1` (spawn detection keeps accepting a 0.1 command line) and
/// Claude Code's `PowerShell` tool, whose calls the pane watches as it watches Bash.
fn hook_line_ok(line: &str) -> bool {
    line.to_lowercase().contains("mux-agent.ps1")
        || line.contains(r"\.ps1")
        || line.contains("'PowerShell'")
        || line.contains("Bash or PowerShell")
}

#[test]
fn plugin_version_is_0_5_1_and_matches_cargo() {
    assert_eq!(json_file(".claude-plugin/plugin.json")["version"], "0.5.1");
    assert_eq!(cargo_version(), "0.5.1");
    let lock = repo_file("Cargo.lock").replace("\r\n", "\n");
    assert!(
        lock.contains("name = \"mux-agent\"\nversion = \"0.5.1\"\n"),
        "Cargo.lock does not hold mux-agent 0.5.1"
    );
}

#[test]
fn no_pwsh_in_readme_skill_contributing_hooks() {
    let mut bad = Vec::new();
    for line in file_lines("README.md") {
        if names_powershell(&line) && !readme_line_ok(&line) {
            bad.push(format!("README.md: {line}"));
        }
    }
    for line in file_lines("skills/mux-agents/SKILL.md") {
        if names_powershell(&line) && line != SKILL_PWSH_NOTE && line != SKILL_SHORTCUT_PWSH_LINE {
            bad.push(format!("SKILL.md: {line}"));
        }
    }
    for path in ["CONTRIBUTING.md", ".github/pull_request_template.md"] {
        for line in file_lines(path) {
            if names_powershell(&line) {
                bad.push(format!("{path}: {line}"));
            }
        }
    }
    for path in tracked().iter().filter(|p| {
        p.starts_with("hooks/") || p.starts_with("tests/claude/") || p.starts_with("types/")
    }) {
        for line in file_lines(path) {
            if names_powershell(&line) && !hook_line_ok(&line) {
                bad.push(format!("{path}: {line}"));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
    // The skill keeps its note; the pane runs the shim, never PowerShell; spawn detection still takes 0.1 lines.
    assert!(file_lines("skills/mux-agents/SKILL.md").contains(&SKILL_PWSH_NOTE.to_string()));
    assert!(
        file_lines("skills/mux-agents/SKILL.md").contains(&SKILL_SHORTCUT_PWSH_LINE.to_string())
    );
    let register = repo_file("hooks/register.tsx");
    assert!(register.contains(
        r"return ['cmd.exe', '/d', '/c', `${root}\\scripts\\mux-agent.cmd`, 'list', '-All']"
    ));
    assert!(register.contains("return ['sh', `${root}/scripts/mux-agent`, 'list', '-All']"));
    assert!(repo_file("hooks/board.ts").contains(r"mux-agent(\.ps1|\.cmd|\.exe)?"));
}

#[test]
fn readme_skill_name_every_platform_and_mux() {
    // The requirements line lives in the wiki's Usage page; the README keeps the no-PowerShell feature line.
    let readme = file_lines("wiki/Usage.md");
    let platforms = "- rmux 0.10 or later on macOS, Linux or Windows, or tmux 3.2 or later on macOS or Linux, with the caller inside a pane.";
    assert!(
        readme.contains(&platforms.to_string()),
        "wiki Usage requirements line"
    );
    let readme = file_lines("README.md");
    assert!(
        readme.iter().any(|l| l.contains("macOS")
            && l.contains("Linux")
            && l.contains("Windows")
            && l.contains("no PowerShell")),
        "README says it runs natively without PowerShell"
    );
    let skill = file_lines("skills/mux-agents/SKILL.md");
    let when = skill
        .iter()
        .find(|l| l.starts_with("Use this skill inside "))
        .expect("skill's when-to-use line");
    for word in ["rmux 0.10+ pane (Windows, Linux or macOS)", "tmux 3.2"] {
        assert!(when.contains(word), "skill line lacks {word}: {when}");
    }
}

/// One frontmatter scalar as YAML reads it: a double-quoted string (JSON escapes, which YAML's double-quoted style
/// shares) or a plain scalar. A plain scalar holding `: ` or ` #`, or starting with a YAML indicator, is refused:
/// YAML would read it differently or not at all, and a client then loads the file with no frontmatter.
fn yaml_scalar(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.starts_with('"') {
        return serde_json::from_str::<String>(raw)
            .map_err(|e| format!("bad double-quoted scalar {raw}: {e}"));
    }
    if raw.is_empty()
        || raw.contains(": ")
        || raw.ends_with(':')
        || raw.contains(" #")
        || raw.starts_with(|c: char| "'&*!|>%@`#,[]{}-?:".contains(c))
    {
        return Err(format!("unquoted plain scalar YAML misreads: {raw}"));
    }
    Ok(raw.to_string())
}

/// The `key: value` pairs between a file's opening and closing `---` lines, each value read by `yaml_scalar`.
fn frontmatter(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut lines = text.lines();
    if lines.next() != Some("---") {
        return Err("no opening ---".into());
    }
    let mut pairs = Vec::new();
    for line in lines {
        if line == "---" {
            return Ok(pairs);
        }
        let (key, value) = line
            .split_once(':')
            .ok_or_else(|| format!("not key: value: {line}"))?;
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!("bad key: {line}"));
        }
        pairs.push((key.to_string(), yaml_scalar(value)?));
    }
    Err("no closing ---".into())
}

#[test]
fn frontmatter_refuses_an_unquoted_colon_space_and_reads_quoted_values() {
    assert!(frontmatter("---\ndescription: Terminal CLI only: needs tmux\n---\n").is_err());
    assert!(frontmatter("---\ndescription: a # comment\n---\n").is_err());
    assert!(frontmatter("---\nname: x\n").is_err());
    assert_eq!(
        frontmatter(
            "---\nname: mux-agents\ndescription: \"Terminal CLI only: needs \\\"tmux\\\"\"\n---\nbody\n"
        ),
        Ok(vec![
            ("name".to_string(), "mux-agents".to_string()),
            (
                "description".to_string(),
                "Terminal CLI only: needs \"tmux\"".to_string()
            ),
        ])
    );
}

// Every tracked Markdown file with frontmatter parses: a value YAML cannot read drops all the file's fields.
#[test]
fn tracked_frontmatter_parses() {
    let mut seen = 0;
    for path in tracked().iter().filter(|p| p.ends_with(".md")) {
        let text = repo_file(path);
        if text.starts_with("---\n") {
            seen += 1;
            if let Err(e) = frontmatter(&text) {
                panic!("{path}: {e}");
            }
        }
    }
    assert!(seen >= 1, "no frontmatter found; SKILL.md has one");
}

// Terminal CLI only: the skill says where to skip it and forbids forcing it to apply; the README and both wiki
// Usage pages state the rule and name the desktop app.
// The person's /mux-agents:sidebar (Copilot CLI, and Claude Code): only the person runs it (the agent never picks it on
// its own), and each word runs exactly its own form of `sidebar`, so the skill's own text cannot drift into another.
#[test]
fn the_sidebar_skill_runs_one_form_per_word_and_only_when_typed() {
    let fields = frontmatter(&repo_file("skills/sidebar/SKILL.md"))
        .expect("the sidebar skill's frontmatter");
    let field = |key: &str| {
        fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(field("name"), Some("sidebar"));
    assert_eq!(field("disable-model-invocation"), Some("true"));
    assert!(
        field("description").is_some_and(|d| d.starts_with("Terminal CLI only:")),
        "{fields:?}"
    );
    let skill = file_lines("skills/sidebar/SKILL.md");
    for want in [
        "- No word, or `toggle`: `\"<entry>\" sidebar -Toggle`",
        "- `open`: `\"<entry>\" sidebar`",
        "- `close`: `\"<entry>\" sidebar -Close`",
        "- Any other word: run nothing, and answer `usage: /mux-agents:sidebar [open|close|toggle]`.",
        "The word the person typed: $ARGUMENTS",
    ] {
        assert!(
            skill.iter().any(|l| l == want),
            "the sidebar skill lacks {want:?}"
        );
    }
}

#[test]
fn skill_readme_and_wiki_say_terminal_cli_only() {
    let fields =
        frontmatter(&repo_file("skills/mux-agents/SKILL.md")).expect("SKILL.md's frontmatter");
    let field = |key: &str| {
        fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(field("name"), Some("mux-agents"));
    let description = field("description").expect("SKILL.md's description");
    assert!(
        description.starts_with("Terminal CLI only:")
            && description.contains("tmux")
            && description.contains("rmux"),
        "SKILL.md's description: {description}"
    );
    let skill = file_lines("skills/mux-agents/SKILL.md");
    let start = skill
        .iter()
        .position(|l| l == "## When to use")
        .expect("SKILL.md's When to use");
    let when: String = skill[start + 1..]
        .iter()
        .take_while(|l| !l.starts_with("## "))
        .map(|l| format!("{l}\n"))
        .collect();
    for needle in [
        "Claude Code desktop app",
        "web or cloud sessions",
        "IDE chat panels",
        "GitHub Copilot app",
        "headless or SDK runs",
        "Never start a multiplexer or set variables to make it apply",
        "integrated terminal",
    ] {
        assert!(
            when.contains(needle),
            "SKILL.md's When to use lacks {needle:?}: {when}"
        );
    }
    for (path, rule, desktop) in [
        ("README.md", "Terminal CLI only", "desktop app"),
        ("wiki/Usage.md", "Terminal CLI only", "desktop app"),
        ("wiki/Usage-zh-CN.md", "仅限终端 CLI", "桌面应用"),
    ] {
        assert!(
            file_lines(path)
                .iter()
                .any(|l| l.contains(rule) && l.contains(desktop)),
            "{path} does not state {rule:?} naming {desktop:?}"
        );
    }
}

// in a herdr terminal the skill decides by one deterministic answer, `read -Count`, never by judgment: a team
// member (`"member":true`) uses the skill; any other answer uses herdr's own skills.
#[test]
fn skill_decides_a_herdr_terminal_by_read_count() {
    let skill = file_lines("skills/mux-agents/SKILL.md");
    let start = skill
        .iter()
        .position(|l| l == "## When to use")
        .expect("SKILL.md's When to use");
    let when: String = skill[start + 1..]
        .iter()
        .take_while(|l| !l.starts_with("## "))
        .map(|l| format!("{l}\n"))
        .collect();
    for needle in [
        "`HC_TERMINAL_ID`",
        "`\"<entry>\" read -Count`",
        "`\"member\":true`",
        "`hc --skill`",
        "never by judgment",
    ] {
        assert!(
            when.contains(needle),
            "SKILL.md's When to use lacks {needle:?}: {when}"
        );
    }
}

// The person's shortcuts `cc` and `gg`: SKILL.md says how to source them and what they cannot do.
#[test]
fn skill_documents_shell_shortcuts() {
    let skill = file_lines("skills/mux-agents/SKILL.md");
    let start = skill
        .iter()
        .position(|l| l == "## Shell shortcuts")
        .expect("SKILL.md's Shell shortcuts");
    let section: String = skill[start + 1..]
        .iter()
        .take_while(|l| !l.starts_with("## "))
        .map(|l| format!("{l}\n"))
        .collect();
    for needle in [
        "`. \"<plugin folder>/scripts/shell/mux-agents.sh\"`",
        SKILL_SHORTCUT_PWSH_LINE,
        "the plugin's real folder",
        "`MUX_AGENTS_HOME`",
        "shadows the C compiler `cc`",
        "`--%`",
        "`$LASTEXITCODE`",
        "type `claude` or `copilot` for the bare client",
        "Under Git Bash, MSYS rewrites POSIX-looking paths",
    ] {
        assert!(
            section.contains(needle),
            "SKILL.md's Shell shortcuts lacks {needle:?}: {section}"
        );
    }
}

#[test]
fn skill_always_names_its_agents() {
    // Callers always pass -Name with a short kebab name, and the spawn example in the Commands block shows it.
    let skill = file_lines("skills/mux-agents/SKILL.md");
    assert!(
        skill
            .iter()
            .any(|l| l.starts_with("- ") && l.contains("Always pass `-Name <short-kebab-name>`")),
        "SKILL.md's rules tell callers to always pass -Name"
    );
    let spawn = skill
        .iter()
        .find(|l| l.starts_with("\"<entry>\" spawn "))
        .expect("SKILL.md's spawn example");
    assert!(
        spawn.contains(" -Name <name>"),
        "spawn example lacks -Name: {spawn}"
    );
}

#[test]
fn tagline_shared() {
    let readme = file_lines("README.md");
    assert_eq!(readme[2], "# mux-agents");
    // The tagline is the first paragraph after the title.
    let tagline = &readme[4];
    assert!(!tagline.is_empty() && readme[3].is_empty() && readme[5].is_empty());
    assert_eq!(
        json_file(".claude-plugin/plugin.json")["description"],
        *tagline
    );
    assert_eq!(
        json_file(".claude-plugin/marketplace.json")["plugins"][0]["description"],
        *tagline
    );
}

/// Every `](target)` and `src="target"` in a Markdown text.
fn link_targets(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (at, _) in text.match_indices("](") {
        let rest = &text[at + 2..];
        let end = rest.find([')', ' ', '\n', '\t']).unwrap_or(rest.len());
        out.push(rest[..end].to_string());
    }
    for (at, _) in text.match_indices("src=\"") {
        let rest = &text[at + 5..];
        out.push(rest[..rest.find('"').unwrap_or(rest.len())].to_string());
    }
    out
}

#[test]
fn readme_links_absolute() {
    // A relative link breaks on the marketplace page and in a packaged copy (assets/ is export-ignored).
    let targets = link_targets(&repo_file("README.md"));
    assert!(!targets.is_empty());
    let relative: Vec<&String> = targets
        .iter()
        .filter(|t| !t.starts_with("https://"))
        .collect();
    assert!(relative.is_empty(), "{relative:?}");
    // The spawn example in the wiki's command table passes the brief an agent caller needs.
    assert_eq!(
        file_lines("wiki/Usage.md")
            .iter()
            .filter(|l| l.starts_with("| `spawn` |") && l.contains("-BriefFile"))
            .count(),
        1
    );
}

/// GitHub shows one `_Sidebar` on every wiki page, so it is a single bilingual file: no twin, no switch link.
const SIDEBAR: &str = "_Sidebar";

/// The wiki pages, by name without `.md`, sorted, without the shared sidebar. wiki/ is flat: the mirror publishes
/// top-level pages only.
fn wiki_pages() -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("wiki");
    let mut pages = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        assert!(
            entry.file_type().unwrap().is_file(),
            "wiki/{name} is not a file"
        );
        let page = name.strip_suffix(".md");
        let page = page.unwrap_or_else(|| panic!("wiki/{name}")).to_string();
        if page != SIDEBAR {
            pages.push(page);
        }
    }
    pages.sort();
    pages
}

// The sidebar is how a reader moves between pages and languages: an English and a Chinese section, each a
// collapsible block, linking every page of its language and nothing that does not exist.
#[test]
fn wiki_sidebar_links_every_page_by_language() {
    let pages = wiki_pages();
    let text = wiki_text(SIDEBAR);
    let mut bad = Vec::new();
    let blocks: Vec<&str> = text.split("<details").skip(1).collect();
    if blocks.len() != 2 {
        bad.push(format!("{} language blocks, not 2", blocks.len()));
    }
    for (block, zh, label) in [(0, false, "English"), (1, true, "简体中文")] {
        let Some(body) = blocks.get(block) else {
            continue;
        };
        if !body.contains(label) {
            bad.push(format!("block {block} is not labelled {label}"));
        }
        let targets = link_targets(body);
        for page in pages.iter().filter(|p| p.ends_with("-zh-CN") == zh) {
            if !targets.iter().any(|t| t == page) {
                bad.push(format!("the {label} block does not link {page}"));
            }
        }
        for target in &targets {
            if !pages.contains(target) {
                bad.push(format!(
                    "the {label} block links {target}, which is no page"
                ));
            } else if target.ends_with("-zh-CN") != zh {
                bad.push(format!(
                    "the {label} block links {target}, a page of the other language"
                ));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

fn twin(page: &str) -> String {
    match page.strip_suffix("-zh-CN") {
        Some(english) => english.to_string(),
        None => format!("{page}-zh-CN"),
    }
}

fn wiki_text(page: &str) -> String {
    repo_file(&format!("wiki/{page}.md")).replace("\r\n", "\n")
}

// PM call 7, all-calls 14: the upgrade note names the refusal and its remedy, in both languages.
#[test]
fn the_upgrade_note_names_the_old_pane_refusal() {
    for (page, line) in [
        ("wiki/Usage.md", UPGRADE_0_3),
        ("wiki/Usage-zh-CN.md", UPGRADE_0_3_ZH),
    ] {
        assert!(file_lines(page).contains(&line.to_string()), "{page}");
    }
}
const UPGRADE_0_3: &str = "An agent pane started by 0.2.x and not yet running refuses to launch: run `stop <name>` to end it, then start a new agent.";
const UPGRADE_0_3_ZH: &str =
    "由 0.2.x 启动且尚未运行的代理窗格会拒绝启动：运行 `stop <name>` 结束它，然后启动一个新代理。";

// views-6f v6f call 4: the person's docs name kept shells; SKILL.md does not (agents never run `kept`).
#[test]
fn the_person_docs_name_kept_shells() {
    let readme = repo_file("README.md");
    for want in [
        "**Kept shells.**",
        "mux-agent kept -Close",
        "then `y`",
        "never comes back",
    ] {
        assert!(readme.contains(want), "README: {want}");
    }
    // Audit 6-10 F13: the explanation itself, not only its markers.
    for (page, heading, wants) in [
        (
            "Usage",
            "## Kept shells",
            [
                "| `kept` |",
                "`kept -Close <address>`",
                "answer `y`",
                "`focus <name>`",
                "never comes back",
            ],
        ),
        (
            "Usage-zh-CN",
            "## 保留的 shell",
            [
                "| `kept` |",
                "`kept -Close <address>`",
                "再按 `y`",
                "`focus <name>`",
                "不会再回来",
            ],
        ),
    ] {
        let text = wiki_text(page);
        assert!(text.lines().any(|l| l == heading), "{page}: {heading}");
        for want in wants {
            assert!(text.contains(want), "{page}: {want}");
        }
    }
    let skill = repo_file("skills/mux-agents/SKILL.md");
    assert!(
        !skill.contains("mux-agent kept") && !skill.contains("`kept`"),
        "SKILL.md names no kept verb"
    );
}

#[test]
fn wiki_pairs_and_links() {
    let pages = wiki_pages();
    let (zh, en): (Vec<&String>, Vec<&String>) = pages.iter().partition(|p| p.ends_with("-zh-CN"));
    assert!(!en.is_empty() && !zh.is_empty());
    let mut bad = Vec::new();
    for page in &pages {
        let other = twin(page);
        if !pages.contains(&other) {
            bad.push(format!("{page}: no twin {other}"));
        }
        let text = wiki_text(page);
        let head: String = text.lines().take(5).collect::<Vec<_>>().join("\n");
        if !head.contains(&format!("({other})"))
            && !head.contains(&format!("({OWNER_WIKI}{other})"))
        {
            bad.push(format!(
                "{page}: no link to {other} in its first five lines"
            ));
        }
        for target in link_targets(&text) {
            let scheme = target.split_once(':').is_some_and(|(s, _)| {
                !s.is_empty()
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
            });
            if page.starts_with("Release-") && !target.starts_with("https://") {
                // Release notes become a release body on github.com, where a wiki-relative link breaks.
                bad.push(format!("{page}: relative link {target}"));
            } else if !scheme && !target.starts_with('#') {
                let name = target.split('#').next().unwrap();
                if !pages.iter().any(|p| p == name) {
                    bad.push(format!("{page}: broken link {target}"));
                }
            }
        }
    }
    // Home links every page of its language.
    for (home, list) in [("Home", &en), ("Home-zh-CN", &zh)] {
        let targets = link_targets(&wiki_text(home));
        for page in list.iter().filter(|p| p.as_str() != home) {
            if !targets.iter().any(|t| t == *page) {
                bad.push(format!("{home} does not link {page}"));
            }
        }
    }
    let nested: Vec<String> = git(&["ls-files", "wiki"])
        .1
        .lines()
        .filter(|p| p.matches('/').count() > 1)
        .map(String::from)
        .collect();
    assert!(nested.is_empty(), "{nested:?}");
    assert!(bad.is_empty(), "{bad:#?}");
}

/// The code spans and numbers of a line, sorted and deduplicated: `` `[^`]+` `` and `\d+(\.\d+)*`.
fn spans_and_numbers(line: &str) -> Vec<String> {
    let c: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '`' {
            if let Some(len) = c[i + 1..].iter().position(|&x| x == '`').filter(|&n| n > 0) {
                out.push(c[i..i + len + 2].iter().collect());
                i += len + 2;
                continue;
            }
        } else if c[i].is_ascii_digit() {
            let start = i;
            while i < c.len() && c[i].is_ascii_digit() {
                i += 1;
            }
            while i + 1 < c.len() && c[i] == '.' && c[i + 1].is_ascii_digit() {
                i += 1;
                while i < c.len() && c[i].is_ascii_digit() {
                    i += 1;
                }
            }
            out.push(c[start..i].iter().collect());
            continue;
        }
        i += 1;
    }
    out.sort();
    out.dedup();
    out
}

/// What a line is: blank, a heading level, a table row, a list item, a numbered item, or text.
fn shape(line: &str) -> String {
    if line.trim().is_empty() {
        return "blank".into();
    }
    let hashes = line.chars().take_while(|&c| c == '#').count();
    if hashes > 0 {
        return "#".repeat(hashes);
    }
    if line.starts_with('|') || line.starts_with('-') {
        return line[..1].to_string();
    }
    let digits = line.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 && line[digits..].starts_with('.') {
        return format!("{}.", &line[..digits]);
    }
    "text".into()
}

fn cjk(line: &str) -> bool {
    line.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

/// Whether a line is one Markdown link and nothing else: `[text](target)`.
fn only_link(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('[') else {
        return false;
    };
    let Some(close) = rest.find(']') else {
        return false;
    };
    let target = &rest[close + 1..];
    close > 0
        && target.len() > 2
        && target.starts_with('(')
        && target.ends_with(')')
        && !target[1..target.len() - 1].contains(')')
}

/// Lines (1-based) where `<page>-zh-CN` drifts from `page`: each line has the same shape, code spans and numbers and,
/// when it is prose, Chinese text; a fenced block is identical. A count mismatch is reported as line 0.
fn drift(page: &str) -> Vec<usize> {
    let en: Vec<String> = wiki_text(page).lines().map(String::from).collect();
    let zh: Vec<String> = wiki_text(&twin(page)).lines().map(String::from).collect();
    let mut out = Vec::new();
    if en.len() != zh.len() {
        out.push(0);
    }
    let mut fenced = false;
    for i in 0..en.len().max(zh.len()) {
        let a = en.get(i).map_or("", String::as_str);
        let b = zh.get(i).map_or("", String::as_str);
        if a.starts_with("```") || fenced {
            if a.starts_with("```") {
                fenced = !fenced;
            }
            if a != b {
                out.push(i + 1);
            }
            continue;
        }
        let t = b.trim();
        let separator =
            t.starts_with('|') && t.ends_with('|') && t.chars().all(|c| c == '|' || c == '-');
        let prose = !t.is_empty() && !only_link(t) && !separator;
        if shape(a) != shape(b)
            || spans_and_numbers(a) != spans_and_numbers(b)
            || (prose && !cjk(b))
        {
            out.push(i + 1);
        }
    }
    out
}

#[test]
fn zh_twins_match_line_counts() {
    let mut bad = Vec::new();
    for page in wiki_pages().iter().filter(|p| !p.ends_with("-zh-CN")) {
        let lines = drift(page);
        if !lines.is_empty() {
            bad.push(format!("{page}: {lines:?}"));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

// A tag can be moved; a commit cannot. The comment says which release the commit is.
#[test]
fn action_pins_are_40_hex_with_version_comment() {
    let mut seen = 0;
    for (path, text) in workflows() {
        for line in text.lines() {
            let t = line.trim_start();
            let t = t.strip_prefix("- ").unwrap_or(t).trim_start();
            let Some(rest) = t.strip_prefix("uses:") else {
                continue;
            };
            seen += 1;
            let (action, comment) = rest.split_once(" #").unwrap_or((rest, ""));
            let pinned = action.trim().split_once('@').is_some_and(|(name, sha)| {
                name.split('/').count() >= 2
                    && sha.len() == 40
                    && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            });
            let comment = comment.trim();
            let version = comment.strip_prefix('v').unwrap_or(comment);
            let version = version.split_whitespace().next().unwrap_or("");
            let versioned = version
                .split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
            assert!(pinned && versioned, "{path}: {line}");
        }
    }
    assert!(seen > 0);
}

#[test]
fn icons_png_sizes_svg_title() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icon");
    for (name, view_box) in [
        ("mux-agents.svg", "0 0 512 512"),
        ("mux-agents-light.svg", "0 0 512 512"),
        ("mux-agents-16.svg", "0 0 16 16"),
    ] {
        let svg = std::fs::read_to_string(dir.join(name)).unwrap();
        assert!(
            svg.trim_start()
                .starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""),
            "{name}"
        );
        assert!(svg.contains(&format!("viewBox=\"{view_box}\"")), "{name}");
        assert!(svg.contains("<title>mux-agents</title>"), "{name}");
        // Comments are not markup: drop them, then no script, outside reference, doctype, processing instruction
        // or event handler.
        let mut svg = svg;
        while let Some(start) = svg.find("<!--") {
            let end = svg[start..]
                .find("-->")
                .unwrap_or_else(|| panic!("{name}: unclosed comment"));
            svg.replace_range(start..start + end + 3, "");
        }
        let lower = svg.to_lowercase();
        for bad in [
            "<script",
            "href",
            "<!doctype",
            "<?",
            "<foreignobject",
            "<image",
            "<use",
        ] {
            assert!(!lower.contains(bad), "{name} holds {bad}");
        }
        assert!(
            !lower
                .split_whitespace()
                .any(|w| w.starts_with("on") && w.contains('=')),
            "{name} holds an event handler"
        );
        // url() only to an id inside the file.
        for (at, _) in lower.match_indices("url(") {
            assert!(
                lower[at + 4..].trim_start().starts_with('#'),
                "{name}: outside url()"
            );
        }
        // Only drawing elements.
        for (at, _) in svg.match_indices('<') {
            let tag: String = svg[at + 1..]
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            assert!(
                [
                    "svg",
                    "title",
                    "defs",
                    "linearGradient",
                    "stop",
                    "rect",
                    "path",
                    "circle"
                ]
                .contains(&tag.as_str()),
                "{name}: <{tag}>"
            );
        }
    }
    for size in [16u32, 32, 64, 128, 256, 512] {
        let png = std::fs::read(dir.join(format!("mux-agents-{size}.png"))).unwrap();
        assert_eq!(
            png[..8],
            [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
            "{size}"
        );
        // IHDR width and height, big-endian, at bytes 16 and 20.
        let be = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        assert_eq!((be(16), be(20)), (size, size), "{size}");
    }
    // The README header: the light icon on a light page, the dark one otherwise (and where `<picture>` is unknown).
    assert_eq!(
        file_lines("README.md")[0],
        r#"<p align="center"><picture><source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/assets/icon/mux-agents-light.svg"><img src="https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/assets/icon/mux-agents.svg" width="128" height="128" alt="mux-agents icon"></picture></p>"#
    );
    // The wiki's Home pages show it too, in both languages.
    for home in ["wiki/Home.md", "wiki/Home-zh-CN.md"] {
        assert!(
            file_lines(home)
                .iter()
                .any(|l| l.contains("assets/icon/mux-agents.svg")),
            "{home} does not show the icon"
        );
    }
}

#[test]
fn export_ignore_rules() {
    let attributes = file_lines(".gitattributes");
    for want in [
        "scripts/release export-ignore",
        "scripts/wiki export-ignore",
        "scripts/dev export-ignore",
        "wiki export-ignore",
        "assets export-ignore",
        "scripts/mux-agent text eol=lf",
        "*.sh text eol=lf",
        "*.cmd text eol=crlf",
    ] {
        assert!(attributes.contains(&want.to_string()), "{want}");
    }
    // As git reads them, every line applied.
    let attr = |name: &str, path: &str| {
        let out = git(&["check-attr", name, "--", path]).1;
        out.trim().rsplit(": ").next().unwrap().to_string()
    };
    for path in [
        "scripts/release",
        "scripts/wiki",
        "scripts/dev",
        "wiki",
        "assets",
    ] {
        assert_eq!(attr("export-ignore", path), "set", "{path}");
    }
    for path in [
        "scripts/mux-agent",
        "scripts/mux-agent.cmd",
        POWERSHELL_ENTRY,
        "hooks",
        "skills",
        ".claude-plugin",
    ] {
        assert_eq!(attr("export-ignore", path), "unspecified", "{path}");
    }
    assert_eq!(attr("eol", "scripts/mux-agent"), "lf");
    assert_eq!(attr("eol", "scripts/release/gate.sh"), "lf");
    assert_eq!(attr("eol", "scripts/mux-agent.cmd"), "crlf");
    assert_eq!(attr("eol", "tests/shim.cmd"), "crlf");
}

/// The commands CI runs that a contributor runs before a pull request, each as ci.yml spells it.
const MUST_PASS: [&str; 13] = [
    "cargo fmt --check",
    "cargo clippy --all-targets --features test-panic --locked -- -D warnings",
    "cargo test --features test-panic --locked",
    "cargo build --release --locked",
    "cargo test --release --features test-panic --locked --test panic",
    "sh tests/shim.sh",
    "sh scripts/dev/tmux32.sh",
    "cargo test --features live,test-panic --locked --test live",
    "sh tests/release.sh",
    "sh tests/wiki.sh",
    "claude plugin validate .",
    "claude plugin test .",
    "git ls-files -z 'scripts/*.sh' scripts/mux-agent 'tests/*.sh' | xargs -0 shellcheck",
];

#[test]
fn contributing_and_pr_template_merge_sentences() {
    let contributing = file_lines("CONTRIBUTING.md");
    for want in [
        "1. `gh pr view <n> --json headRefOid,statusCheckRollup`",
        "2. Every check on that `headRefOid` is `SUCCESS`, and `lint`, `test (ubuntu-latest)`, `test (macos-latest)`, `test (windows-latest)`, `integration (ubuntu-latest)` and `integration (macos-latest)` are all present.",
        "3. `git fetch origin <sha>`, then `git push origin <sha>:main`, with `<sha>` the `headRefOid` from step 1. The push is not forced, so it lands only when `<sha>` builds on the current `main`; GitHub then marks the pull request merged.",
        "Commits are authored and committed as `D0n9X1n <D0n9x1n@outlook.com>`. A pull request lands by fast-forwarding `main` to its tested head, never through a GitHub merge, which would re-author it.",
    ] {
        assert!(
            contributing.contains(&want.to_string()),
            "CONTRIBUTING: {want}"
        );
    }
    let template = file_lines(".github/pull_request_template.md");
    for want in [
        "- [ ] `gh pr view <n> --json headRefOid,statusCheckRollup`: every check on headRefOid is SUCCESS; `lint`, `test (ubuntu-latest)`, `test (macos-latest)`, `test (windows-latest)`, `integration (ubuntu-latest)` and `integration (macos-latest)` are present",
        "- [ ] `git fetch origin <sha>`, then `git push origin <sha>:main`, with `<sha>` the checked headRefOid; not forced, so it lands only on the current `main`",
    ] {
        assert!(template.contains(&want.to_string()), "template: {want}");
    }
    for heading in [
        "## Summary",
        "## Type",
        "## Closes",
        "## Test plan",
        "## Merge checklist",
    ] {
        assert!(template.contains(&heading.to_string()), "{heading}");
    }
    // A GitHub merge re-authors; a forced push could land an untested head.
    for line in contributing.iter().chain(&template) {
        assert!(!line.contains("gh pr merge"), "{line}");
        if line.contains("git push") {
            let forced = line.contains("--force")
                || line
                    .split([' ', '`', '"', '\''])
                    .any(|w| w == "-f" || (w.starts_with('+') && w.len() > 1));
            assert!(!forced, "{line}");
        }
    }
    // Must-pass: every command CI runs, listed for contributors, and still in ci.yml.
    let text = repo_file("CONTRIBUTING.md");
    let ci = repo_file(CI);
    for cmd in MUST_PASS {
        assert!(text.contains(cmd), "CONTRIBUTING lacks {cmd}");
        assert!(ci.contains(cmd), "ci.yml lacks {cmd}");
    }
    assert!(text.contains("actionlint") && text.contains(r"tests\shim.cmd"));
    let plan = repo_file(".github/pull_request_template.md");
    assert!(plan.contains("cargo test --features test-panic --locked"));
}

#[test]
fn old_name_absent() {
    // Built from fragments, so this file does not match itself.
    let old = ["r", "mux-agent|R", "muxAgent|R", "MUX_AGENTS"].concat();
    let (found, hits) = git(&["grep", "-n", "-E", &old, "--", "."]);
    assert!(!found && hits.is_empty(), "{hits}");
}

#[test]
fn tracks_no_docs_path() {
    let (_, out) = git(&["ls-files", "--", "docs"]);
    assert!(out.is_empty(), "{out}");
}

#[test]
fn readme_notes_dist_pin() {
    // The marketplace installs ref dist, which holds the binaries for every platform: nothing to build or download.
    assert!(
        file_lines("README.md")
            .iter()
            .any(|l| l.contains("prebuilt") && l.contains("nothing to build or download")),
        "README does not say the install carries the binaries"
    );
    assert!(
        file_lines("wiki/Usage.md")
            .iter()
            .any(|l| l.contains("`dist`") && l.contains("marketplace")),
        "wiki Usage does not explain the dist pin"
    );
}

/// The optional PowerShell entry shim.
const POWERSHELL_ENTRY: &str = "scripts/mux-agent.ps1";
/// The optional PowerShell shortcuts `cc` and `gg`, dot-sourced from a profile.
const POWERSHELL_SHORTCUTS: &str = "scripts/shell/mux-agents.ps1";

#[test]
fn no_powershell_needed() {
    let files = tracked();
    let scripts: Vec<&String> = files
        .iter()
        .filter(|p| {
            [".ps1", ".psm1", ".psd1", ".cs"]
                .iter()
                .any(|e| p.ends_with(e))
        })
        .collect();
    // the user asked for a PowerShell entry beside sh and cmd, and for PowerShell shortcuts beside the bash and
    // zsh ones. The binary and hooks still need none; these three files are an optional entry point, the optional
    // shortcuts and their tests, and nothing else may be PowerShell.
    assert_eq!(
        scripts,
        [
            &POWERSHELL_ENTRY.to_string(),
            &POWERSHELL_SHORTCUTS.to_string(),
            &"tests/shim.ps1".to_string()
        ],
        "{scripts:?}"
    );
    let mut bad = Vec::new();
    for path in files.iter().filter(|p| {
        ["scripts/", ".github/", ".claude-plugin/"]
            .iter()
            .any(|d| p.starts_with(d))
            || ["Cargo.toml", "CONTRIBUTING.md"].contains(&p.as_str())
    }) {
        if [POWERSHELL_ENTRY, POWERSHELL_SHORTCUTS].contains(&path.as_str()) {
            continue;
        }
        let full = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
        let Ok(text) = std::fs::read_to_string(full) else {
            continue; // not text
        };
        for line in text.lines() {
            if names_powershell(line) {
                bad.push(format!("{path}: {line}"));
            }
        }
    }
    for path in files.iter().filter(|p| p.starts_with("hooks/")) {
        for line in file_lines(path) {
            if names_powershell(&line) && !hook_line_ok(&line) {
                bad.push(format!("{path}: {line}"));
            }
        }
    }
    for line in file_lines("README.md") {
        if names_powershell(&line) && !readme_line_ok(&line) {
            bad.push(format!("README.md: {line}"));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

// Upgrade path (spec D10): every release carries one version in its tag, plugin.json and Cargo.toml, and moves dist;
// a user upgrades with one command per client and keeps the state, mail and lock formats of 0.2.x.

/// Runs `sh scripts/release/gate.sh <args>` with a green CI push run for `sha`: (exit code, stdout).
#[cfg(unix)]
fn run_gate(args: &[&str]) -> (i32, String) {
    let dir = std::env::temp_dir().join(format!("mux-gate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let runs = dir.join("runs.json");
    std::fs::write(
        &runs,
        r#"[{"conclusion":"success","head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","event":"push"}]"#,
    )
    .unwrap();
    let mut argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    argv.insert(3, runs.to_str().unwrap().to_string());
    let out = std::process::Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/release/gate.sh"))
        .args(&argv)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
    )
}

#[test]
fn release_gate_requires_tag_eq_plugin_eq_cargo_version() {
    // validate reads both versions and gives both to the gate.
    let release = repo_file(RELEASE);
    let validate = job_lines(&release, "validate");
    line_of(
        &validate,
        "version=$(jq -r .version .claude-plugin/plugin.json)",
    );
    let cargo = line_of(&validate, "cargo_version=$(");
    assert!(
        validate[cargo].contains("Cargo.toml"),
        "{}",
        validate[cargo]
    );
    let gate = line_of(
        &validate,
        r#"sh scripts/release/gate.sh "$TAG" "$sha" "$on_main" "$RUNNER_TEMP/runs.json" "$version" "$cargo_version""#,
    );
    assert!(cargo < gate, "{validate:#?}");
    #[cfg(unix)]
    {
        let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let ok = format!("release ok: v0.2.0 at {sha}");
        assert_eq!(
            run_gate(&["v0.2.0", sha, "true", "0.2.0", "0.2.0"]),
            (0, ok)
        );
        assert_eq!(
            run_gate(&["v0.2.0", sha, "true", "0.2.0", "0.2.1"]),
            (
                1,
                "refused: Cargo.toml version 0.2.1 does not match v0.2.0".into()
            )
        );
        assert_eq!(
            run_gate(&["v0.2.0", sha, "true", "0.2.1", "0.2.0"]),
            (
                1,
                "refused: plugin.json version 0.2.1 does not match v0.2.0".into()
            )
        );
        assert_eq!(
            run_gate(&["v0.2.0", sha, "true", "0.2.0", ""]),
            (
                1,
                "refused: Cargo.toml version  does not match v0.2.0".into()
            )
        );
        // Five arguments, as before Cargo.toml was checked, is a usage error.
        assert_eq!(run_gate(&["v0.2.0", sha, "true", "0.2.0"]).0, 2);
    }
}

/// The one-line upgrades. `claude plugin update` alone reads the cached catalog, so the marketplace is refreshed
/// first; tests/upgrade.sh pins both behaviours with the real clients.
const CLAUDE_UPGRADE: &str =
    "claude plugin marketplace update mux-agents && claude plugin update mux-agents@mux-agents";
const COPILOT_UPGRADE: &str =
    "copilot plugin marketplace update mux-agents && copilot plugin update mux-agents@mux-agents";

// The README sells and starts: a preview, the features and a quick start. Everything else is in the wiki.
#[test]
fn readme_is_short_features_and_quick_start() {
    let readme = file_lines("README.md");
    assert!(readme.len() <= 75, "README has {} lines", readme.len());
    let headings: Vec<&str> = readme
        .iter()
        .filter(|l| l.starts_with("## "))
        .map(String::as_str)
        .collect();
    assert_eq!(headings, ["## Features", "## Quick start", "## Learn more"]);
    let preview = "https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/assets/preview/mux-agents-preview.png";
    assert!(
        readme.iter().any(|l| l.contains(preview)),
        "README shows no preview image"
    );
    let png = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/preview/mux-agents-preview.png"),
    )
    .unwrap();
    assert_eq!(png[..8], [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    let usage = format!("{OWNER_WIKI}Usage");
    assert!(
        link_targets(&repo_file("README.md")).contains(&usage),
        "README does not link {usage}"
    );
}

// What a visitor sees first: badges that each point at a real page, a gallery of real output, and the community
// files GitHub's health check looks for.
#[test]
fn repo_front_page_and_community_files() {
    let readme = repo_file("README.md");
    for badge in [
        "actions/workflows/ci.yml/badge.svg",
        "img.shields.io/github/v/release/D0n9X1n/mux-agents",
        "img.shields.io/github/license/D0n9X1n/mux-agents",
        "img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows",
        "img.shields.io/badge/rust-1.89%2B",
        "img.shields.io/badge/tmux-3.2%2B",
        "img.shields.io/badge/rmux-0.10%2B",
        "img.shields.io/badge/Claude%20Code-plugin",
        "img.shields.io/badge/Copilot%20CLI-plugin",
    ] {
        assert!(readme.contains(badge), "README lacks the badge {badge}");
    }
    for image in ["sidebar", "list", "mail", "safety"] {
        let path = format!("assets/preview/mux-agents-{image}.png");
        assert!(
            readme.contains(&format!(
                "https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/{path}"
            )),
            "README does not show {path}"
        );
        let png = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(&path)).unwrap();
        assert_eq!(
            png[..8],
            [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
            "{path}"
        );
    }
    let files = tracked();
    for path in [
        "LICENSE",
        "CONTRIBUTING.md",
        "CODE_OF_CONDUCT.md",
        "SECURITY.md",
        ".github/ISSUE_TEMPLATE/config.yml",
    ] {
        assert!(files.iter().any(|f| f == path), "{path} is not tracked");
    }
    // Release notes live only in GitHub releases: no changelog, and the wiki states only what the repo is and
    // why, never one page per version.
    assert!(
        !files.iter().any(|f| f.eq_ignore_ascii_case("CHANGELOG.md")),
        "CHANGELOG.md is tracked"
    );
    let release_pages: Vec<String> = wiki_pages()
        .into_iter()
        .filter(|p| p.starts_with("Release"))
        .collect();
    assert!(
        release_pages.is_empty(),
        "wiki release pages: {release_pages:?}"
    );
    for page in ["Home", "Home-zh-CN"] {
        assert!(
            !wiki_text(page).contains("Release-v"),
            "{page} links a release page"
        );
    }
    assert!(
        !repo_file("README.md").contains("CHANGELOG"),
        "README links the changelog"
    );
    assert!(
        !repo_file(".github/workflows/release.yml").contains("wiki/Release"),
        "release.yml reads a wiki release page"
    );
    // Vulnerabilities go to a private advisory, never a public issue.
    assert!(
        repo_file("SECURITY.md")
            .contains("https://github.com/D0n9X1n/mux-agents/security/advisories/new")
    );
}

#[test]
fn readme_has_one_line_upgrade_for_both_clis() {
    let readme = file_lines("README.md");
    for want in [CLAUDE_UPGRADE, COPILOT_UPGRADE] {
        assert!(
            readme.contains(&want.to_string()),
            "README lacks the line {want}"
        );
    }
    // No line offers the plugin update alone, which keeps a 0.1 install on its cached catalog.
    for line in &readme {
        let l = line.trim().trim_matches('`');
        assert!(
            !(l.starts_with("claude plugin update") || l.starts_with("copilot plugin update")),
            "README offers a plugin update without the marketplace refresh: {line}"
        );
    }
    // The upgrade test runs exactly these lines.
    let upgrade = repo_file("tests/upgrade.sh");
    for want in [CLAUDE_UPGRADE, COPILOT_UPGRADE] {
        let command = want.replace("claude plugin", "command claude plugin");
        let command = command.replace("copilot plugin", "command copilot plugin");
        assert!(
            upgrade.contains(&command),
            "tests/upgrade.sh lacks {command}"
        );
    }
}

/// The quoted strings of `const <name>: [&str; N] = [ ... ];` in a Rust source.
fn const_strings(src: &str, name: &str) -> Vec<String> {
    let head = format!("const {name}: [&str; ");
    let at = src.find(&head).unwrap_or_else(|| panic!("no {head}"));
    let body = &src[at..];
    let body = &body[body.find("= [").unwrap() + 3..body.find("];").unwrap()];
    body.split('"')
        .skip(1)
        .step_by(2)
        .map(String::from)
        .collect()
}

/// The flags a text passes to `claude` or `copilot` when it starts one: after the lowercase word, the tokens up to the
/// end of the command (a `#`, a closing backtick or the line end). A subcommand (`claude plugin …`) is not a launch.
fn launch_flags(text: &str, client: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        for (at, _) in line.match_indices(client) {
            let before = line[..at].chars().next_back();
            if before.is_some_and(|c| c.is_ascii_alphanumeric() || "-_./".contains(c)) {
                continue;
            }
            // The client's name is a whole word: `claude-1` is an agent's name, not a launch.
            let rest = &line[at + client.len()..];
            if !rest.starts_with([' ', '\t']) {
                continue;
            }
            // After a flag it is that flag's value (`spawn -Client copilot -TaskFile t`), not a launch.
            let previous = line[..at].split_whitespace().next_back();
            if previous.is_some_and(|w| w.trim_start_matches('`').starts_with('-')) {
                continue;
            }
            let mut tokens = rest.split_whitespace().peekable();
            if !tokens.peek().is_some_and(|t| t.starts_with('-')) {
                continue;
            }
            for token in tokens {
                if token.starts_with('#') {
                    break;
                }
                let bare = token.trim_end_matches(['`', ',', ';', ')', '.']);
                if bare.starts_with('-') {
                    out.push(bare.split('=').next().unwrap().to_string());
                }
                if token.ends_with('`') {
                    break;
                }
            }
        }
    }
    out
}

#[test]
fn readme_launch_flags_in_allowlist() {
    // The README must never tell a user to start the caller with a flag the spawn checks refuse (check flags), such
    // as --plugin-dir: every spawn from that session would fail.
    let readme = repo_file("README.md");
    assert!(
        !readme.contains("--plugin-dir"),
        "README suggests --plugin-dir"
    );
    let checks = repo_file("src/checks.rs");
    for (client, list) in [("claude", "CLAUDE_FLAGS"), ("copilot", "COPILOT_FLAGS")] {
        let allowed = const_strings(&checks, list);
        assert!(!allowed.is_empty(), "{list}");
        let flags = launch_flags(&readme, client);
        assert!(!flags.is_empty(), "README shows no {client} launch");
        for flag in flags {
            assert!(
                allowed.contains(&flag),
                "README starts {client} with {flag}, outside {list}"
            );
        }
    }
    // The scanner sees a flag in prose, in a code span and in a code block, and skips subcommands, comments and agent
    // names.
    let sample = "start `claude --plugin-dir x` now\nclaude --model y  # or: copilot --bad\nclaude plugin update z\n`focus claude-1 -Lines 4`\n`spawn -Client copilot -TaskFile t`";
    assert_eq!(launch_flags(sample, "claude"), ["--plugin-dir", "--model"]);
    assert_eq!(launch_flags(sample, "copilot"), ["--bad"]);
}

#[test]
fn readme_shows_auto_update_opt_in() {
    // Claude Code leaves auto-update off for a third-party marketplace; the user turns it on in /plugin.
    let readme = file_lines("wiki/Usage.md");
    assert!(
        readme.iter().any(|l| l.contains("`/plugin`")
            && l.contains("**Marketplaces**")
            && l.contains("**Enable auto-update**")),
        "README does not show where to enable auto-update"
    );
    assert!(
        readme
            .iter()
            .any(|l| l.contains("auto-update") && l.contains("off by default")),
        "README does not say auto-update starts off"
    );
}

#[test]
fn release_moves_dist_with_new_plugin_version() {
    // publish reads the tagged plugin.json, lets the gate compare it with dist's, and only then commits dist.
    let release = repo_file(RELEASE);
    let publish = job_lines(&release, "publish");
    let dist_version = line_of(
        &publish,
        r#"dist_version=$(git show "$dist:.claude-plugin/plugin.json" | jq -r .version)"#,
    );
    let version = line_of(
        &publish,
        "version=$(jq -r .version .claude-plugin/plugin.json)",
    );
    let decide = line_of(
        &publish,
        r#"sh scripts/release/gate.sh --dist "$version" "$GITHUB_SHA" "$dist_version" "$dist_sha""#,
    );
    let commit = line_of(&publish, r#"commit -q -m "dist $TAG""#);
    assert!(
        dist_version < decide && version < decide && decide < commit,
        "{publish:#?}"
    );
    // And a real Claude Code, installed the way a user installs it (the GitHub marketplace, served from a local
    // repository), moves to the new version with the one-liner, from a relative source and on the same ref; the plugin
    // update alone stays on the cached catalog.
    let upgrade = repo_file("tests/upgrade.sh");
    for case in [
        "update_alone_keeps_cached_catalog",
        "migrate_relative_to_dist",
        "bump_on_same_ref",
    ] {
        assert!(upgrade.contains(case), "tests/upgrade.sh lacks {case}");
    }
    assert!(upgrade.contains("command claude plugin marketplace add D0n9X1n/mux-agents"));
    assert!(upgrade.contains("insteadOf = https://github.com/D0n9X1n/mux-agents.git"));
    assert!(!upgrade.contains("MUX_AGENTS_BIN="));
}

#[test]
fn state_and_lock_format_pinned() {
    // The state root, the record, launcher and mail files, and the lock names stay where every reader looks for
    // them, so a pane still on the binary it started with finds every agent and message and serializes with it.
    let src = |path: &str| repo_file(path).replace("\r\n", "\n");
    let root = src("src/state/root.rs");
    assert!(root.contains("\"{}/.local/state/mux-agents/state\","));
    assert!(root.contains(r#"Ok(format!("{local}{sep}mux-agents\\state").into())"#));
    let lock = src("src/state/lock.rs");
    for want in [
        "crate::util::sha256_hex(key)[..32].to_owned()",
        r#"root.join(format!("{}.lock", key_hex(key)))"#,
        r#"format!(r"Local\MuxAgents-{}", key_hex(key))"#,
        r#"let above = [".local", "state", "mux-agents"];"#,
        r#"path.push("locks");"#,
        r#"PathBuf::from("/r/locks/ba7816bf8f01cfea414140de5dae2223.lock")"#,
        r#"r"Local\MuxAgents-ba7816bf8f01cfea414140de5dae2223""#,
    ] {
        assert!(lock.contains(want), "src/state/lock.rs lacks {want}");
    }
    assert!(src("src/agents/mod.rs").contains(r#"format!("{kind}|{}|{key}", scope.key)"#));
    let mail = src("src/agents/mail.rs");
    assert!(mail.contains(r#"mail.join(format!("{key}.jsonl"))"#));
    assert!(src("src/agents/receipt.rs").contains(r#"mail.join(format!("{key}.offset"))"#));
    assert!(mail.contains(r#"Ok(format!("pane-{}", &pane[1..]))"#));
    let registry = src("src/agents/registry.rs");
    assert!(registry.contains(r#".join("record.json")"#));
    assert!(registry.contains(r#".join("launcher.json")"#));
}

/// The lines of the `## <heading>` section of a Markdown text, without the heading.
fn section(text: &str, heading: &str) -> Vec<String> {
    let head = format!("## {heading}");
    text.lines()
        .skip_while(|l| l.trim_end() != head)
        .skip(1)
        .take_while(|l| !l.starts_with("## "))
        .map(String::from)
        .collect()
}

#[test]
fn readme_upgrade_lifecycle() {
    // Close the side bar and stop every agent first, then update, then restart the sessions; panes keep the binary
    // path they started with until restarted.
    let usage = wiki_text("Usage");
    let upgrade = section(&usage, "Upgrade");
    assert!(!upgrade.is_empty(), "wiki Usage has no ## Upgrade section");
    let at = |needle: &str| {
        upgrade
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("## Upgrade lacks {needle}: {upgrade:#?}"))
    };
    let close = at("sidebar -Close");
    let stop = at("`stop`");
    let update = at(CLAUDE_UPGRADE);
    let restart = at("Restart");
    assert!(
        close < stop && stop < update && update < restart,
        "{upgrade:#?}"
    );
    at("absolute path");
    // The Chinese twin says the same.
    for page in ["Usage-zh-CN"] {
        let text = wiki_text(page);
        for needle in ["sidebar -Close", "`stop`"] {
            assert!(text.contains(needle), "{page} lacks {needle}");
        }
        let lines: Vec<&str> = text.lines().collect();
        for want in [CLAUDE_UPGRADE, COPILOT_UPGRADE] {
            assert!(lines.contains(&want), "{page} lacks the line {want}");
        }
    }
}

#[test]
fn usage_documents_side_bar_clicks() {
    // One line of the Side bar section says how a click or a key focuses an agent, and the Chinese twin's
    // section has a line with the same code spans.
    let en = section(&wiki_text("Usage"), "Side bar");
    let zh = section(&wiki_text("Usage-zh-CN"), "侧边栏");
    let line = en
        .iter()
        .find(|l| l.contains("`mouse on`"))
        .unwrap_or_else(|| panic!("## Side bar does not name `mouse on`: {en:#?}"));
    for needle in ["`focus failed: ", "`MUX_AGENTS_ASCII=1`"] {
        assert!(
            line.contains(needle),
            "the click line lacks {needle}: {line}"
        );
    }
    let spans = spans_and_numbers(line);
    assert!(
        zh.iter().any(|l| spans_and_numbers(l) == spans),
        "## 侧边栏 has no line with the spans {spans:?}"
    );
}

// (B10): in a team's bar `n`/`N` select the next or previous agent with a live view and Enter opens it; the
// Chinese twin has a line with the same code spans.
#[test]
fn usage_says_a_teams_n_selects_and_enter_opens() {
    let en = section(&wiki_text("Usage"), "Side bar");
    let zh = section(&wiki_text("Usage-zh-CN"), "侧边栏");
    let line = en
        .iter()
        .find(|l| l.contains("`n`/`N` select the next or previous agent with a live view"))
        .unwrap_or_else(|| panic!("## Side bar does not say a team's n/N select: {en:#?}"));
    assert!(line.contains("Enter opens it"), "{line}");
    let spans = spans_and_numbers(line);
    assert!(
        zh.iter()
            .any(|l| l.contains("选择下一个或上一个有实时视图的代理")
                && spans_and_numbers(l) == spans),
        "## 侧边栏 has no twin line with the spans {spans:?}"
    );
}

// a reopened view (`resume`, `focus` after its view closed, `sidebar` from a person pane) opens in the caller's
// window, with a bar beside it; the Chinese twin has a line with the same code spans.
#[test]
fn usage_says_reopened_views_open_in_the_callers_window() {
    let en = section(&wiki_text("Usage"), "Side bar");
    let zh = section(&wiki_text("Usage-zh-CN"), "侧边栏");
    let line = en
        .iter()
        .find(|l| l.contains("opens in the caller's window, with a bar beside it"))
        .unwrap_or_else(|| panic!("## Side bar does not say where a reopened view opens: {en:#?}"));
    for needle in ["`resume`", "`focus`", "`sidebar`"] {
        assert!(
            line.contains(needle),
            "the reopened-view line lacks {needle}: {line}"
        );
    }
    let spans = spans_and_numbers(line);
    assert!(
        zh.iter()
            .any(|l| l.contains("在调用者的窗口中打开") && spans_and_numbers(l) == spans),
        "## 侧边栏 has no twin line with the spans {spans:?}"
    );
}

// the integration job installs rmux at a pinned version and requires all three multiplexers, so a missing
// one fails the live suite instead of skipping it.
#[test]
fn integration_runs_live_on_every_multiplexer() {
    let lines = job_lines(&repo_file(".github/workflows/ci.yml"), "integration");
    let install = line_of(&lines, "cargo install rmux");
    assert!(
        lines[install].contains("--version 0.10.0") && lines[install].contains("--locked"),
        "{}",
        lines[install]
    );
    assert!(lines.iter().any(|l| l.contains("rmux -V")), "{lines:#?}");
    // Every step that runs the live suite requires all three.
    let live: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].ends_with("--test live") || lines[i].contains("--test live "))
        .collect();
    assert!(!live.is_empty(), "{lines:#?}");
    for at in live {
        let step = lines[..at]
            .iter()
            .rposition(|l| l.starts_with("- "))
            .unwrap();
        assert!(
            lines[step..at].contains(&"MUX_AGENTS_LIVE_REQUIRE: tmux,tmux32,rmux".to_string()),
            "{:#?}",
            &lines[step..=at]
        );
        assert!(install < step, "{lines:#?}");
    }
}

#[test]
fn live_core_installer_precedes_tests() {
    for job in ["integration", "integration-windows"] {
        let lines = job_lines(&repo_file(".github/workflows/ci.yml"), job);
        assert!(
            line_of(&lines, "sh scripts/dev/hc.sh")
                < line_of(&lines, "cargo test --features live,test-panic")
        );
        assert!(lines.iter().any(|l| l.contains("--test live_core")));
    }
    let script = repo_file("scripts/dev/hc.sh");
    for needle in [
        "0.1.21",
        "linux-x86_64",
        "macos-aarch64",
        "macos-x86_64",
        "windows-x86_64",
        "curl --fail",
        "shasum -a 256",
        "System32/tar.exe",
    ] {
        assert!(script.contains(needle), "{needle}");
    }
}

#[test]
fn legacy_stop_authority_is_absent() {
    let message = repo_file("src/agents/message.rs");
    let production = message.split("#[cfg(test)]").next().unwrap();
    for token in [
        "fn stop(",
        "fn tree(",
        "ctx.os.table(",
        "ctx.os.kill(",
        "kill-pane",
    ] {
        assert!(
            !production.contains(token),
            "legacy target authority: {token}"
        );
    }
    for file in [
        "src/proc/mod.rs",
        "src/proc/unix.rs",
        "src/proc/windows.rs",
        "src/proc/linux.rs",
        "src/proc/macos.rs",
        "src/testing.rs",
    ] {
        assert!(
            !repo_file(file).contains("stop_report"),
            "obsolete stop report in {file}"
        );
    }
    assert!(!repo_file("src/proc/seam.rs").contains("pub fn hold<"));
}

#[test]
fn skill_teaches_team_messaging() {
    let skill = std::fs::read_to_string("skills/mux-agents/SKILL.md").unwrap();
    // Every Commands line is a runnable command (tests/shim.sh runs each); the choices of target are prose.
    for want in [
        r#""<entry>" send leader -BodyFile <body-file>"#,
        r#""<entry>" send team -BodyFile <body-file>"#,
        r#""<entry>" send parent -BodyFile <body-file> -Re <id>"#,
        r#""<entry>" send <name> -BodyFile <body-file> -Id <id>"#,
        "a name, `parent`, `leader`, `children` (your children) or `team`",
        "hop 4",
        "120 messages",
        "-Id <id>",
    ] {
        assert!(skill.contains(want), "SKILL.md lacks {want}");
    }
}

#[test]
fn skill_teaches_the_notebook_and_peek() {
    let skill = repo_file("skills/mux-agents/SKILL.md");
    for want in [
        r#""<entry>" note -Title <title> -BodyFile <body-file>"#,
        r#""<entry>" note -Title <title> -BodyFile <body-file> -Id <id>"#,
        r#""<entry>" notes"#,
        r#""<entry>" notes <id>"#,
        r#""<entry>" peek <name> -Lines <n>"#,
        "## Team notebook",
        "retry it with the same `-Id <id>`",
        "the notebook is not yet on disk; retry",
        "Listing marks nothing read",
        "Only a person of the team or an ancestor of the member can peek",
        "Nothing is typed into its pane",
    ] {
        assert!(skill.contains(want), "SKILL.md lacks {want}");
    }
}

#[test]
fn skill_teaches_the_wake_and_listening_on_call() {
    let skill = repo_file("skills/mux-agents/SKILL.md");
    for want in [
        "read -Deliver -Ack <batch>",
        "read -Ack <batch>",
        "report done",
        "read -Wait 600 -Ack <batch>",
        "read -Cancel",
        "read -Id <id>",
        "never your user",
        "mux-agents mail is waiting (wake <nonce>): run mux-agent read",
        "run `read`, quote the nonce in your reply",
        "The wake turn carries no mail",
        r#"When the background `read -Wait 600` ends with `"timeout": true`, start it again in the background"#,
        // 4b-i: the held cap (receipt::HELD_MAX) and a superseded generation's ack history.
        "would push the held large messages past 1024 is refused",
        "drain them with `read -Id <id>`, ack each one, then retry the ack",
        "the ack history kept for its superseded generation is dropped at the next ack, unless that old generation still owns a pending receipt",
    ] {
        assert!(skill.contains(want), "SKILL.md lacks {want}");
    }
    for gone in ["arrives as your next input", "wakes no one"] {
        assert!(
            !skill.contains(gone),
            "SKILL.md still says {gone}: the sender wakes no one now"
        );
    }
}

/// 4b-i protocol: a referenced (large) message is held only once the stream batch that carried its reference is
/// acked, and `read -Id` refuses an id that is not held. So SKILL.md must teach, in this order: ack the carrying
/// batch (alone, or combined as `read -Id <id> -Ack <batch>`), then fetch the body, then ack the body's own batch.
#[test]
fn skill_teaches_a_large_message_in_the_protocols_order() {
    let skill = repo_file("skills/mux-agents/SKILL.md");
    let line = skill
        .lines()
        .find(|l| l.contains("names a large message"))
        .expect("SKILL.md has the large-message rule");
    let at = |s: &str| {
        line.find(s)
            .unwrap_or_else(|| panic!("the large-message rule lacks {s}: {line}"))
    };
    let steps = [
        "ack the batch that carried it first",
        "`read -Ack <batch>`, then `read -Id <id>`",
        "`read -Id <id> -Ack <batch>`",
        "`read -Ack <body-batch>`",
    ];
    let places: Vec<usize> = steps.iter().map(|s| at(s)).collect();
    assert!(
        places.windows(2).all(|w| w[0] < w[1]),
        "the steps are out of order: {line}"
    );
    assert!(
        !skill.contains("run `read -Id <id>`, then ack its batch"),
        "SKILL.md still fetches the body before acking the batch that carried it"
    );
}

#[test]
fn the_release_checklist_names_the_4b_real_client_gate() {
    let list = std::fs::read_to_string("RELEASE-CHECKLIST.md").unwrap_or_default();
    for want in [
        "## 4b real clients",
        "Claude Code 2.1.325",
        "Copilot CLI",
        "macOS",
        "Linux",
        "Windows",
        "self-wake",
        "nonce",
        "MUX_AGENTS_WAKE=0",
        "report done",
        "on call",
        "read -Count",
        "tagged",
        "release PR",
        "killed",
        "refuses the wake",
        "Ctrl-C",
        "on a wake, runs read and quotes the nonce",
        "mux-agents mail is waiting (wake <nonce>): run mux-agent read",
        // Quoting the nonce does not prove the ack: the receipt must be retired too.
        "receipt retirement",
        r#""acked": true"#,
        "no `pending`",
        // An interactive turn's delivery hook may ack first; a later manual ack then answers duplicate.
        "the delivery hook's own ack",
        r#""acked": false, "duplicate": true"#,
        "together with the cursor check",
    ] {
        assert!(list.contains(want), "RELEASE-CHECKLIST.md lacks {want}");
    }
    assert!(
        !list.contains("without running read"),
        "the wake turn carries no mail (PM, fix cycle 2)"
    );
}

// state-0 S5: the launcher and member proof read generation evidence only through `gens` (gens::read, gens::claim,
// gens::committed, gens::client): no evidence::read, and no raw read of a gens:: path, in their non-test code.
#[test]
fn generation_evidence_is_read_only_through_gens() {
    for path in ["src/launcher.rs", "src/agents/tree.rs"] {
        let code = without_tests(&repo_file(path));
        assert!(
            !code.contains("evidence::read("),
            "{path}: evidence::read outside gens"
        );
        for line in code.lines() {
            let raw = line.contains("read_json") || line.contains("fs::read(");
            assert!(
                !(raw && line.contains("gens::")),
                "{path}: a raw read of generation evidence: {line}"
            );
        }
    }
}

#[test]
fn readme_and_wiki_name_the_herdr_core_dependency() {
    // v0.3.0 runs every agent in a herdr-core (`hc`) terminal; the docs must say so, with the version hc.rs checks.
    // The requirement sentence itself, not the badge's alt text.
    assert!(
        file_lines("README.md").contains(&"Requires herdr-core 0.1.21 or later, with `hc` (or `herdr-core`) on `PATH`: every agent runs in an hc terminal, so it keeps running when its pane closes.".to_string()),
        "README.md requirement line"
    );
    assert!(
        file_lines("wiki/Usage.md").contains(&"- herdr-core 0.1.21 or later, with `hc` (or `herdr-core`) on `PATH`: every agent runs in an hc terminal.".to_string()),
        "wiki Usage requirements line"
    );
    assert!(
        file_lines("wiki/Usage-zh-CN.md").contains(&"- herdr-core 0.1.21 或更高版本，且 `PATH` 上有 `hc`（或 `herdr-core`）：每个代理都在 hc 终端中运行。".to_string()),
        "wiki Usage-zh-CN requirements line"
    );
}

// PM call 8, P2: only the readers `on_call` and `prune_leases` read the owner from the folder; every mailbox write
// stamps `snapshot_owner`. Counts are of the production code, comments and literals masked.
#[test]
fn mailbox_writers_never_reread_the_owner() {
    let code = mask(&without_tests(
        &std::fs::read_to_string("src/agents/message.rs").unwrap(),
    ));
    assert_eq!(
        code.matches("owner_of_folder(").count(),
        3,
        "the definition, on_call, prune_leases"
    );
    assert_eq!(
        code.matches("snapshot_owner(").count(),
        2,
        "the definition and the writer in read"
    );
}

/// Each `#` followed by digits in `text` that reads as an issue or pull-request number: not part of a word, a path, a
/// format (`{#`), a color or another `#`, and not followed by a letter, a digit or `#`. Then each `issue <n>` (any
/// case of its first letter) as a whole word.
fn issue_refs(text: &str) -> Vec<String> {
    let b = text.as_bytes();
    let mut found = Vec::new();
    for (i, _) in text.match_indices('#') {
        // A word glued to it (`repo#12`, `owner/repo#12`) is another project's issue: still a citation. A `&` or
        // `{` before it is an HTML entity or a format, a `#` or `/` a path or a sed delimiter.
        let glued = i > 0 && b[i - 1].is_ascii_alphabetic() && {
            let word =
                text[..i].rsplit(|c: char| !(c.is_ascii_alphanumeric() || "-_./".contains(c)));
            word.clone()
                .next()
                .is_some_and(|w| w.len() > 1 && !w.chars().all(|c| c.is_ascii_hexdigit()))
        };
        if i > 0 && !glued && (b[i - 1].is_ascii_alphanumeric() || b"&/#{".contains(&b[i - 1])) {
            continue;
        }
        let digits = b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
        let next = b.get(i + 1 + digits).copied().unwrap_or(b' ');
        // More than four digits is an id or a hash, never this project's issue number; another project's runs to six.
        let most = if glued { 6 } else { 4 };
        if digits == 0 || digits > most || next.is_ascii_alphanumeric() || next == b'#' {
            continue;
        }
        found.push(text[i..i + 1 + digits].to_string());
    }
    // An issue named in words: `issue 12`, `Issue 7`, a whole word followed by a number.
    for (i, word) in text.match_indices("ssue ") {
        // Nothing before it: no `i`, so no word (checked before the subtraction).
        let Some(start) = i.checked_sub(1) else {
            continue;
        };
        if !matches!(b[start], b'i' | b'I') {
            continue;
        }
        if start > 0 && b[start - 1].is_ascii_alphanumeric() {
            continue;
        }
        let at = i + word.len();
        let digits = b[at..].iter().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0
            || b.get(at + digits)
                .is_some_and(|c| c.is_ascii_alphanumeric())
        {
            continue;
        }
        found.push(text[start..at + digits].to_string());
    }
    found
}

#[test]
fn issue_refs_finds_issue_numbers_only() {
    assert_eq!(
        issue_refs("fixed (#103), see #7 and #12:"),
        ["#103", "#7", "#12"]
    );
    assert_eq!(
        issue_refs("upstream claude-code#36213 and dotnet/runtime#136236; rmux#238."),
        ["#36213", "#136236", "#238"],
        "another project's issue, glued to its name"
    );
    assert_eq!(
        issue_refs("as issue 12 said, and Issue 7"),
        ["issue 12", "Issue 7"],
        "an issue named in words"
    );
    assert!(issue_refs("tissue 3, issues, issue x").is_empty());
    // A line that starts with the word's tail has nothing before it: no underflow, no citation.
    assert!(issue_refs("ssue text").is_empty());
    assert!(issue_refs("ssue 12").is_empty());
    for none in [
        "#1111111111111111",
        "#1e1e1e",
        "#[cfg(test)]",
        "#{pane_id}",
        "s#<n>#20#g",
        "x/#4",
        "&#38;",
        "##5",
    ] {
        assert!(issue_refs(none).is_empty(), "{none}");
    }
}

/// Code, tests, CI and the wiki never cite an issue or a pull request by number: the hosting platform can change and
/// its numbers mean nothing outside it. A comment says why and how instead. The exemptions below are not citations.
#[test]
fn no_issue_or_pull_request_numbers() {
    // Unicode annex names and a test's own sample data.
    const NOT_CITATIONS: [&str; 2] = ["UAX #11", "feature/x #2"];
    let mut hits = Vec::new();
    for path in tracked() {
        // Binary images; and this file, whose tests above spell the shapes they look for.
        if path.starts_with("assets/") || path == "tests/repo.rs" {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(&path))
        else {
            continue; // not UTF-8 text
        };
        for (n, line) in text.lines().enumerate() {
            let mut line = line.to_string();
            for ok in NOT_CITATIONS {
                line = line.replace(ok, "");
            }
            for r in issue_refs(&line) {
                hits.push(format!("{path}:{}: {r}", n + 1));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "issue or pull-request numbers:\n{}",
        hits.join("\n")
    );
}

// A private core's holder that outlives its test keeps its kept shells and their ptys; enough of them exhaust the pty
// limit and later tests fail to fork. The Linux and macOS integration job checks, after its last live test, that none
// is left. Windows has no such step: reading another process's command line there needs PowerShell, which no
// workflow uses; the fixture's own teardown fails a Windows test whose holder survives it.
#[test]
fn integration_fails_on_a_leftover_private_core_holder() {
    let lines = job_lines(&repo_file(".github/workflows/ci.yml"), "integration");
    let live = line_of(&lines, "sh tests/serial_resume.sh serial live");
    let at = line_of(
        &lines,
        "- name: No private core holder outlives the live tests",
    );
    assert!(live < at, "the check must follow the live tests");
    let step: Vec<_> = lines[at..]
        .iter()
        .skip(1)
        .take_while(|l| !l.starts_with("- "))
        .collect();
    assert!(
        step.iter().any(|l| l.contains("hold --socket")),
        "{step:#?}"
    );
    assert!(step.iter().any(|l| l.contains("exit 1")), "{step:#?}");
}

// The leftover check's one list of each: `prefixes='..'` (the fixture folder prefixes) and `roots='..'` (the temp roots
// the fixtures make them under) in scripts/dev/leftovers.sh, which scans the folders of those roots for those prefixes.
fn leftover_list(script: &str, name: &str) -> Vec<String> {
    let start = format!("{name}='");
    let lines: Vec<&str> = script.lines().filter(|l| l.starts_with(&start)).collect();
    assert_eq!(lines.len(), 1, "leftovers.sh has no single {name}= line");
    lines[0][start.len()..]
        .strip_suffix('\'')
        .unwrap_or_else(|| panic!("leftovers.sh's {name}= is not one quoted list"))
        .split_whitespace()
        .map(String::from)
        .collect()
}

// Each fixture folder `src` names, as (line, prefix, roots): a `format!` whose first argument is a string with a path
// component that starts `mx<letters>-`, and the roots the code around it (8 lines before, 5 after) makes it under:
// `/tmp`, and `temp_dir` for `std::env::temp_dir`. Comments are not code: one naming a fixture is not a fixture.
fn fixture_folders(src: &str) -> Vec<(usize, String, Vec<&'static str>)> {
    let mut out = format_folders(src);
    out.extend(maker_folders(src));
    out
}

/// The roots the code around line `line` (0-based) of `code` makes a folder under: 8 lines before, 5 after.
fn roots_near(code: &str, line: usize) -> Vec<&'static str> {
    let lines: Vec<&str> = code.lines().collect();
    let near = lines[line.saturating_sub(8)..(line + 6).min(lines.len())].join("\n");
    [("\"/tmp", "/tmp"), ("temp_dir()", "temp_dir")]
        .into_iter()
        .filter(|(code, _)| near.contains(code))
        .map(|(_, root)| root)
        .collect()
}

/// The fixture folders named by the one maker, `fixture_name("<prefix>")` (src/util.rs), each with the roots near it.
fn maker_folders(src: &str) -> Vec<(usize, String, Vec<&'static str>)> {
    let code = blanked(src, false);
    let b = code.as_bytes();
    let mut out = Vec::new();
    for (at, _) in code.match_indices("fixture_name(") {
        let quote = at + "fixture_name(".len();
        if b.get(quote) != Some(&b'"') {
            continue;
        }
        let end = literal_end(b, quote).expect("a string starts at its quote");
        let body = &code[quote + 1..end.saturating_sub(1)];
        let Some(letters) = body.strip_prefix("mx") else {
            continue;
        };
        let len = letters.bytes().take_while(u8::is_ascii_lowercase).count();
        if letters[len..] != *"-" {
            continue;
        }
        let line = code[..quote].matches('\n').count();
        out.push((line + 1, body.to_string(), roots_near(&code, line)));
    }
    out
}

/// The fixture folders a `format!` names itself, past the one maker: each is a pin finding.
fn format_folders(src: &str) -> Vec<(usize, String, Vec<&'static str>)> {
    let code = blanked(src, false);
    let b = code.as_bytes();
    let lines: Vec<&str> = code.lines().collect();
    let mut out = Vec::new();
    for (at, _) in code.match_indices("format!(") {
        let open = at + "format!(".len();
        let Some(quote) = b[open..].iter().position(|c| !c.is_ascii_whitespace()) else {
            continue;
        };
        let quote = open + quote;
        if b[quote] != b'"' {
            continue;
        }
        let end = literal_end(b, quote).expect("a string starts at its quote");
        let body = &code[quote + 1..end.saturating_sub(1)];
        let prefix = body.char_indices().find_map(|(k, _)| {
            let starts = k == 0 || body[..k].ends_with(['/', '\\']);
            let rest = &body[k..];
            let letters = rest.strip_prefix("mx")?;
            let len = letters.bytes().take_while(u8::is_ascii_lowercase).count();
            (starts && letters[len..].starts_with('-')).then(|| rest[..2 + len + 1].to_string())
        });
        let Some(prefix) = prefix else { continue };
        let line = code[..quote].matches('\n').count();
        let near = lines[line.saturating_sub(8)..(line + 6).min(lines.len())].join("\n");
        let roots = [("\"/tmp", "/tmp"), ("temp_dir()", "temp_dir")]
            .into_iter()
            .filter(|(code, _)| near.contains(code))
            .map(|(_, root)| root)
            .collect();
        out.push((line + 1, prefix, roots));
    }
    out
}

// Every fixture folder of `files` (path, source) that the leftover check would not see: a prefix missing from
// `prefixes`, a root missing from `roots`, or no root the check knows near it.
fn leftover_drift(
    files: &[(String, String)],
    prefixes: &[String],
    roots: &[String],
) -> Vec<String> {
    let mut drift = Vec::new();
    for (path, src) in files {
        for (line, prefix, near) in fixture_folders(src) {
            if !prefixes.contains(&prefix) {
                drift.push(format!(
                    "{path}:{line}: the prefix {prefix} is not in leftovers.sh's prefixes"
                ));
            }
            if near.is_empty() {
                drift.push(format!(
                    "{path}:{line}: {prefix} has no root near it (/tmp or std::env::temp_dir)"
                ));
            }
            for root in near.iter().filter(|r| !roots.iter().any(|x| x == *r)) {
                drift.push(format!(
                    "{path}:{line}: the root {root} is not in leftovers.sh's roots"
                ));
            }
        }
    }
    drift
}

// One maker: every fixture folder in src/ and tests/ is named by `mux_agent::util::fixture_name`, which tags it with the
// gate's id under a gate, so a gate's leftover check sees only its own folders. A `format!` that names an `mx<x>-`
// folder itself is refused.
#[test]
fn every_fixture_folder_is_named_by_the_one_tagged_maker() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut paths = Vec::new();
    rust_files(&root.join("src"), &mut paths);
    rust_files(&root.join("tests"), &mut paths);
    let mut found = Vec::new();
    for p in paths {
        let name = p
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        // This file's own samples are planted on purpose.
        if name == "tests/repo.rs" {
            continue;
        }
        let src = std::fs::read_to_string(&p).unwrap();
        for (line, prefix, _) in format_folders(&src) {
            found.push(format!("{name}:{line}: {prefix} named past fixture_name"));
        }
    }
    assert!(found.is_empty(), "{}", found.join("\n"));
    let made = "let d = std::env::temp_dir().join(mux_agent::util::fixture_name(\"mxb-\"));";
    let past = "let d = std::env::temp_dir().join(format!(\"mxb-{}\", id));";
    assert_eq!(
        (format_folders(made).len(), maker_folders(made).len()),
        (0, 1)
    );
    assert_eq!(
        (format_folders(past).len(), maker_folders(past).len()),
        (1, 0)
    );
}

// The leftover check scans every fixture folder: each prefix and each root a fixture in src/ or tests/ uses is on the
// script's one list of it.
#[test]
fn every_fixture_folder_is_one_the_leftover_check_scans() {
    let script = repo_file("scripts/dev/leftovers.sh");
    let (prefixes, roots) = (
        leftover_list(&script, "prefixes"),
        leftover_list(&script, "roots"),
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut paths = Vec::new();
    rust_files(&root.join("src"), &mut paths);
    rust_files(&root.join("tests"), &mut paths);
    let files: Vec<(String, String)> = paths
        .iter()
        .map(|p| {
            let name = p
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            (name, std::fs::read_to_string(p).unwrap())
        })
        .collect();
    let seen: std::collections::BTreeSet<String> = files
        .iter()
        .flat_map(|(_, src)| fixture_folders(src).into_iter().map(|(_, p, _)| p))
        .collect();
    for prefix in ["mxb-", "mxc-", "mxh-", "mxit-", "mxl-"] {
        assert!(
            seen.contains(prefix),
            "no fixture names a folder {prefix}: the scan of src/ and tests/ is broken"
        );
    }
    let drift = leftover_drift(&files, &prefixes, &roots);
    assert!(drift.is_empty(), "{}", drift.join("\n"));
}

// The drift check sees a fixture whose prefix or root is not on the lists, a fixture with no root it knows, and a
// `format!` that spans lines; a comment or a string outside `format!` is no fixture.
#[test]
fn the_leftover_drift_check_sees_a_missing_prefix_or_root() {
    let lists = |p: &[&str], r: &[&str]| -> (Vec<String>, Vec<String>) {
        (
            p.iter().map(|s| s.to_string()).collect(),
            r.iter().map(|s| s.to_string()).collect(),
        )
    };
    let (prefixes, roots) = lists(&["mxb-"], &["/tmp", "temp_dir"]);
    let drift = |src: &str, prefixes: &[String], roots: &[String]| {
        leftover_drift(&[("f.rs".into(), src.into())], prefixes, roots)
    };
    for src in [
        "let d = std::env::temp_dir().join(format!(\"mxz-{}\", id));",
        "let d = std::env::temp_dir().join(format!(\n    \"mxz-{}-{}\",\n    a,\n    b\n));",
        "let d = PathBuf::from(format!(\"/tmp/mxz-{}\", n));",
    ] {
        let found = drift(src, &prefixes, &roots);
        assert!(
            found.len() == 1 && found[0].contains("mxz-"),
            "{src}: {found:?}"
        );
    }
    let tmp_only = "let d = PathBuf::from(\"/tmp\").join(format!(\"mxb-{}\", n));";
    let (_, temp_dir_only) = lists(&[], &["temp_dir"]);
    let found = drift(tmp_only, &prefixes, &temp_dir_only);
    assert!(
        found.len() == 1 && found[0].contains("the root /tmp"),
        "{found:?}"
    );
    let rootless = "let d = Path::new(env!(\"CARGO_TARGET_TMPDIR\")).join(format!(\"mxb-{}\", n));";
    let found = drift(rootless, &prefixes, &roots);
    assert!(
        found.len() == 1 && found[0].contains("no root"),
        "{found:?}"
    );
    let clean = "// format!(\"mxz-{}\")\nlet s = \"mxz-1\";\nlet d = std::env::temp_dir().join(format!(\"mxb-{}\", id));";
    assert_eq!(drift(clean, &prefixes, &roots), Vec::<String>::new());
}

// The multiplexer rule: no tmux or rmux call in tests/ or scripts/ may reach a server it did not name. A server is named
// by `-S <socket>` or `-L <name>` on the call itself, before its command; TMUX_TMPDIR or RMUX_TMPDIR alone names none,
// and a call without either reaches the user's own default server. `kill-server` is only ever sent on such a call, and
// no tmux or rmux call in a script starts from `env -i` (it drops the endpoint fallbacks and the TMUX scrub at once),
// except the one named below.

/// What is wrong with one call in a script: its line number (the first of a continued line), the line, and why.
type ShFinding = (usize, String, &'static str);

/// Every tmux or rmux call in sh `text` that names no server (`-S` or `-L` before its command; `-V` alone asks only for
/// the version), every `kill-server` outside such a call, and every tmux or rmux call that `env -i` starts.
fn sh_mux_findings(text: &str) -> Vec<ShFinding> {
    let mut found = Vec::new();
    for (line, logical) in sh_logical_lines(text) {
        let mut why = Vec::new();
        for segment in sh_segments(&logical) {
            sh_segment_findings(&segment, &mut why);
        }
        found.extend(
            why.into_iter()
                .map(|w| (line, logical.trim().to_string(), w)),
        );
    }
    found
}

/// The lines of sh `text` with comments stripped and each `\` continuation joined to its next line, each with the
/// number of its first line.
fn sh_logical_lines(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut current: Option<(usize, String)> = None;
    for (n, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim_end();
        let (body, continued) = match line.strip_suffix('\\') {
            Some(body) => (body, true),
            None => (line, false),
        };
        let entry = current.get_or_insert_with(|| (n + 1, String::new()));
        entry.1.push_str(body);
        entry.1.push(' ');
        if !continued {
            out.extend(current.take());
        }
    }
    out.extend(current);
    out
}

/// The simple commands of one sh line: split at `;`, `&`, `|`, `(` and `)` outside quotes, with each `$( … )` and
/// backtick substitution its own command (its place in the outer command kept as one word).
fn sh_segments(line: &str) -> Vec<String> {
    let mut done = Vec::new();
    // The outer command, its double-quote state and whether a backtick opened the substitution.
    let mut outer: Vec<(String, bool, bool)> = Vec::new();
    let (mut current, mut single, mut double) = (String::new(), false, false);
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if single {
            current.push(c);
            single = c != '\'';
            i += 1;
            continue;
        }
        let tick = outer.last().is_some_and(|o| o.2);
        match c {
            '\\' => {
                current.push(c);
                current.extend(chars.get(i + 1));
                i += 2;
                continue;
            }
            '\'' if !double => {
                single = true;
                current.push(c);
            }
            '"' => {
                double = !double;
                current.push(c);
            }
            '$' if chars.get(i + 1) == Some(&'(') => {
                outer.push((std::mem::take(&mut current), double, false));
                double = false;
                i += 2;
                continue;
            }
            '`' if !tick => {
                outer.push((std::mem::take(&mut current), double, true));
                double = false;
            }
            '`' => {
                done.push(std::mem::take(&mut current));
                let (text, quoted, _) = outer.pop().unwrap();
                (current, double) = (text, quoted);
                current.push('X');
            }
            ')' if !double && !tick && !outer.is_empty() => {
                done.push(std::mem::take(&mut current));
                let (text, quoted, _) = outer.pop().unwrap();
                (current, double) = (text, quoted);
                current.push('X');
            }
            ';' | '&' | '|' | '(' | ')' if !double => done.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
        i += 1;
    }
    done.push(current);
    done.extend(outer.into_iter().rev().map(|o| o.0));
    done
}

/// The words of one sh command, quotes kept: split at blanks outside quotes.
fn sh_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let (mut word, mut single, mut double, mut escaped) = (String::new(), false, false, false);
    for c in command.chars() {
        if escaped {
            word.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' if !single => {
                word.push(c);
                escaped = true;
            }
            '\'' if !double => {
                single = !single;
                word.push(c);
            }
            '"' if !single => {
                double = !double;
                word.push(c);
            }
            c if c.is_whitespace() && !single && !double => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            _ => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// `word` with its quote characters dropped.
fn unquote(word: &str) -> String {
    word.chars().filter(|c| !matches!(c, '"' | '\'')).collect()
}

/// Whether sh `word` is a variable assignment (`NAME=value`).
fn sh_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.bytes().next().is_some_and(|c| !c.is_ascii_digit()) && name.bytes().all(ident)
    })
}

/// What is wrong with one simple sh command, pushed to `why`; shell text after `-c` is checked as its own commands.
/// The command word comes after any assignments, keywords and the prefix commands `env` (its options, assignments
/// and `"$@"`) and `timeout` (its options and duration).
fn sh_segment_findings(command: &str, why: &mut Vec<&'static str>) {
    let words = sh_words(command);
    for pair in words.windows(2) {
        let quoted = pair[1].len() >= 2 && (pair[1].starts_with('\'') || pair[1].starts_with('"'));
        if pair[0] == "-c" && quoted {
            for inner in sh_segments(&pair[1][1..pair[1].len() - 1]) {
                sh_segment_findings(&inner, why);
            }
        }
    }
    const PREFIXES: [&str; 14] = [
        "if", "then", "do", "else", "elif", "while", "until", "!", "{", "exec", "command", "nohup",
        "time", "sudo",
    ];
    let (mut at, mut cleared) = (0, false);
    while let Some(word) = words.get(at) {
        if sh_assignment(word) || PREFIXES.contains(&word.as_str()) {
            at += 1;
        } else if word == "env" {
            at += 1;
            while let Some(arg) = words.get(at) {
                match arg.as_str() {
                    "-i" | "-" | "--ignore-environment" => {
                        cleared = true;
                        at += 1;
                    }
                    "-u" | "--unset" | "-C" | "--chdir" => at += 2,
                    "\"$@\"" | "$@" => at += 1,
                    arg if arg.starts_with('-') || sh_assignment(arg) => at += 1,
                    _ => break,
                }
            }
        } else if word == "timeout" {
            at += 1;
            while words.get(at).is_some_and(|w| w.starts_with('-')) {
                at += 1;
            }
            at += 1;
        } else {
            break;
        }
    }
    let program = words.get(at).map(|w| unquote(w)).unwrap_or_default();
    if matches!(program.rsplit('/').next(), Some("tmux" | "rmux")) {
        if cleared {
            why.push("env -i on a tmux or rmux call");
        }
        let (mut k, mut named, mut version) = (at + 1, false, false);
        while let Some(flag) = words.get(k).filter(|w| w.starts_with('-')) {
            named |= flag.starts_with("-S") || flag.starts_with("-L");
            version |= flag == "-V";
            k += if matches!(flag.as_str(), "-c" | "-f" | "-L" | "-S" | "-T") {
                2
            } else {
                1
            };
        }
        if !named && !version {
            why.push("a tmux or rmux call that names no server (-S or -L)");
        }
    } else if words.iter().any(|w| unquote(w) == "kill-server") {
        why.push("kill-server on a call that names no server (-S or -L)");
    }
}

/// The Rust sites in tests/ that start the multiplexer binary, by file and enclosing function, with the argument on that
/// same command that names its server; `-V` asks only for the version and reaches no server.
const MUX_SITES: [(&str, &str, &str); 6] = [
    ("tests/support/mod.rs", "binary", r#".arg("-V")"#),
    ("tests/support/mod.rs", "boot", r#".arg("-S")"#),
    ("tests/support/mod.rs", "try_call", r#".arg("-S")"#),
    ("tests/live_windows.rs", "rmux", r#".arg("-L")"#),
    (
        "tests/live.rs",
        "tagged_pane_cannot_spawn_and_gone_pane_vs_dead_socket",
        r#".arg("-S")"#,
    ),
    ("tests/live.rs", "attach", r#".arg("-S")"#),
];

/// The one `env -i` on a tmux call in scripts/: tmux copies its global environment from the client that starts its
/// server, and every pane the bench's agents open inherits it, so only a cleared start keeps the caller's own session
/// (TMUX, its state, CLAUDE_*) out of them. Its `-S` names the bench's private socket on the same command.
const CLEARED_MUX_START: (&str, &str) = (
    "scripts/dev/bench-list.sh",
    r#"env -i "$@" tmux -S "$socket" -f /dev/null new-session"#,
);

/// In Rust `src` (file `file`): every `Command::new` of the multiplexer binary outside `sites`, or without its site's
/// argument, and every string literal holding `kill-server` that is neither the argument of a named helper
/// (`try_call(&[`, `rmux().arg(`) nor shell text naming its server (` -S ` or ` -L `). Also the enclosing functions of
/// the sites it found, so a site that is gone is seen.
fn rust_mux_findings(
    file: &str,
    src: &str,
    sites: &[(&str, &str, &str)],
) -> (Vec<String>, Vec<String>) {
    // Structure from the masked code (strings blank, so a brace in a string is no brace), text from the code with its
    // strings kept; both keep every byte position.
    let code = mask(src);
    let kept = blanked(src, false);
    let b = code.as_bytes();
    let fns = fn_bodies(&code);
    let enclosing = |at: usize| {
        fns.iter()
            .filter(|f| f.1 < at && at < f.2)
            .max_by_key(|f| f.1)
    };
    let close_of = |open: usize| {
        let mut depth = 0;
        (open..b.len())
            .find(|&k| {
                depth += match b[k] {
                    b'(' => 1,
                    b')' => -1,
                    _ => 0,
                };
                depth == 0
            })
            .unwrap_or(b.len())
    };
    const NEW: &str = "Command::new(";
    let starts: Vec<(usize, String)> = code
        .match_indices(NEW)
        .map(|(at, _)| {
            let open = at + NEW.len() - 1;
            (at, kept[open + 1..close_of(open)].trim().to_string())
        })
        .filter(|(_, binary)| mux_binary(file, binary))
        .collect();
    let (mut found, mut seen) = (Vec::new(), Vec::new());
    for (n, (at, binary)) in starts.iter().enumerate() {
        let Some((name, _, end)) = enclosing(*at) else {
            found.push(format!("{file}: Command::new({binary}) outside a function"));
            continue;
        };
        let Some(&(_, _, names)) = sites.iter().find(|s| s.0 == file && s.1 == name) else {
            found.push(format!(
                "{file}: fn {name}: Command::new({binary}) outside the named multiplexer helpers"
            ));
            continue;
        };
        seen.push(name.clone());
        // This command runs to the next multiplexer start in the same function, or the function's end.
        let until = starts.get(n + 1).map_or(*end, |next| next.0.min(*end));
        if !kept[*at..until].contains(names) {
            found.push(format!(
                "{file}: fn {name}: Command::new({binary}) without {names} on the same command"
            ));
        }
    }
    found.extend(kill_server_literals(file, src, &code, &kept));
    (found, seen)
}

/// Whether the argument of a `Command::new` in `file` is the multiplexer binary: it names tmux or rmux, is a
/// fixture's `binary()`, or is one of the support harness's own names for it (`Server`'s `bin` and the `bin` that
/// `Mux::binary` asks for its version). A binary held under any other name is not seen.
fn mux_binary(file: &str, binary: &str) -> bool {
    binary.contains("tmux")
        || binary.contains("rmux")
        || binary.contains("binary()")
        || (file == "tests/support/mod.rs" && matches!(binary, "&self.bin" | "&bin"))
}

/// The functions with a body in masked `code`: name, opening brace and the byte after the closing one.
fn fn_bodies(code: &str) -> Vec<(String, usize, usize)> {
    let b = code.as_bytes();
    let mut out = Vec::new();
    for (at, _) in code.match_indices("fn ") {
        if at > 0 && ident(b[at - 1]) {
            continue;
        }
        let name: String = code[at + 3..]
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if name.is_empty() {
            continue;
        }
        let mut depth = 0i32;
        let mut open = None;
        for (k, &c) in b.iter().enumerate().skip(at) {
            match c {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                b'{' if depth == 0 => {
                    open = Some(k);
                    break;
                }
                b';' if depth == 0 => break,
                _ => {}
            }
        }
        let Some(open) = open else { continue };
        let mut depth = 0;
        let close = (open..b.len())
            .find(|&k| {
                depth += match b[k] {
                    b'{' => 1,
                    b'}' => -1,
                    _ => 0,
                };
                depth == 0
            })
            .map_or(b.len(), |k| k + 1);
        out.push((name, open, close));
    }
    out
}

/// The helpers that send their arguments to a server they name: `Server::try_call` (`-S`) and the Windows `rmux()`
/// (`-L`). A `"kill-server"` literal is allowed as their argument.
const KILL_SERVER_HELPERS: [&str; 2] = ["try_call(&[", "rmux().arg("];

/// Each string literal of `src` holding `kill-server` that is neither exactly `"kill-server"` given to one of
/// `KILL_SERVER_HELPERS` nor shell text naming its server (` -S ` or ` -L ` before it). `code` is `src` masked and
/// `kept` is `src` with only its comments blank.
fn kill_server_literals(file: &str, src: &str, code: &str, kept: &str) -> Vec<String> {
    let (b, masked) = (kept.as_bytes(), code.as_bytes());
    let mut found = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let literal = (masked[i] == b' ' && b[i] != b' ')
            .then(|| literal_end(b, i))
            .flatten();
        let Some(end) = literal else {
            i += 1;
            continue;
        };
        let text = &kept[i..end];
        if let Some(at) = text.find("kill-server") {
            let before = kept[..i].trim_end();
            let helper = text == "\"kill-server\""
                && KILL_SERVER_HELPERS.iter().any(|h| before.ends_with(h));
            let named = text[..at].contains(" -S ") || text[..at].contains(" -L ");
            if !helper && !named {
                let line = src[..i].matches('\n').count() + 1;
                found.push(format!(
                    "{file}:{line}: {text}: kill-server outside a helper that names its server"
                ));
            }
        }
        i = end;
    }
    found
}

#[test]
fn the_multiplexer_pin_refuses_a_script_call_that_names_no_server() {
    for bad in [
        "tmux kill-server",
        "rmux kill-server",
        "env -u TMUX tmux kill-server",
        "TMUX_TMPDIR=/tmp/x tmux kill-server",
        "RMUX_TMPDIR=/tmp/x rmux kill-server",
        "x=$(tmux display-message -p '#{pid}')",
        "/opt/homebrew/bin/tmux ls",
        "\"$bin\" kill-server",
        "sh -c 'tmux kill-server'",
        "tmux wait-for -S hold",
        "tmux \\\n    kill-server",
        "timeout 5 tmux ls; tmux -S \"$s\" ls",
    ] {
        let found = sh_mux_findings(bad);
        assert_eq!(found.len(), 1, "{bad:?}: {found:?}");
    }
    for good in [
        "tmux -S \"$socket\" -N kill-server >/dev/null 2>&1 || :",
        "server_pid=$(tmux -S \"$socket\" -N display-message -p '#{pid}' 2>/dev/null || :)",
        "rmux -L \"$name\" ls",
        "env -u TMUX -u TMUX_PANE tmux -S \"$s\" ls",
        "tmux -V",
        "test \"$(\"$bin\" -V)\" = \"tmux $version\"",
        "for tool in cargo hyperfine jq tmux; do",
        "echo \"building tmux $version in $src\" >&2",
        "bin=\"$out/bin/tmux\"",
        "# tmux kill-server",
        "tmux -S \"$socket\" -N send-keys -t \"$pane\" -l \\\n    \"$1 >$run.out\"",
    ] {
        assert_eq!(sh_mux_findings(good), Vec::new(), "{good:?}");
    }
}

#[test]
fn the_multiplexer_pin_refuses_env_i_on_a_script_call() {
    for bad in [
        "env -i \"$@\" tmux -S \"$socket\" new-session -d sh",
        "env - rmux -L x ls",
        "env --ignore-environment HOME=/x tmux -S \"$s\" ls",
    ] {
        let found = sh_mux_findings(bad);
        assert_eq!(found.len(), 1, "{bad:?}: {found:?}");
        assert!(found[0].2.contains("env -i"), "{bad:?}: {found:?}");
    }
    for good in ["env -i \"$@\" sh", "env -u RMUX rmux -L x ls"] {
        assert_eq!(sh_mux_findings(good), Vec::new(), "{good:?}");
    }
}

#[test]
fn the_multiplexer_pin_refuses_a_rust_call_outside_its_helpers() {
    let sites = [
        ("f.rs", "call", r#".arg("-L")"#),
        ("f.rs", "boot", r#".arg("-S")"#),
    ];
    let findings = |src: &str| rust_mux_findings("f.rs", src, &sites).0;
    for bad in [
        // Outside every named site.
        "fn helper() {\n    let c = Command::new(\"tmux\");\n}\n",
        "fn other() {\n    run(Command::new(live.server.binary()).args([\"-N\", \"ls\"]));\n}\n",
        // A named site without its argument, or a second command in it after the first.
        "fn call() {\n    Command::new(\"rmux\").arg(\"ls\");\n}\n",
        "fn call() {\n    Command::new(\"rmux\").arg(\"-L\").arg(&s);\n    Command::new(\"rmux\").arg(\"ls\");\n}\n",
        // `kill-server` outside a named helper, or in shell text that names no server.
        "fn x() {\n    run(Command::new(\"sh\").args([\"kill-server\"]));\n}\n",
        "fn x() {\n    run(Command::new(\"sh\").args([\"-c\", \"tmux kill-server\"]));\n}\n",
    ] {
        let found = findings(bad);
        assert_eq!(found.len(), 1, "{bad:?}: {found:?}");
    }
    let good = "fn call() {\n    let mut c = Command::new(\"rmux\");\n    c.arg(\"-L\").arg(&s);\n}\n\
        fn boot() {\n    let mut start = Command::new(live.server.binary());\n    start\n        .arg(\"-S\");\n}\n\
        fn drop() {\n    let _ = self.try_call(&[\"kill-server\"]);\n    let _ = output(self.rmux().arg(\"kill-server\"), LIMIT);\n}\n\
        fn hook() {\n    let line = format!(\"{tmux} -S '{socket}' kill-server\");\n    Command::new(\"sh\");\n}\n\
        // Command::new(\"tmux\") kill-server, in a comment\n";
    let (found, sites_seen) = rust_mux_findings("f.rs", good, &sites);
    assert_eq!(found, Vec::<String>::new());
    assert_eq!(sites_seen, ["call", "boot"]);
    // The same text in another file is outside every site.
    assert_eq!(rust_mux_findings("g.rs", good, &sites).0.len(), 2);
}

/// The tracked sh scripts of tests/ and scripts/: every `.sh` file and the entry shim `scripts/mux-agent`.
fn sh_scripts() -> Vec<String> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, out);
            } else if path.extension().is_some_and(|e| e == "sh") {
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut out = vec!["scripts/mux-agent".to_string()];
    walk(&root.join("tests"), root, &mut out);
    walk(&root.join("scripts"), root, &mut out);
    out.sort();
    out
}

#[test]
fn every_multiplexer_call_in_tests_and_scripts_names_its_server() {
    let mut findings = Vec::new();
    let mut cleared = 0;
    for file in sh_scripts() {
        for (line, text, why) in sh_mux_findings(&repo_file(&file)) {
            if why.contains("env -i")
                && file == CLEARED_MUX_START.0
                && text.contains(CLEARED_MUX_START.1)
            {
                cleared += 1;
                continue;
            }
            findings.push(format!("{file}:{line}: {why}: {text}"));
        }
    }
    assert_eq!(
        cleared, 1,
        "the named env -i exception {CLEARED_MUX_START:?} is gone or doubled"
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("tests"), &mut files);
    let mut seen = Vec::new();
    for path in files {
        let file = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        // This file's own samples are planted on purpose.
        if file == "tests/repo.rs" {
            continue;
        }
        let (found, sites) = rust_mux_findings(&file, &repo_file(&file), &MUX_SITES);
        findings.extend(found);
        seen.extend(sites.into_iter().map(|s| (file.clone(), s)));
    }
    assert_eq!(findings, Vec::<String>::new());
    for (file, name, _) in MUX_SITES {
        let count = seen.iter().filter(|(f, n)| f == file && n == name).count();
        assert_eq!(
            count, 1,
            "{file}: fn {name}: the named site is gone or doubled"
        );
    }
}

/// The multiplexer command words the slice's code may name, each only in a named builder (`MUX_BUILDERS`).
const MUX_WORDS: [&str; 17] = [
    "new-session",
    "new-window",
    "set-option",
    "show-options",
    "display-message",
    "show-environment",
    "set-environment",
    "attach-session",
    "switch-client",
    "respawn-pane",
    "kill-pane",
    "kill-session",
    "kill-server",
    "if-shell",
    "list-sessions",
    "list-clients",
    "list-panes",
];

/// Slice 3a: the only functions in src/session and src/board that build a multiplexer argv. Every free value they take
/// is checked first: a folder or state root by `quote::mux_value`, a name by `check_name`, a core by `is_core_name`, a
/// token by `is_nonce`, a pane by `pane_id`, a launch by `Launch::new`'s allowlist.
const MUX_BUILDERS: &[(&str, &str)] = &[
    ("src/session/open.rs", "create_first"),
    ("src/session/open.rs", "probe"),
    ("src/session/open.rs", "mark"),
    ("src/session/open.rs", "mark_pane"),
    ("src/session/open.rs", "listings"),
    ("src/session/open.rs", "exists"),
    ("src/session/open.rs", "scrub"),
    ("src/session/open.rs", "took"),
    ("src/session/open.rs", "attach"),
    ("src/session/open.rs", "switch"),
    ("src/session/open.rs", "socket_path"),
    ("src/session/panes.rs", "refresh"),
    ("src/session/panes.rs", "retry"),
    ("src/session/panes.rs", "kill"),
    ("src/session/panes.rs", "guarded"),
    ("src/session/verb.rs", "server_up"),
];

/// Every multiplexer command word in the non-test code of `src`, as (enclosing function, word): a string literal that
/// starts with the word. Comments and `#[cfg(test)]` items are not read.
fn mux_word_sites(src: &str) -> Vec<(String, String)> {
    let code = mask(src);
    let mut kept = blanked(src, false).into_bytes();
    blank_spans(&mut kept, &test_spans(code.as_bytes()));
    let kept = String::from_utf8(kept).expect("only whole items are blanked");
    let fns = fn_bodies(&code);
    let mut out = Vec::new();
    for word in MUX_WORDS {
        for (at, _) in kept.match_indices(&format!("\"{word}")) {
            let name = fns
                .iter()
                .filter(|f| f.1 < at && at < f.2)
                .max_by_key(|f| f.1)
                .map_or_else(|| "(no function)".to_string(), |f| f.0.clone());
            out.push((name, word.to_string()));
        }
    }
    out
}

// Slice 3a: no multiplexer argv in src/session or src/board is built outside the named builders, every builder is
// still there, and `open`'s code never names `kill-server`.
#[test]
fn the_slice_builds_multiplexer_argv_only_in_its_named_builders() {
    let mut findings = Vec::new();
    let mut seen = Vec::new();
    for dir in ["src/session", "src/board"] {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        rust_files(&root.join(dir), &mut files);
        files.sort();
        for path in files {
            let file = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            for (name, word) in mux_word_sites(&repo_file(&file)) {
                if file.starts_with("src/session/") && word == "kill-server" {
                    findings.push(format!("{file}: fn {name}: open names kill-server"));
                } else if MUX_BUILDERS.contains(&(file.as_str(), name.as_str())) {
                    seen.push((file.clone(), name));
                } else {
                    findings.push(format!(
                        "{file}: fn {name}: {word} outside the named builders"
                    ));
                }
            }
        }
    }
    assert_eq!(findings, Vec::<String>::new());
    for (file, name) in MUX_BUILDERS {
        assert!(
            seen.iter().any(|(f, n)| f == file && n == name),
            "{file}: fn {name}: the named builder is gone"
        );
    }
}

// The scan itself: a word in an unnamed function, a `kill-server` in a builder, and nothing in a comment or a test.
#[test]
fn the_slice_argv_scan_sees_a_stray_call() {
    let stray = "fn helper() {\n    let a = [\"switch-client\", \"-t\", t];\n}\n";
    assert_eq!(
        mux_word_sites(stray),
        [("helper".to_string(), "switch-client".to_string())]
    );
    let formatted = "fn kill(p: &str) {\n    format!(\"kill-pane -t {p}\")\n}\n";
    assert_eq!(
        mux_word_sites(formatted),
        [("kill".to_string(), "kill-pane".to_string())]
    );
    let quiet = "// \"kill-server\"\nfn x() {}\n#[cfg(test)]\nmod t {\n    fn y() { let _ = \"kill-server\"; }\n}\n";
    assert!(
        mux_word_sites(quiet).is_empty(),
        "{:?}",
        mux_word_sites(quiet)
    );
}

// Slice 3a, item 2: `open` names the default server by its label (`-L default`) and builds no socket path of its own:
// no `default_socket`, no `tmux-<uid>` or `rmux-<uid>` folder, no TMUX_TMPDIR or RMUX_TMPDIR read or set.
#[test]
fn open_builds_no_default_socket_path() {
    let code = without_tests(&repo_file("src/session/verb.rs"));
    let kept = {
        let src = repo_file("src/session/verb.rs");
        let mut b = blanked(&src, false).into_bytes();
        blank_spans(&mut b, &test_spans(mask(&src).as_bytes()));
        String::from_utf8(b).unwrap()
    };
    assert!(
        !code.contains("fn default_socket"),
        "the constructed default path is back"
    );
    for word in ["TMUX_TMPDIR", "RMUX_TMPDIR", "tmux-{", "rmux-{", "geteuid"] {
        assert!(
            !kept.contains(word),
            "src/session/verb.rs builds a default socket path: {word}"
        );
    }
    assert!(
        kept.contains(r#""-L".to_string(), "default".to_string()"#),
        "the default label is gone"
    );
}

/// What starts mux-agent or hc in Rust test source: the built binary, or hc by either of its names.
const SPAWN_NAMES: [&str; 5] = [
    "CARGO_BIN_EXE_mux-agent",
    r#""hc""#,
    r#""hc.exe""#,
    r#""herdr-core""#,
    r#""herdr-core.exe""#,
];

/// Text on a command that makes it a launch of mux-agent even when its program is another one: the built binary, the
/// variables that hand it on (the entry shims' MUX_AGENTS_BIN, the fake client's MUX_IT_ENTRY), and MUX_IT_DIR, without
/// which the fake client runs nothing (with it, a `--session-id` or `--resume` runs `mux-agent report` from PATH).
const LAUNCH_MARKERS: [&str; 4] = [
    "CARGO_BIN_EXE_mux-agent",
    r#""MUX_AGENTS_BIN""#,
    r#""MUX_IT_ENTRY""#,
    r#""MUX_IT_DIR""#,
];

/// In Rust `src` (file `file`): every launch of mux-agent or hc not given the private env, unless `allowed` names its
/// file, function and a text on its line. A launch is a `Command::new` whose argument names one of `SPAWN_NAMES`, a
/// `let`, `const` or `static` holding one in scope, or a field of `fields` for that file; or one whose command (up to
/// the next `Command::new` of its function) carries a `LAUNCH_MARKERS` text; or a library launch with this process's
/// own environment, a `Box::new(..NativeHc)` (a context whose hc calls inherit it) or `spawn::captured(`. A command
/// launch must be bound by `let`, and that same variable given to `private_env(&mut <name>` later in its function;
/// one cleared there (`env_clear()`) is a finding too. Also the allowed exceptions it saw, as (function, text), in
/// order, so one that is gone is seen.
fn private_env_findings(
    file: &str,
    src: &str,
    allowed: &[(&str, &str, &str, &str)],
    fields: &[(&str, &str)],
) -> (Vec<String>, Vec<(String, String)>) {
    // Structure from the masked code (strings blank), text from the code with its strings kept; both keep every byte
    // position.
    let code = mask(src);
    let kept = blanked(src, false);
    let b = code.as_bytes();
    let fns = fn_bodies(&code);
    let enclosing = |at: usize| {
        fns.iter()
            .filter(|f| f.1 < at && at < f.2)
            .max_by_key(|f| f.1)
    };
    let close_of = |open: usize| {
        let mut depth = 0;
        (open..b.len())
            .find(|&k| {
                depth += match b[k] {
                    b'(' => 1,
                    b')' => -1,
                    _ => 0,
                };
                depth == 0
            })
            .unwrap_or(b.len())
    };
    let ident = |text: &str| -> String {
        text.chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect()
    };
    // The names holding one: a `let` (in scope in its function) or a `const` or `static` (in the whole file).
    let mut holders: Vec<(String, Option<usize>)> = Vec::new();
    for spawned in SPAWN_NAMES {
        for (at, _) in kept.match_indices(spawned) {
            let start = code[..at].rfind([';', '{', '}']).map_or(0, |k| k + 1);
            let statement = kept[start..at].trim_start();
            let statement = statement.strip_prefix("pub ").unwrap_or(statement);
            let (scope, rest) = if let Some(rest) = statement.strip_prefix("let ") {
                (enclosing(at).map(|f| f.1), rest)
            } else if let Some(rest) = statement
                .strip_prefix("const ")
                .or_else(|| statement.strip_prefix("static "))
            {
                (None, rest)
            } else {
                continue;
            };
            let rest = rest.trim_start();
            let name = ident(rest.strip_prefix("mut ").unwrap_or(rest).trim_start());
            if !name.is_empty() {
                holders.push((name, scope));
            }
        }
    }
    // The line `at` is on, trimmed: what an exception names.
    let line_of = |at: usize| {
        let from = kept[..at].rfind('\n').map_or(0, |k| k + 1);
        let to = kept[at..].find('\n').map_or(kept.len(), |k| at + k);
        kept[from..to].trim()
    };
    let (mut found, mut seen) = (Vec::new(), Vec::new());
    let excepted = |name: &str, at: usize, seen: &mut Vec<(String, String)>| {
        let line = line_of(at);
        match allowed
            .iter()
            .find(|a| a.0 == file && a.1 == name && line.contains(a.2))
        {
            Some(a) => {
                seen.push((name.to_string(), a.2.to_string()));
                true
            }
            None => false,
        }
    };
    const NEW: &str = "Command::new(";
    let news: Vec<usize> = code.match_indices(NEW).map(|(at, _)| at).collect();
    for (n, &at) in news.iter().enumerate() {
        let open = at + NEW.len() - 1;
        let arg = kept[open + 1..close_of(open)].trim().to_string();
        let Some((name, body_open, end)) = enclosing(at) else {
            if SPAWN_NAMES.iter().any(|s| arg.contains(s)) {
                found.push(format!("{file}: Command::new({arg}) outside a function"));
            }
            continue;
        };
        // This command runs to the next `Command::new` in the same function, or the function's end.
        let until = news.get(n + 1).map_or(*end, |&next| next.min(*end));
        let bare = arg.trim_start_matches('&');
        let direct = SPAWN_NAMES.iter().any(|s| arg.contains(s))
            || fields.iter().any(|f| f.0 == file && f.1 == arg)
            || holders
                .iter()
                .any(|(holder, scope)| holder == bare && scope.is_none_or(|o| *body_open == o));
        let marked = LAUNCH_MARKERS.iter().any(|m| kept[at..until].contains(m));
        if !direct && !marked {
            continue;
        }
        if excepted(name, at, &mut seen) {
            continue;
        }
        // Bound by `let [mut] <variable> = [path::]Command::new(`.
        let start = code[..at].rfind([';', '{', '}']).map_or(0, |k| k + 1);
        let before = code[start..at].trim();
        let variable = before
            .strip_prefix("let ")
            .map(|r| r.trim_start())
            .map(|r| r.strip_prefix("mut ").unwrap_or(r).trim_start())
            .map(&ident)
            .filter(|v| !v.is_empty());
        let Some(variable) = variable else {
            found.push(format!(
                "{file}: fn {name}: Command::new({arg}) is not bound to a variable private_env can be given"
            ));
            continue;
        };
        // The private_env call on this variable, and what the command did before it.
        let squeeze = |t: &str| t.split_whitespace().collect::<String>();
        let guard = code[at..*end]
            .match_indices("private_env(")
            .map(|(k, _)| at + k)
            .find(|&k| {
                squeeze(&code[k..(k + 80 + variable.len()).min(*end)])
                    .starts_with(&format!("private_env(&mut{variable},"))
            });
        let launched_first = guard.is_some_and(|g| {
            let before = squeeze(&code[at + NEW.len()..g]);
            let b = before.as_bytes();
            let word_byte = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'.';
            let bounded = |k: usize| k == 0 || !word_byte(b[k - 1]);
            [".output(", ".spawn(", ".status("].iter().any(|call| {
                before
                    .match_indices(&format!("{variable}{call}"))
                    .any(|(k, _)| bounded(k))
            }) || ["(&mut", "(", "(&"].iter().any(|open| {
                [")", ","]
                    .iter()
                    .any(|close| before.contains(&format!("{open}{variable}{close}")))
                    || before.contains(&format!("{open}{variable}."))
            })
        });
        if launched_first {
            found.push(format!(
                "{file}: fn {name}: Command::new({arg}) is launched before private_env(&mut {variable}, ..)"
            ));
        } else if guard.is_none() {
            found.push(format!(
                "{file}: fn {name}: Command::new({arg}) without private_env(&mut {variable}, ..)"
            ));
        } else if code[at..until].contains("env_clear()") {
            found.push(format!(
                "{file}: fn {name}: Command::new({arg}) clears its environment"
            ));
        }
    }
    // Library launches with this process's own environment.
    let mut library: Vec<(usize, &str)> = code
        .match_indices("Box::new(")
        .filter(|(at, _)| {
            let open = at + "Box::new(".len() - 1;
            code[open + 1..close_of(open)].trim().ends_with("NativeHc")
        })
        .map(|(at, _)| {
            (
                at,
                "a context whose hc calls inherit this process's environment (NativeHc)",
            )
        })
        .collect();
    library.extend(code.match_indices("spawn::captured(").map(|(at, _)| {
        (
            at,
            "spawn::captured, which inherits this process's environment",
        )
    }));
    library.sort();
    for (at, what) in library {
        let name = enclosing(at).map_or(String::new(), |f| f.0.clone());
        if !excepted(&name, at, &mut seen) {
            found.push(format!("{file}: fn {name}: {what}"));
        }
    }
    (found, seen)
}

/// Whether the spawn pin scans `file`: every Rust file under tests/, nested modules included, but this one (its own
/// samples are planted on purpose).
fn spawn_scanned(file: &str) -> bool {
    file.starts_with("tests/") && file.ends_with(".rs") && file != "tests/repo.rs"
}

#[test]
fn the_spawn_pin_scans_nested_test_modules_and_needs_private_env_before_the_launch() {
    // The reviewer's planted cases: a nested test module, and output() before private_env on the same command.
    for (file, scanned) in [
        ("tests/native/mod.rs", true),
        ("tests/support/deep/x.rs", true),
        ("tests/cli.rs", true),
        ("tests/repo.rs", false),
    ] {
        assert_eq!(spawn_scanned(file), scanned, "{file}");
    }
    let late = "fn f() {\n    let mut c = Command::new(\"hc\");\n    let out = c.output();\n    private_env(&mut c, &d);\n}\n";
    assert_eq!(
        private_env_findings("f.rs", late, &[], &[]).0.len(),
        1,
        "{late}"
    );
    let spawned = "fn f() {\n    let mut c = Command::new(env!(\"CARGO_BIN_EXE_mux-agent\"));\n    let child = bounded::start(&mut c);\n    private_env(&mut c, &d);\n}\n";
    assert_eq!(
        private_env_findings("f.rs", spawned, &[], &[]).0.len(),
        1,
        "{spawned}"
    );
    let first = "fn f() {\n    let mut c = Command::new(\"hc\");\n    private_env(&mut c, &d);\n    let out = bounded::output(c.arg(\"x\"), LIMIT);\n}\n";
    assert_eq!(
        private_env_findings("f.rs", first, &[], &[]).0,
        Vec::<String>::new()
    );
}

#[test]
fn the_private_env_pin_refuses_an_unguarded_spawn() {
    let allowed = [
        (
            "f.rs",
            "keeper",
            "let mut k = Command::new(",
            "a sample exception",
        ),
        (
            "f.rs",
            "probe_ok",
            "NativeHc",
            "a sample NativeHc exception",
        ),
    ];
    let fields = [("f.rs", "&self.hc")];
    let findings = |src: &str| private_env_findings("f.rs", src, &allowed, &fields).0;
    for bad in [
        // The binary, hc or herdr-core with no private_env on it.
        "fn helper() {\n    let mut c = Command::new(env!(\"CARGO_BIN_EXE_mux-agent\"));\n}\n",
        "fn hc() {\n    let mut c = Command::new(\"hc\");\n    c.arg(\"status\");\n}\n",
        "fn hc() {\n    let mut c = Command::new(\"herdr-core.exe\");\n}\n",
        // Through a variable or a named field that holds it.
        "fn f() {\n    let bin = env!(\"CARGO_BIN_EXE_mux-agent\");\n    let mut c = Command::new(bin);\n}\n",
        "fn core() {\n    let mut c = Command::new(&self.hc);\n}\n",
        // private_env, then a clear on the same command.
        "fn f() {\n    let mut c = Command::new(\"hc\");\n    private_env(&mut c, &dir);\n    c.env_clear();\n}\n",
        // The exception's statement in another function.
        "fn other() {\n    let mut k = Command::new(env!(\"CARGO_BIN_EXE_mux-agent\"));\n}\n",
        // private_env on another command of the function, not this one.
        "fn f() {\n    let mut a = Command::new(\"hc\");\n    let mut b = Command::new(\"sh\");\n    private_env(&mut b, &d);\n}\n",
        // A launch not bound to a variable: private_env cannot be given to it.
        "fn f() {\n    Command::new(env!(\"CARGO_BIN_EXE_mux-agent\")).arg(\"x\").output();\n    private_env(&mut other, &d);\n}\n",
        // Indirect: a shell or a client given the binary or an entry that runs it.
        "fn f() {\n    let mut sh = Command::new(\"sh\");\n    sh.env(\"MUX_AGENTS_BIN\", env!(\"CARGO_BIN_EXE_mux-agent\"));\n}\n",
        "fn f() {\n    let mut c = Command::new(&client);\n    c.env(\"MUX_IT_ENTRY\", entry(&bin));\n}\n",
        "fn f() {\n    Command::new(\"sh\").env(\"MUX_AGENTS_BIN\", env!(\"CARGO_BIN_EXE_mux-agent\"));\n}\n",
        // A library launch of hc with the test process's own environment.
        "fn probe() {\n    let c = Ctx { hc: Box::new(mux_agent::hc::NativeHc) };\n}\n",
        "fn f() {\n    mux_agent::spawn::captured(&hc, &[\"--version\"], t);\n}\n",
    ] {
        let found = findings(bad);
        assert_eq!(found.len(), 1, "{bad:?}: {found:?}");
    }
    let good = "fn command() {\n    let mut c = Command::new(env!(\"CARGO_BIN_EXE_mux-agent\"));\n    \
        private_env(&mut c, &fixture_dir(\"mxit-\"));\n    c\n}\n\
        fn holder() {\n    let bin = env!(\"CARGO_BIN_EXE_mux-agent\");\n    run(bin);\n}\n\
        fn other() {\n    let bin = dir.join(\"claude\");\n    Command::new(&bin);\n    \
        let mut sh = Command::new(\"sh\");\n    private_env(&mut sh, &d);\n    \
        sh.env(\"MUX_AGENTS_BIN\", env!(\"CARGO_BIN_EXE_mux-agent\"));\n}\n\
        fn keeper() {\n    let mut k = Command::new(env!(\"CARGO_BIN_EXE_mux-agent\"));\n    k.env_clear();\n}\n\
        fn probe_ok() {\n    let c = Ctx { hc: Box::new(mux_agent::hc::NativeHc) };\n}\n\
        fn env_ok() {\n    mux_agent::spawn::captured_env(&hc, &[\"--version\"], t, &env);\n}\n\
        // Command::new(\"hc\") in a comment\n";
    let (found, seen) = private_env_findings("f.rs", good, &allowed, &fields);
    assert_eq!(found, Vec::<String>::new());
    assert_eq!(
        seen,
        [
            ("keeper".to_string(), allowed[0].2.to_string()),
            ("probe_ok".to_string(), allowed[1].2.to_string())
        ]
    );
    // The exceptions are only that file's: in another file both are findings.
    assert_eq!(
        private_env_findings("g.rs", good, &allowed, &fields)
            .0
            .len(),
        2
    );
}

/// The fields of tests/support that hold the hc binary: `PrivateCore::bin` and `OpenCores::hc`.
const HC_FIELDS: [(&str, &str); 2] = [
    ("tests/support/private_core.rs", "&self.bin"),
    ("tests/support/open_core.rs", "&self.hc"),
];

/// The spawns of mux-agent or hc that do not take `private_env`: (file, function, the statement's start, why).
const PRIVATE_ENV_EXCEPTIONS: [(&str, &str, &str, &str); 15] = [
    (
        "tests/cli.rs",
        "hold_runs_until_its_release_file",
        "let mut child = Command::new(",
        "a test body: the hold entry runs before dispatch and calls no hc",
    ),
    (
        "tests/cli.rs",
        "hold_runs_until_its_release_file",
        "Command::new(env!(",
        "a test body: the hold entry runs before dispatch and calls no hc",
    ),
    (
        "tests/live_core.rs",
        "an_exited_child_still_held_is_not_listed",
        "let mut hold = ",
        "a test body (live): the hold entry runs before dispatch and calls no hc",
    ),
    (
        "tests/live_core.rs",
        "wait_gone_returns_once_a_real_child_left_the_table",
        "let mut hold = ",
        "a test body (live): the hold entry runs before dispatch and calls no hc",
    ),
    (
        "tests/live_goals.rs",
        "with_its_core_stopped_a_keeper_starts_nothing_and_ends_after_the_grace",
        "let mut keeper = ",
        "a test body (live): cleared, then exactly its private core's environment (PrivateCore)",
    ),
    (
        "tests/board.rs",
        "start_in",
        "let mut c = Command::new(env!(",
        "cleared, with HOME under its own folder and only a fake hc on PATH: the board tests measure that environment",
    ),
    (
        "tests/board.rs",
        "start_in",
        "let mut c = Command::new(\"/bin/sh\")",
        "the shell that runs the board: cleared as the board is, HOME under its own folder, only a fake hc on PATH",
    ),
    (
        "tests/live_board.rs",
        "board",
        "let mut command = Command::new(",
        "cleared, then exactly its private core's environment (PrivateCore)",
    ),
    (
        "tests/support/private_core.rs",
        "command",
        "let mut c = Command::new(",
        "PrivateCore::apply clears it and sets the core's own private HOME, XDG_RUNTIME_DIR and HC_SESSION",
    ),
    (
        "tests/support/open_core.rs",
        "run",
        "let mut command = std::process::Command::new(",
        "cleared, then exactly its private environment and the core's own HC_SESSION",
    ),
    (
        "tests/private_env.rs",
        "a_test_run_locks_nothing_under_the_real_lock_root",
        "NativeHc",
        "a context that only takes a lock under a named root: no hc call is made through it",
    ),
    (
        "tests/support/hc_path.rs",
        "resolved",
        "NativeHc",
        "only hc::locate runs through it: a PATH lookup, no hc process",
    ),
    (
        "tests/live_goals.rs",
        "ctx",
        "NativeHc",
        "its environment is exactly the private core's, and only raw socket calls to that core go through it",
    ),
    (
        "tests/shim_ps.rs",
        "powershell_shim_tests_pass_under_every_powershell",
        "Command::new(shell)",
        "shim.ps1 runs only the fake binaries it plants, with MUX_AGENTS_BIN removed: no mux-agent or hc",
    ),
    (
        "tests/support/mod.rs",
        "start",
        "Command::new(&copy).env_remove(\"MUX_IT_DIR\")",
        "the fake client without MUX_IT_DIR exits 2 before it runs anything",
    ),
];

#[test]
fn every_test_spawn_of_mux_agent_or_hc_uses_the_private_env() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("tests"), &mut files);
    let (mut findings, mut seen) = (Vec::new(), Vec::new());
    for path in files {
        let file = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if !spawn_scanned(&file) {
            continue;
        }
        let (found, allowed) = private_env_findings(
            &file,
            &repo_file(&file),
            &PRIVATE_ENV_EXCEPTIONS,
            &HC_FIELDS,
        );
        findings.extend(found);
        seen.extend(allowed.into_iter().map(|(f, s)| (file.clone(), f, s)));
    }
    assert_eq!(findings, Vec::<String>::new());
    for (file, name, statement, _) in PRIVATE_ENV_EXCEPTIONS {
        let count = seen
            .iter()
            .filter(|(f, n, s)| f == file && n == name && s == statement)
            .count();
        assert_eq!(
            count, 1,
            "{file}: fn {name}: the exception {statement:?} is gone or doubled"
        );
    }
}

/// What the release build's lock root runs, in lock.rs source `src`, as findings that name why. `TEST_BUILD` is exactly
/// `cfg!(any(debug_assertions, feature = "test-panic", feature = "live"))`; `root_of`, one function in every build,
/// is exactly `if TEST_BUILD { test_root(ctx) } else { admission_root() }`, so nothing can wrap the release root; the
/// Unix `admission_root` calls `passwd_home()` and `lock_root(`; and no function `admission_root` reaches in this file
/// (its callees, followed to the end) names `env`, `getenv`, `var_os`, `vars_os`, `home_dir` or `TEST_LOCKS`: no
/// variable (HOME, XDG_STATE_HOME, MUX_AGENTS_STATE, MUX_AGENTS_TEST_LOCKS) can split one user's locks.
fn release_lock_root_findings(src: &str) -> Vec<String> {
    let code = mask(src);
    let kept = blanked(src, false);
    let squeeze = |text: &str| text.split_whitespace().collect::<String>();
    let mut found = Vec::new();
    // The marker, exactly.
    const MARKER: &str = "pub const TEST_BUILD: bool = ";
    match kept.find(MARKER) {
        Some(at) => {
            let value = &kept[at + MARKER.len()..];
            let value = squeeze(&value[..value.find(';').unwrap_or(value.len())]);
            if value != r#"cfg!(any(debug_assertions,feature="test-panic",feature="live"))"# {
                found.push(format!("TEST_BUILD is {value}, not the test-build marker"));
            }
        }
        None => found.push("no TEST_BUILD marker".to_string()),
    }
    // Each function: name, attributes (strings kept, no whitespace), body (masked).
    let items: Vec<(String, String, String)> = fn_bodies(&code)
        .into_iter()
        .filter_map(|(name, open, close)| {
            let at = code[..open].rfind(&format!("fn {name}"))?;
            let from = code[..at].rfind([';', '}']).map_or(0, |k| k + 1);
            Some((
                name,
                squeeze(&kept[from..at]),
                code[open..close].to_string(),
            ))
        })
        .collect();
    let named = |name: &str| items.iter().filter(|i| i.0 == name).collect::<Vec<_>>();
    // root_of: one, in every build, exactly the selection.
    let roots = named("root_of");
    if roots.len() != 1 {
        found.push(format!("{} root_of functions, not 1", roots.len()));
    }
    for (_, attributes, body) in &roots {
        if attributes.contains("#[cfg(") {
            found.push("root_of is compiled for some builds only".to_string());
        }
        if squeeze(body) != "{ifTEST_BUILD{test_root(ctx)}else{admission_root()}}" {
            found.push(format!(
                "root_of is not exactly the selection: {}",
                squeeze(body)
            ));
        }
    }
    // The Unix release root: the passwd home's lock root.
    let unix: Vec<_> = named("admission_root")
        .into_iter()
        .filter(|i| i.1.contains("#[cfg(unix)]"))
        .collect();
    if unix.len() != 1 {
        found.push(format!(
            "{} Unix admission_root functions, not 1",
            unix.len()
        ));
    }
    for (_, _, body) in &unix {
        if !body.contains("passwd_home()") || !body.contains("lock_root(") {
            found.push(
                "the Unix admission_root does not take lock_root of passwd_home()".to_string(),
            );
        }
    }
    // Everything admission_root reaches in this file, followed to the end: no variable is read.
    let word = |body: &str, token: &str| {
        let b = body.as_bytes();
        body.match_indices(token).any(|(k, _)| {
            (k == 0 || !ident(b[k - 1])) && b.get(k + token.len()).is_none_or(|&c| !ident(c))
        })
    };
    let calls = |body: &str| -> Vec<String> {
        let b = body.as_bytes();
        items
            .iter()
            .map(|i| i.0.clone())
            .filter(|name| {
                body.match_indices(&format!("{name}("))
                    .any(|(k, _)| k == 0 || !(ident(b[k - 1]) || b[k - 1] == b'.'))
            })
            .collect()
    };
    let mut reached = vec!["admission_root".to_string()];
    let mut n = 0;
    while n < reached.len() {
        for (_, _, body) in named(&reached[n]) {
            for callee in calls(body) {
                if !reached.contains(&callee) {
                    reached.push(callee);
                }
            }
        }
        n += 1;
    }
    for name in &reached {
        for (_, _, body) in named(name) {
            for token in [
                "env",
                "getenv",
                "var_os",
                "vars_os",
                "home_dir",
                "TEST_LOCKS",
            ] {
                if word(body, token) {
                    found.push(format!(
                        "fn {name}, reached by the release root, names `{token}`"
                    ));
                }
            }
        }
    }
    found
}

/// What builds the shipped binary, in Cargo.toml `cargo` and package.sh `package`, as findings: no `[profile.release]`
/// section (or a section below it) sets `debug-assertions`, and every `cargo build` line of package.sh builds
/// `--release` with no feature flag.
fn release_build_findings(cargo: &str, package: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut section = String::new();
    for line in cargo.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.trim().to_string();
            continue;
        }
        let release = section == "profile.release" || section.starts_with("profile.release.");
        let key = line.split('=').next().unwrap_or("").trim();
        if release && matches!(key, "debug-assertions" | "inherits") {
            found.push(format!("[{section}] sets {key}"));
        }
    }
    for line in package.lines().filter(|l| !l.trim_start().starts_with('#')) {
        if !line.contains("cargo build") {
            continue;
        }
        if !line.contains("--release") {
            found.push(format!(
                "package.sh builds without --release: {}",
                line.trim()
            ));
        }
        if ["--features", "--all-features", " -F "]
            .iter()
            .any(|f| line.contains(f))
        {
            found.push(format!("package.sh builds with a feature: {}", line.trim()));
        }
    }
    found
}

#[test]
fn the_release_lock_root_pin_refuses_a_root_that_reads_the_environment() {
    let good = "pub const TEST_BUILD: bool = cfg!(any(\n    debug_assertions,\n    feature = \"test-panic\",\n    feature = \"live\"\n));\n\
        pub fn root_of(ctx: &Ctx) -> Res<PathBuf> {\n    if TEST_BUILD {\n        test_root(ctx)\n    } else {\n        admission_root()\n    }\n}\n\
        pub fn test_root(ctx: &Ctx) -> Res<PathBuf> {\n    ctx.env.get(TEST_LOCKS)\n}\n\
        #[cfg(unix)]\npub(crate) fn admission_root() -> Res<PathBuf> {\n    lock_root(&Real, &passwd_home()?)\n}\n\
        #[cfg(windows)]\npub(crate) fn admission_root() -> Res<PathBuf> {\n    known()\n}\n\
        fn known() -> Res<PathBuf> {\n    shell_folder()\n}\n\
        fn passwd_home() -> Res<PathBuf> {\n    getpwuid_r()\n}\n\
        pub(crate) fn lock_root(steps: &dyn Steps, home: &Path) -> Res<PathBuf> {\n    owned_dir(steps, home)\n}\n\
        fn owned_dir(steps: &dyn Steps, path: &Path) -> Res<bool> {\n    // HOME is never read here\n    Ok(true)\n}\n";
    assert_eq!(release_lock_root_findings(good), Vec::<String>::new());
    for (from, to) in [
        // The reviewer's mutation: the release root wrapped in a helper that reads MUX_AGENTS_TEST_LOCKS.
        (
            "        admission_root()\n",
            "        rooted(admission_root())\n",
        ),
        // root_of reads a variable itself.
        (
            "        admission_root()\n",
            "        std::env::var_os(\"HOME\").map(PathBuf::from).ok_or(admission_root())\n",
        ),
        // A callee of the release root reads a variable, two calls down.
        (
            "    shell_folder()\n",
            "    std::env::var_os(\"LOCALAPPDATA\")\n",
        ),
        (
            "    Ok(true)\n",
            "    Ok(getenv(\"XDG_STATE_HOME\").is_some())\n",
        ),
        ("    getpwuid_r()\n", "    std::env::home_dir()\n"),
        // The Unix release root takes another home.
        ("&passwd_home()?", "&home_of()?"),
        // The marker misses debug assertions: a featureless test build would take the release root.
        ("    debug_assertions,\n", ""),
    ] {
        let bad = good.replacen(from, to, 1);
        assert_ne!(bad, good, "{from:?}");
        assert!(!release_lock_root_findings(&bad).is_empty(), "{to:?}");
    }
    // The shipped build: release profile and package.sh.
    let cargo = "[package]\nname = \"mux-agent\"\n\n[profile.release]\nlto = true\n";
    let package = "    cargo build --release --locked || die x\n    cargo build --release --locked --target \"$triple\" || die y\n";
    assert_eq!(release_build_findings(cargo, package), Vec::<String>::new());
    for (cargo, package) in [
        (
            format!("{cargo}debug-assertions = true\n"),
            package.to_string(),
        ),
        (
            format!("{cargo}[profile.release.package.mux-agent]\ndebug-assertions = true\n"),
            package.to_string(),
        ),
        (
            cargo.to_string(),
            package.replace("--locked ||", "--locked --features live ||"),
        ),
        (
            cargo.to_string(),
            package.replace("--release --locked --target", "--locked --target"),
        ),
        (
            cargo.to_string(),
            format!("{package}    cargo build --all-features\n"),
        ),
    ] {
        assert!(
            !release_build_findings(&cargo, &package).is_empty(),
            "{cargo}{package}"
        );
    }
}

#[test]
fn the_release_lock_root_reads_no_variable() {
    let src = repo_file("src/state/lock.rs");
    assert_eq!(release_lock_root_findings(&src), Vec::<String>::new());
    assert_eq!(
        release_build_findings(
            &repo_file("Cargo.toml"),
            &repo_file("scripts/release/package.sh")
        ),
        Vec::<String>::new()
    );
}

/// The one function in tests/ that may name the account's real lock root: the pin that only READS it, to see that a
/// test run's lock never appears there.
const REAL_LOCK_ROOT_READER: (&str, &str) = ("tests/private_env.rs", "real_lock_root");

/// The one test that may call `REAL_LOCK_ROOT_READER`, and only to read: it checks that a test lock never appears there.
const REAL_LOCK_ROOT_USER: (&str, &str) = (
    "tests/private_env.rs",
    "a_test_run_locks_nothing_under_the_real_lock_root",
);

/// What writes or removes a file or folder: none may take the real lock root.
const FS_WRITES: [&str; 12] = [
    "remove_file",
    "remove_dir",
    "create_dir",
    "File::create",
    "OpenOptions",
    "rename",
    "set_permissions",
    "hard_link",
    "symlink",
    "fs::write",
    "fs::copy",
    "DirBuilder",
];

/// In Rust `src` (file `file`), as `file: fn <name>: <what>`: each function but `REAL_LOCK_ROOT_READER` that calls
/// `getpwuid` (either form) or `home_dir(`, or names the real lock root (`mux-agents/locks`, or the literals
/// `"mux-agents"` and `"locks"` both, as separate joins build it); each call of the reader outside
/// `REAL_LOCK_ROOT_USER`; and each statement of that user that names the reader's path (or a `let` bound to it) and
/// writes (`FS_WRITES`). Comments are not code.
fn real_lock_root_findings(file: &str, src: &str) -> Vec<String> {
    let code = mask(src);
    let kept = blanked(src, false);
    let reader = REAL_LOCK_ROOT_READER.1;
    let call = format!("{reader}(");
    let word = |text: &str, token: &str| {
        text.match_indices(token).any(|(k, _)| {
            let b = text.as_bytes();
            (k == 0 || !ident(b[k - 1])) && b.get(k + token.len()).is_none_or(|&c| !ident(c))
        })
    };
    let mut found = Vec::new();
    for (name, open, close) in fn_bodies(&code) {
        if (file, name.as_str()) == REAL_LOCK_ROOT_READER {
            continue;
        }
        let (body, text) = (&code[open..close], &kept[open..close]);
        if body.contains("getpwuid") {
            found.push(format!("{file}: fn {name}: calls getpwuid"));
        }
        if text.contains("mux-agents/locks")
            || (text.contains("\"mux-agents\"") && text.contains("\"locks\""))
        {
            found.push(format!("{file}: fn {name}: names the real lock root"));
        }
        if body.contains("home_dir(") {
            found.push(format!("{file}: fn {name}: asks the account's home"));
        }
        if !body.contains(&call) {
            continue;
        }
        if (file, name.as_str()) != REAL_LOCK_ROOT_USER {
            found.push(format!(
                "{file}: fn {name}: calls {reader} outside its one read-only test"
            ));
            continue;
        }
        // The names bound to the reader's path, the call itself, and every name bound from one of them, followed to
        // a fixed point: a path derived in a later statement (`let target = lock(&real, &key);`) is the real root's too.
        let mut tainted = vec![call.clone()];
        let names = |statement: &str, tainted: &[String]| {
            tainted.iter().any(|t| {
                if t.ends_with('(') {
                    statement.contains(t.as_str())
                } else {
                    word(statement, t)
                }
            })
        };
        loop {
            let before = tainted.len();
            for statement in body.split([';', '{', '}']) {
                let statement = statement.trim();
                let Some(rest) = statement.strip_prefix("let ") else {
                    continue;
                };
                let rest = rest.trim_start();
                let bound: String = rest
                    .strip_prefix("mut ")
                    .unwrap_or(rest)
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                let value = statement.split_once('=').map_or("", |(_, v)| v);
                if !bound.is_empty() && !tainted.contains(&bound) && names(value, &tainted) {
                    tainted.push(bound);
                }
            }
            if tainted.len() == before {
                break;
            }
        }
        for statement in body.split(';') {
            let names_root = tainted.iter().any(|t| {
                if t.ends_with('(') {
                    statement.contains(t.as_str())
                } else {
                    word(statement, t)
                }
            });
            if names_root && FS_WRITES.iter().any(|w| statement.contains(w)) {
                found.push(format!(
                    "{file}: fn {name}: writes through the real lock root: {}",
                    statement.split_whitespace().collect::<Vec<_>>().join(" ")
                ));
            }
        }
    }
    found
}

#[test]
fn no_test_names_the_real_lock_root_but_its_one_reader() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("tests"), &mut files);
    let (mut findings, mut reader) = (Vec::new(), 0);
    for path in files {
        let file = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        // This file's own samples are planted on purpose.
        if file == "tests/repo.rs" {
            continue;
        }
        let src = repo_file(&file);
        if file == REAL_LOCK_ROOT_READER.0 {
            reader += fn_bodies(&mask(&src))
                .iter()
                .filter(|f| f.0 == REAL_LOCK_ROOT_READER.1)
                .count();
        }
        findings.extend(real_lock_root_findings(&file, &src));
    }
    assert_eq!(findings, Vec::<String>::new());
    assert_eq!(
        reader, 1,
        "the one reader {REAL_LOCK_ROOT_READER:?} is gone or doubled"
    );
    // The finder sees both forms, in code only.
    let sample = "fn a() {\n    libc::getpwuid_r(uid);\n}\nfn b() {\n    home.join(\".local/state/mux-agents/locks\")\n}\n\
        fn d() {\n    std::env::home_dir()\n}\nfn e() {\n    dir.join(\"home/.local/state/mux-agents\")\n}\n\
        fn c() {\n    // getpwuid and .local/state/mux-agents/locks in a comment\n}\n";
    assert_eq!(real_lock_root_findings("tests/x.rs", sample).len(), 3);
}

/// Each line of sh `text` (file `file`) that runs the entry shim or a packaged binary with a verb (`.../mux-agent" <verb>`
/// or `mux-agent.cmd <verb>`) without `private_run`, the scripts' runner that gives it a private HOME, XDG_RUNTIME_DIR
/// and HC_SESSION and no HC_* or multiplexer variable in any case. A line planting a fake (`sc_fake`) runs nothing;
/// comments are not code.
fn sh_launch_findings(file: &str, text: &str) -> Vec<String> {
    // A word that runs mux-agent: the entry shim (quoted or not), the cmd shim, a packaged binary, or `"$bin"`; it runs
    // when a lowercase verb follows it.
    let runner = |word: &str| {
        let word = word.trim_matches('"');
        word.ends_with("scripts/mux-agent")
            || word.ends_with("mux-agent.cmd")
            || word.ends_with("/mux-agent.exe")
            || word.ends_with("/mux-agent$exe")
            || word == "$bin"
    };
    let runs = |line: &str| {
        let words: Vec<&str> = line.split_whitespace().collect();
        words
            .windows(2)
            .any(|w| runner(w[0]) && w[1].chars().next().is_some_and(|c| c.is_ascii_lowercase()))
    };
    text.lines()
        .enumerate()
        .filter(|(_, line)| {
            let code = line.trim_start();
            !code.starts_with('#')
                && code
                    .split(';')
                    .any(|part| !part.trim_start().starts_with("sc_fake ") && runs(part))
        })
        .filter(|(_, line)| !line.contains("private_run "))
        .filter(|(_, line)| {
            !SH_LAUNCH_EXCEPTIONS
                .iter()
                .any(|e| e.0 == file && line.contains(e.1))
        })
        .map(|(n, line)| format!("{file}:{}: {}", n + 1, line.trim()))
        .collect()
}

/// Script lines that name a runner and a verb but run nothing, each with why: (file, a text of the line, why).
const SH_LAUNCH_EXCEPTIONS: [(&str, &str, &str); 1] = [(
    "tests/shim.sh",
    "assert e[\"bash\"].startswith((\"sh scripts/mux-agent report \"",
    "a python assertion on hooks.json's command text: nothing runs",
)];

#[test]
fn every_script_run_of_the_shim_takes_the_private_env() {
    let bad = "out=$(sh \"$3/scripts/mux-agent\" list 2>&1)\n\
        out=$(cd \"$root/scripts\" && cmd.exe //d //c mux-agent.cmd list 2>&1)\n";
    assert_eq!(sh_launch_findings("x.sh", bad).len(), 2);
    // The reviewer's planted spellings: an unquoted shim path, and a packaged binary run by its own name.
    for planted in [
        "out=$(sh scripts/mux-agent list 2>&1)\n",
        "\"$bin\" version >/dev/null\n",
        "\"$root/scripts/bin/$os-$arch/mux-agent.exe\" list\n",
    ] {
        assert_eq!(sh_launch_findings("x.sh", planted).len(), 1, "{planted:?}");
    }
    // A script that runs through private_run takes the one shared rule: it sources tests/support/private-env.sh and
    // never defines a private_run of its own.
    let sourced = ". \"$repo/tests/support/private-env.sh\"\nout=$(private_run \"$tmp/p\" sh scripts/mux-agent list)\n";
    assert_eq!(sh_rule_findings("x.sh", sourced), Vec::<String>::new());
    let own = "private_run() {\n  exec \"$@\"\n}\nout=$(private_run \"$tmp/p\" sh scripts/mux-agent list)\n";
    assert_eq!(sh_rule_findings("x.sh", own).len(), 2);
    let good = "out=$(private_run \"$tmp/p\" sh \"$3/scripts/mux-agent\" list 2>&1)\n\
        # \"$root/scripts/mux-agent\" list in a comment\n\
        sc_fake \"$sc_root/scripts/mux-agent\" entry\n\
        sc_reset; sc_fake \"$tmp/sc path/mux-agent\" on-path; sc_run \"$s\"\n";
    assert_eq!(sh_launch_findings("x.sh", good), Vec::<String>::new());
    let mut found = Vec::new();
    for file in sh_scripts().iter().filter(|f| f.starts_with("tests/")) {
        found.extend(sh_launch_findings(file, &repo_file(file)));
        found.extend(sh_rule_findings(file, &repo_file(file)));
    }
    assert_eq!(found, Vec::<String>::new());
}

/// Each way sh `text` (file `file`) leaves the one private-env rule: it defines a `private_run` of its own, or calls
/// private_run without sourcing tests/support/private-env.sh.
fn sh_rule_findings(file: &str, text: &str) -> Vec<String> {
    let code: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect();
    let mut found = Vec::new();
    // The one file that defines the rule and its runner.
    if file == "tests/support/private-env.sh" {
        return found;
    }
    if code
        .iter()
        .any(|l| l.trim_start().starts_with("private_run()"))
    {
        found.push(format!("{file}: defines a private_run of its own"));
    }
    let calls = code.iter().any(|l| l.contains("private_run "));
    let sources = code
        .iter()
        .any(|l| l.trim_start().starts_with(". ") && l.contains("tests/support/private-env.sh"));
    if calls && !sources {
        found.push(format!(
            "{file}: runs private_run without sourcing tests/support/private-env.sh"
        ));
    }
    found
}

#[test]
fn the_real_lock_root_pin_sees_a_write_through_the_reader_and_a_split_path() {
    const READER: &str =
        "fn real_lock_root() -> PathBuf {\n    home.join(\".local/state/mux-agents/locks\")\n}\n";
    let user = |body: &str| {
        format!("{READER}fn a_test_run_locks_nothing_under_the_real_lock_root() {{\n{body}}}\n")
    };
    let file = REAL_LOCK_ROOT_READER.0;
    // The one user, reading only: no finding.
    let read =
        user("    let real = real_lock_root();\n    assert!(!lock(&real, &key).exists());\n");
    assert_eq!(real_lock_root_findings(file, &read), Vec::<String>::new());
    for bad in [
        // The reviewer's two-statement deletion: a path derived from the real root, then removed.
        user("    let real = real_lock_root();\n    let target = lock(&real, &key);\n    std::fs::remove_file(target).unwrap();\n"),
        // Derived twice over.
        user("    let real = real_lock_root();\n    let dir = real.clone();\n    let target = dir.join(\"x.lock\");\n    std::fs::write(&target, \"\").unwrap();\n"),
        // The one user writes or deletes through the real root.
        user("    let real = real_lock_root();\n    std::fs::remove_file(lock(&real, &key)).unwrap();\n"),
        user("    let real = real_lock_root();\n    std::fs::create_dir_all(&real).unwrap();\n"),
        // The reader called from any other test.
        format!("{READER}fn other() {{\n    let real = real_lock_root();\n    assert!(!real.exists());\n}}\n"),
        // The real root built from separate joins, anywhere.
        "fn f() {\n    home.join(\".local\").join(\"state\").join(\"mux-agents\").join(\"locks\")\n}\n".to_string(),
        "fn f() {\n    let base = home.join(\".local/state\");\n    base.join(\"mux-agents\").join(\"locks\")\n}\n"
            .to_string(),
    ] {
        let found = real_lock_root_findings(file, &bad);
        assert_eq!(found.len(), 1, "{bad:?}: {found:?}");
    }
    // A fixture's own mux-agents state folder, with no locks, is no real root.
    let fixture =
        "fn f() {\n    dir.join(\"core-state\").join(\"mux-agents\").join(\"state\")\n}\n";
    assert_eq!(real_lock_root_findings(file, fixture), Vec::<String>::new());
}

/// In Rust `src` (file `file`): each call in its `#[cfg(test)]` code that resolves the account's real lock root
/// (`admission_root(`, or `lock_root(`/`with_lock_under(` given `passwd_home(`), as `file:line: text`, unless `allowed`
/// names the file and a text on that line. A unit test locks and walks only a fixture's home.
fn real_root_unit_findings(file: &str, src: &str, allowed: &[(&str, &str, &str)]) -> Vec<String> {
    let code = mask(src);
    let kept = blanked(src, false);
    let spans = test_spans(code.as_bytes());
    let mut found = Vec::new();
    for (n, line) in kept.lines().enumerate() {
        let at = kept.lines().take(n).map(|l| l.len() + 1).sum::<usize>();
        if !spans.iter().any(|&(a, b)| a <= at && at < b) {
            continue;
        }
        let squeezed: String = line.split_whitespace().collect();
        let walks = squeezed.contains("admission_root(")
            || ((squeezed.contains("lock_root(") || squeezed.contains("with_lock_under("))
                && squeezed.contains("passwd_home("));
        if walks && !allowed.iter().any(|a| a.0 == file && line.contains(a.1)) {
            found.push(format!("{file}:{}: {}", n + 1, line.trim()));
        }
    }
    found
}

/// Unit tests that may resolve the real root, each with why: none of them walks or writes it.
const REAL_ROOT_UNIT_EXCEPTIONS: [(&str, &str, &str); 1] = [(
    "src/state/lock.rs",
    "admission_root().unwrap(),",
    "Windows only: compares the known LocalAppData path with LOCALAPPDATA, no file is opened",
)];

#[test]
fn no_unit_test_walks_the_real_lock_root() {
    let planted = "fn real() {}\n#[cfg(test)]\nmod tests {\n    fn a() {\n        lock_root(&Real, &passwd_home().unwrap());\n    }\n\
        fn b() {\n        let r = admission_root();\n    }\n    fn c() {\n        with_lock_under(&ctx, &home, \"k\", f);\n    }\n}\n\
        fn outside() {\n    lock_root(&Real, &passwd_home()?)\n}\n";
    assert_eq!(real_root_unit_findings("x.rs", planted, &[]).len(), 2);
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    let mut found = Vec::new();
    for path in files {
        let file = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        found.extend(real_root_unit_findings(
            &file,
            &repo_file(&file),
            &REAL_ROOT_UNIT_EXCEPTIONS,
        ));
    }
    assert_eq!(found, Vec::<String>::new());
}

/// package.sh's `check_build` on `file`: whether it accepts it (sourced with MUX_PACKAGE_LIB=1; it only reads bytes).
#[cfg(unix)]
fn check_build(file: &Path) -> bool {
    let package = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/release/package.sh");
    std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("MUX_PACKAGE_LIB=1 . \"$1\" && check_build \"$2\"")
        .arg("sh")
        .arg(&package)
        .arg(file)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

// package.sh refuses a binary unless it carries the release build marker: built --release, no debug assertions, no
// test feature. The binary these tests run is a debug test build, so it is refused; planted files decide the rest.
#[cfg(unix)]
#[test]
fn package_refuses_a_binary_not_built_for_release() {
    assert!(
        !check_build(Path::new(env!("CARGO_BIN_EXE_mux-agent"))),
        "a debug test build was accepted"
    );
    let dir = std::env::temp_dir().join(mux_agent::util::fixture_name("mxr-"));
    std::fs::create_dir(&dir).unwrap();
    let plant = |name: &str, body: &[u8]| {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        p
    };
    let release = plant(
        "release",
        b"\x7fELF..MUXAGENT-BUILD:debug=0;live=0;test-panic=0;..",
    );
    let debug = plant(
        "debug",
        b"\x7fELF..MUXAGENT-BUILD:debug=1;live=0;test-panic=0;..",
    );
    let live = plant(
        "live",
        b"\x7fELF..MUXAGENT-BUILD:debug=0;live=1;test-panic=0;..",
    );
    let none = plant("none", b"\x7fELF..no marker..");
    let got = [release, debug, live, none].map(|p| check_build(&p));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(got, [true, false, false, false]);
}

/// In release workflow `text`: each place a shipped binary must be checked for the release build marker that is not.
/// The build job checks its package right after packaging it, and publish checks every binary before assembling them.
fn release_check_findings(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let chmod = text.find("chmod 0755 scripts/bin").unwrap_or(text.len());
    match text.find("package.sh --target") {
        Some(at) if text[at..chmod.max(at)].contains("check_build") => {}
        Some(_) => found.push(
            "the build job does not check its package for the release build marker".to_string(),
        ),
        None => found.push("no build job packages a target".to_string()),
    }
    match text[chmod.min(text.len())..].find("--assemble scripts/bin") {
        Some(end) if text[chmod..chmod + end].contains("check_build") => {}
        Some(_) => found.push(
            "publish assembles the binaries before checking each for the release build marker"
                .to_string(),
        ),
        None => found.push("publish does not assemble scripts/bin after its chmod".to_string()),
    }
    found
}

#[test]
fn every_shipped_binary_is_checked_for_the_release_build_marker() {
    let build = "      - name: Package\n        run: sh scripts/release/package.sh --target \"$TARGET\" --out package\n\
        \x20     - name: Release build marker\n        run: MUX_PACKAGE_LIB=1 . scripts/release/package.sh && check_build package/$OS-$ARCH/mux-agent*\n";
    let publish = "          chmod 0755 scripts/bin/*/mux-agent*\n          for f in scripts/bin/*/mux-agent*; do (MUX_PACKAGE_LIB=1 . scripts/release/package.sh && check_build \"$f\") || exit 1; done\n          sh scripts/release/package.sh --assemble scripts/bin\n";
    assert_eq!(
        release_check_findings(&format!("{build}{publish}")),
        Vec::<String>::new()
    );
    // Planted: no check after packaging, and none before assembling.
    let unchecked_build = "      - name: Package\n        run: sh scripts/release/package.sh --target \"$TARGET\" --out package\n";
    let unchecked_publish = "          chmod 0755 scripts/bin/*/mux-agent*\n          sh scripts/release/package.sh --assemble scripts/bin\n";
    assert_eq!(
        release_check_findings(&format!("{unchecked_build}{publish}")).len(),
        1
    );
    assert_eq!(
        release_check_findings(&format!("{build}{unchecked_publish}")).len(),
        1
    );
    assert_eq!(
        release_check_findings(&repo_file(".github/workflows/release.yml")),
        Vec::<String>::new()
    );
}

/// Each line of workflow `text` (file `file`) that runs the cmd shim or a hook command (`mux-agent.cmd`, `"$hook"`)
/// without `private_run`, the one private-env rule's runner (tests/support/private-env.sh).
fn workflow_launch_findings(file: &str, text: &str) -> Vec<String> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with('#'))
        .filter(|(_, line)| line.contains("mux-agent.cmd") || line.contains("\"$hook\""))
        .filter(|(_, line)| line.contains("cmd //d //c") || line.contains("cmd.exe"))
        .filter(|(_, line)| !line.contains("private_run "))
        .map(|(n, line)| format!("{file}:{}: {}", n + 1, line.trim()))
        .collect()
}

#[test]
fn every_workflow_smoke_launch_takes_the_private_env() {
    // Planted: the two Windows smoke launches as they were, with only TMUX, RMUX and TMUX_PANE unset.
    let planted = "          unset TMUX RMUX TMUX_PANE MUX_AGENTS_BIN\n\
        \x20         out=$(cmd //d //c 'scripts\\mux-agent.cmd' list 2>&1) || rc=$?\n\
        \x20           out=$(cmd //d //c \"$hook\" < /dev/null 2>&1) || rc=$?\n";
    assert_eq!(workflow_launch_findings("ci.yml", planted).len(), 2);
    let routed = "          . tests/support/private-env.sh\n\
        \x20         out=$(private_run \"$RUNNER_TEMP/p\" sh -c 'cd \"$1\" && exec cmd //d //c \"$2\"' sh \"$PWD\" 'scripts\\mux-agent.cmd list' 2>&1) || rc=$?\n\
        \x20     # comment naming mux-agent.cmd\n";
    assert_eq!(
        workflow_launch_findings("ci.yml", routed),
        Vec::<String>::new()
    );
    let mut found = Vec::new();
    for (file, text) in workflows() {
        found.extend(workflow_launch_findings(&file, &text));
    }
    assert_eq!(found, Vec::<String>::new());
}
