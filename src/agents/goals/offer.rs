//! The native goal data boundary. An offer ID is a lookup key, never proof of a receiver.

use crate::agents::{gens::plain_key as offer_id, session_report::read_stdin, usage};
use crate::cli::Request;
use crate::ctx::Ctx;
use crate::error::{Res, refuse};
use serde_json::{Map, Value};

fn name(token: &str) -> bool {
    crate::checks::resolve_name(Some(token), crate::parse::Client::Claude, "", &[]).is_ok()
}

/// The shared parser has already canonicalized flag names and rejected repeats.
pub(crate) fn valid(r: &Request) -> bool {
    match (
        r.positional.as_slice(),
        r.values.as_slice(),
        r.switches.as_slice(),
    ) {
        ([target], values, switches) => {
            name(target)
                && values.iter().all(|(flag, value)| match *flag {
                    "Id" => offer_id(value),
                    "TextFile" => !value.is_empty() && value != "--",
                    _ => false,
                })
                && matches!(
                    (switches, r.value("TextFile")),
                    (["Stdin"], None) | ([], Some(_))
                )
        }
        ([], [("Offer", id)], []) => offer_id(id),
        ([], [("Clear", target)], []) => crate::agents::agent_id(target) || name(target),
        ([], [], ["Capability", "Stdin"] | ["Stdin", "Capability"]) => true,
        ([], [("Reserve" | "Begin" | "Evidence", id)], ["Stdin"]) => offer_id(id),
        _ => false,
    }
}

fn condition(input: &str) -> Res<&str> {
    let line = super::goal_line(input).map_err(|_| usage("goal"))?;
    let outer_space = |c: char| c.is_whitespace() || c == '\u{feff}';
    if line.starts_with('@')
        || line.starts_with(outer_space)
        || line.ends_with(outer_space)
        || ["clear", "stop", "off", "reset", "none", "cancel"]
            .iter()
            .any(|word| line.eq_ignore_ascii_case(word))
    {
        return Err(usage("goal"));
    }
    Ok(line)
}

pub(crate) fn run(ctx: &Ctx, r: &Request) -> Res<Map<String, Value>> {
    if !r.positional.is_empty() {
        let input = match r.value("TextFile") {
            Some(path) => {
                // read_text consumes one optional file BOM. Leave room for it and CRLF;
                // goal_line checks the payload's actual byte count independently.
                crate::state::fs::read_regular_text(
                    &ctx.cwd.join(path),
                    super::GOAL_BYTES as u64 + 3 + 2,
                )
                .map_err(|_| usage("goal"))?
            }
            None => String::from_utf8(read_stdin().ok_or_else(|| usage("goal"))?)
                .map_err(|_| usage("goal"))?,
        };
        condition(&input)?;
    } else if r.switch("Stdin") {
        let bytes = read_stdin().ok_or_else(|| usage("goal"))?;
        serde_json::from_slice::<Map<String, Value>>(&bytes).map_err(|_| usage("goal"))?;
    }
    // Syntax (including an adapter's JSON object) attests nothing. No receiver or writer is connected.
    refuse(
        2,
        "unsupported",
        "This build does not support native goal offers; no goal was changed.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{fixture::World, session_report::hooks};

    fn check(w: &World, args: &[&str]) -> String {
        let before = crate::testing::tree(&w.ctx.state_root);
        let tokens = args.iter().map(|t| t.to_string()).collect::<Vec<_>>();
        let (code, out) = crate::cli::run(&tokens, || Ok(&w.ctx));
        let reply: Value = serde_json::from_str(&out).unwrap();
        assert_eq!((code, &reply["ok"]), (2, &Value::Bool(false)), "{out}");
        assert!(w.fakes.mux_calls().is_empty() && w.fakes.hc_calls().is_empty());
        assert_eq!(crate::testing::tree(&w.ctx.state_root), before, "{args:?}");
        reply["check"].as_str().unwrap().into()
    }

    #[test]
    fn every_unsupported_goal_leaves_state_and_native_servers_untouched() {
        let w = World::human("");
        let id = "0123456789abcdef";
        let file = w.ctx.cwd.join("condition");
        std::fs::write(&file, "off duty").unwrap();
        for existing in [false, true] {
            if existing {
                std::fs::create_dir(&w.ctx.state_root).unwrap();
                std::fs::write(w.ctx.state_root.join("marker"), b"preserve these bytes").unwrap();
            }
            for args in [
                &["goal", "alice", "-Stdin"][..],
                &["goal", "alice", "-Id", id, "-Stdin"],
                &["goal", "alice", "-TextFile", "condition"],
                &["goal", "alice", "-TextFile", "condition", "-Id", id],
                &["goal", "-Offer", id],
                &["goal", "-Clear", "alice"],
                &["goal", "-Clear", "0123456789ab"],
                &["goal", "-Capability", "-Stdin"],
                &["goal", "-Reserve", id, "-Stdin"],
                &["goal", "-Begin", id, "-Stdin"],
                &["goal", "-Evidence", id, "-Stdin"],
            ] {
                // A JSON object is also valid literal condition text for the named pipe forms.
                hooks::stdin(Some(br#"{"verified":true}"#));
                assert_eq!(
                    check(&w, args),
                    "unsupported",
                    "{args:?}, existing={existing}"
                );
            }
        }
        hooks::stdin(None);
    }

    #[test]
    fn condition_file_uses_invocation_cwd_and_removes_only_a_transport_bom() {
        let w = World::human("");
        let file = w.ctx.cwd.join("-Text");
        let args = ["goal", "alice", "-TextFile", "-Text"];
        assert_eq!(check(&w, &args), "usage", "missing file");
        for bad in [
            &b"\xed\xbf\xbf"[..],
            b"x\xff",
            b"x\n\n",
            b"\xef\xbb\xbf\xef\xbb\xbfx",
            b"x\xef\xbb\xbf",
            "off\r\n".as_bytes(),
            &vec![b'x'; 2001],
        ] {
            std::fs::write(&file, bad).unwrap();
            assert_eq!(check(&w, &args), "usage", "{:?}", &bad[..bad.len().min(12)]);
        }
        let body = format!("\u{feff}{}\r\n", "é".repeat(1000));
        std::fs::write(&file, &body).unwrap();
        assert_eq!(check(&w, &args), "unsupported");
        assert_eq!(
            check(&w, &["goal", "alice", "-TextFile", file.to_str().unwrap()]),
            "unsupported"
        );
        assert_eq!(std::fs::read_to_string(file).unwrap(), body);
    }

    #[test]
    fn terminal_stdin_is_not_goal_input() {
        let w = World::human("");
        hooks::stdin(None);
        assert_eq!(check(&w, &["goal", "alice", "-Stdin"]), "usage");
    }
}
