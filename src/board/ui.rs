//! What the board draws and what a key does (spec A decisions 5–7, "Keys and screen"), with no terminal: the run loop
//! hands these a snapshot of the feed and writes what they return.

use crate::board::feed::Shared;
use crate::board::model::{State, Terminal};
use crate::paint::{self, Color, Style};
use crate::sidebar::keys::{Event, Keymap};

/// What the person can do to a row (decision 7). Slice 1 allows looking only: the view itself, taking over the
/// terminal, and watching it. Nothing writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    View,
    Attach,
    Observe,
}

/// The one policy table: whether `action` may run on `row` now. Attaching needs a row and a live feed: while the feed
/// is down the rows may be stale, so nothing is attached from them.
pub fn allowed(action: Action, row: Option<&Terminal>, connected: bool) -> bool {
    match action {
        Action::View => true,
        Action::Attach | Action::Observe => connected && row.is_some(),
    }
}

/// The terminal's size in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub width: usize,
    pub height: usize,
}

/// How to draw: SGR color, ASCII glyphs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Look {
    pub color: bool,
    pub ascii: bool,
}

/// The selected row, by address, so it stays on its terminal as the rows reorder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cursor {
    pub address: Option<String>,
    // Where it was, for when its row goes.
    at: usize,
}

/// What a key asks the run loop to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    None,
    Attach { address: String, observe: bool },
    Refused(&'static str),
    Help,
    Quit,
}

impl Cursor {
    /// On `address`, when it is listed.
    pub fn at(address: Option<String>) -> Cursor {
        Cursor { address, at: 0 }
    }

    /// Keeps the selection on a listed row: its own, else the one now where it was, else none.
    pub fn fix(&mut self, rows: &[(State, &Terminal)]) {
        if let Some(at) = self.index(rows) {
            self.at = at;
        } else if rows.is_empty() {
            // Nothing listed yet (a board waiting for its first snapshot): the selection it was given is kept.
        } else {
            self.select(rows, self.at.min(rows.len() - 1));
        }
    }

    pub fn index(&self, rows: &[(State, &Terminal)]) -> Option<usize> {
        let address = self.address.as_deref()?;
        rows.iter().position(|(_, t)| t.address == address)
    }

    fn select(&mut self, rows: &[(State, &Terminal)], at: usize) {
        if let Some((_, t)) = rows.get(at) {
            self.address = Some(t.address.clone());
            self.at = at;
        }
    }
}

/// One key: the cursor moves, or a command for the run loop.
pub fn on_key(
    event: Event,
    cursor: &mut Cursor,
    rows: &[(State, &Terminal)],
    connected: bool,
) -> Cmd {
    // The row the person chose went (it finished between the frame they saw and the key): never take over the one
    // that slid into its place.
    let gone = cursor.address.is_some() && cursor.index(rows).is_none();
    cursor.fix(rows);
    if gone && matches!(event, Event::Enter | Event::Peek) {
        return Cmd::Refused("that agent is gone");
    }
    let at = cursor.index(rows);
    let last = rows.len().saturating_sub(1);
    match event {
        Event::Up => cursor.select(rows, at.map_or(0, |a| a.saturating_sub(1))),
        Event::Down => cursor.select(rows, at.map_or(0, |a| (a + 1).min(last))),
        Event::First => cursor.select(rows, 0),
        Event::Last => cursor.select(rows, last),
        Event::Next | Event::Prev => {
            let needing: Vec<usize> = (0..rows.len())
                .filter(|&i| rows[i].0 == State::NeedsYou)
                .collect();
            let here = at.unwrap_or(0);
            let pick = if event == Event::Next {
                needing.iter().find(|&&i| i > here).or(needing.first())
            } else {
                needing.iter().rev().find(|&&i| i < here).or(needing.last())
            };
            if let Some(&i) = pick {
                cursor.select(rows, i);
            }
        }
        Event::Enter | Event::Peek => {
            let observe = event == Event::Peek;
            let action = if observe {
                Action::Observe
            } else {
                Action::Attach
            };
            let row = at.map(|a| rows[a].1);
            if !allowed(action, row, connected) {
                return Cmd::Refused(if row.is_none() {
                    "no agent selected"
                } else {
                    "the feed is down: wait until it is back"
                });
            }
            return Cmd::Attach {
                address: row.expect("allowed only with a row").address.clone(),
                observe,
            };
        }
        Event::Help => return Cmd::Help,
        Event::Close | Event::Esc | Event::Interrupt => return Cmd::Quit,
        _ => {}
    }
    Cmd::None
}

const NEEDS: Style = Style {
    bold: true,
    dim: false,
    reverse: false,
    color: Some(Color::Red),
    bg: None,
};
const DONE: Style = Style {
    bold: false,
    dim: false,
    reverse: false,
    color: Some(Color::Green),
    bg: None,
};
const WORKING: Style = Style {
    bold: false,
    dim: false,
    reverse: false,
    color: Some(Color::Yellow),
    bg: None,
};
const PLAIN: Style = Style {
    bold: false,
    dim: false,
    reverse: false,
    color: None,
    bg: None,
};
const DIM: Style = Style { dim: true, ..PLAIN };
const SELECTED: Style = Style {
    reverse: true,
    ..PLAIN
};

fn state_style(state: State) -> Style {
    match state {
        State::NeedsYou => NEEDS,
        State::Done => DONE,
        State::Working => WORKING,
        State::Idle => DIM,
    }
}

fn glyph(state: State, ascii: bool) -> &'static str {
    match (state, ascii) {
        (State::NeedsYou, _) => "!",
        (State::Done, false) => "\u{2713}",
        (State::Done, true) => "v",
        (State::Working, false) => "\u{25cf}",
        (State::Working, true) => "*",
        (State::Idle, false) => "\u{b7}",
        (State::Idle, true) => ".",
    }
}

/// Seconds as the side bar writes ages: 42s, 5m, 3h, 2d.
pub fn age(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

/// `text` padded with spaces to `cells` columns.
fn pad(text: &str, cells: usize) -> String {
    format!(
        "{text}{}",
        " ".repeat(cells.saturating_sub(paint::width(text)))
    )
}

/// The last two parts of a folder.
fn tail(cwd: &str) -> String {
    let parts: Vec<&str> = cwd.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    match parts.len() {
        0 => cwd.to_string(),
        1 => parts[0].to_string(),
        n => format!("{}/{}", parts[n - 2], parts[n - 1]),
    }
}

/// Segments painted in order and cut at `width` cells; `over` paints the whole line instead (selected, or greyed).
fn line(segments: &[(String, Style)], width: usize, color: bool, over: Option<Style>) -> String {
    let mut left = width;
    let mut kept: Vec<(String, Style)> = Vec::new();
    for (text, style) in segments {
        let text = paint::clean(text);
        let w = paint::width(&text);
        if w <= left {
            left -= w;
            kept.push((text, *style));
        } else {
            kept.push((paint::fit(&text, left).to_string(), *style));
            break;
        }
    }
    match over {
        Some(style) => {
            let mut text: String = kept.into_iter().map(|(t, _)| t).collect();
            // A selected row is painted to the edge, so the band reads as one.
            if style.reverse {
                let w = paint::width(&text);
                text.push_str(&" ".repeat(width.saturating_sub(w)));
            }
            paint::paint(&text, style, color)
        }
        None => kept
            .into_iter()
            .map(|(t, s)| paint::paint(&t, s, color))
            .collect(),
    }
}

fn label(keys: &Keymap, event: Event, fallback: &str) -> String {
    keys.label(event).unwrap_or_else(|| fallback.to_string())
}

fn header(shared: &Shared, now_ms: u64) -> String {
    let core = shared
        .core
        .as_deref()
        .map_or("?".to_string(), |c| c.chars().take(8).collect());
    let state = if shared.connected {
        "live".to_string()
    } else if let Some(from) = shared.down_since {
        let mut s = format!("feed down {}", age(now_ms.saturating_sub(from)));
        if let Some(why) = &shared.reason {
            s.push_str(&format!(" ({why})"));
        }
        s
    } else {
        "connecting".to_string()
    };
    let rows = shared.model.rows();
    let counts: Vec<String> = [State::NeedsYou, State::Done, State::Working, State::Idle]
        .into_iter()
        .filter_map(|st| {
            let n = rows.iter().filter(|(s, _)| *s == st).count();
            (n > 0).then(|| format!("{n} {}", st.word()))
        })
        .collect();
    let mut parts = vec![format!("board \u{b7} core {core}"), state];
    if !counts.is_empty() {
        parts.push(counts.join(", "));
    }
    parts.join(" \u{b7} ")
}

fn hint(keys: &Keymap) -> String {
    format!(
        "\u{2191}\u{2193} move \u{b7} {}/{} needs you \u{b7} Enter take over \u{b7} {} watch \u{b7} {} keys \u{b7} {} quit",
        label(keys, Event::Next, "-"),
        label(keys, Event::Prev, "-"),
        label(keys, Event::Peek, "-"),
        label(keys, Event::Help, "-"),
        label(keys, Event::Close, "Esc"),
    )
}

fn help(keys: &Keymap) -> Vec<String> {
    let l = |e, f| label(keys, e, f);
    vec![
        "Keys".to_string(),
        format!(
            "  \u{2191} \u{2193} {} {}   move",
            l(Event::Up, "-"),
            l(Event::Down, "-")
        ),
        format!(
            "  {} {}       first, last",
            l(Event::First, "-"),
            l(Event::Last, "-")
        ),
        format!(
            "  {} {}       next, previous agent that needs you",
            l(Event::Next, "-"),
            l(Event::Prev, "-")
        ),
        "  Enter     take over the agent; ctrl+\\ comes back".to_string(),
        format!(
            "  {}         watch only; ctrl+\\ comes back",
            l(Event::Peek, "-")
        ),
        format!("  {}         these keys", l(Event::Help, "-")),
        format!("  {} Esc     quit", l(Event::Close, "-")),
        String::new(),
        "The board writes nothing: it shows the default core's agents.".to_string(),
    ]
}

fn row_line(state: State, t: &Terminal, now_ms: u64, look: Look) -> Vec<(String, Style)> {
    let mut name = t.name.clone();
    if name.is_empty() {
        name = t.address.clone();
    }
    let mut segs = vec![
        (
            format!("{} {:<9} ", glyph(state, look.ascii), state.word()),
            state_style(state),
        ),
        (
            pad(&paint::cut(&paint::clean(&name), 20), 21),
            Style {
                bold: true,
                ..PLAIN
            },
        ),
        (pad(&paint::cut(&paint::clean(t.app()), 8), 9), PLAIN),
        (
            format!(
                "{:>4}  ",
                t.status_ms
                    .map_or("-".to_string(), |s| age(now_ms.saturating_sub(s)))
            ),
            DIM,
        ),
    ];
    if let Some((team, member)) = t.managed() {
        segs.push((
            format!("[mux {member} \u{b7} {team}] "),
            Style {
                color: Some(Color::Blue),
                ..PLAIN
            },
        ));
    }
    segs.push((tail(&t.cwd), DIM));
    segs
}

/// What one frame shows.
pub struct View<'a> {
    pub shared: &'a Shared,
    pub cursor: &'a Cursor,
    pub notice: Option<&'a str>,
    pub help: bool,
    pub now_ms: u64,
}

/// The frame's lines, each at most `size.width` cells: the header, a notice when there is one, the rows (scrolled to
/// keep the selection on screen), then the hint row from the keymap on the last line.
pub fn lines(view: &View, size: Size, look: Look, keys: &Keymap) -> Vec<String> {
    let (w, h) = (size.width, size.height.max(3));
    let shared = view.shared;
    let mut out = vec![line(
        &[(
            header(shared, view.now_ms),
            Style {
                bold: true,
                ..PLAIN
            },
        )],
        w,
        look.color,
        None,
    )];
    if let Some(notice) = view.notice {
        out.push(line(
            &[(
                notice.to_string(),
                Style {
                    color: Some(Color::Yellow),
                    ..PLAIN
                },
            )],
            w,
            look.color,
            None,
        ));
    }
    let room = h.saturating_sub(out.len() + 1);
    if view.help {
        out.extend(
            help(keys)
                .into_iter()
                .take(room)
                .map(|l| line(&[(l, PLAIN)], w, look.color, None)),
        );
    } else {
        let rows = shared.model.rows();
        if rows.is_empty() {
            let empty = if shared.connected {
                "no agents on the default core"
            } else {
                "waiting for the core"
            };
            out.push(line(&[(empty.to_string(), DIM)], w, look.color, None));
        }
        let selected = view.cursor.index(&rows);
        // Scrolled just enough to keep the selection on screen.
        let first = selected.map_or(0, |s| (s + 1).saturating_sub(room));
        for (at, (state, t)) in rows.iter().enumerate().skip(first).take(room) {
            let chosen = Some(at) == selected;
            // Grey while down, the selected row too; the chosen row is reversed and marked, so it shows without
            // color as well.
            let over = match (chosen, shared.connected) {
                (true, true) => Some(SELECTED),
                (true, false) => Some(Style {
                    dim: true,
                    ..SELECTED
                }),
                (false, false) => Some(DIM),
                (false, true) => None,
            };
            let mut segs = vec![(if chosen { "\u{203a} " } else { "  " }.to_string(), PLAIN)];
            segs.extend(row_line(*state, t, view.now_ms, look));
            out.push(line(&segs, w, look.color, over));
        }
    }
    out.truncate(h - 1);
    out.resize(h - 1, String::new());
    out.push(line(&[(hint(keys), DIM)], w, look.color, None));
    out
}

/// One terminal bell per row that started needing the person.
pub fn bells(alerts: usize) -> String {
    "\u{7}".repeat(alerts)
}

/// One frame as the side bar writes them: synchronized output, home, each line then erase-to-end, erase-below.
pub fn frame(lines: &[String]) -> String {
    let mut out = String::from("\u{1b}[?2026h\u{1b}[H");
    for (at, line) in lines.iter().enumerate() {
        if at > 0 {
            out.push_str("\r\n");
        }
        out.push_str(line);
        out.push_str("\u{1b}[K");
    }
    out.push_str("\u{1b}[J\u{1b}[?2026l");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::model::Model;
    use serde_json::json;

    fn shared(rows: Vec<serde_json::Value>, connected: bool) -> Shared {
        let mut model = Model::default();
        model.apply_line(
            &json!({"channel": null, "seq": 0, "terminals": rows}).to_string(),
            0,
        );
        Shared {
            model,
            connected,
            core: Some("a5a828bb93dc98f8721875a7ab6fd707".into()),
            subscriptions: 1,
            ..Shared::default()
        }
    }

    fn agent(t: &str, state: &str, turn: u64, labels: serde_json::Value) -> serde_json::Value {
        json!({"address": t, "name": format!("agent-{t}"), "cwd": format!("/tmp/demo/project-{t}"),
            "state": "live", "status": {"app": "claude", "state": state}, "status_ms": 60_000, "turn": turn,
            "labels": labels})
    }

    fn many(n: usize) -> Vec<serde_json::Value> {
        (0..n)
            .map(|i| agent(&format!("t{i}"), "working", 0, json!({})))
            .collect()
    }

    fn plain(line: &str) -> String {
        // SGR off, for reading.
        let mut out = String::new();
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                for d in chars.by_ref() {
                    if d == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    fn draw(s: &Shared, cursor: &Cursor, size: Size, color: bool) -> Vec<String> {
        let view = View {
            shared: s,
            cursor,
            notice: None,
            help: false,
            now_ms: 120_000,
        };
        lines(
            &view,
            size,
            Look {
                color,
                ascii: false,
            },
            &Keymap::default(),
        )
    }

    #[test]
    fn the_policy_allows_looking_only_and_nothing_while_the_feed_is_down() {
        let s = shared(vec![agent("t1", "working", 0, json!({}))], true);
        let rows = s.model.rows();
        let row = Some(rows[0].1);
        for (action, connected, row, want) in [
            (Action::View, true, row, true),
            (Action::View, false, None, true),
            (Action::Attach, true, row, true),
            (Action::Observe, true, row, true),
            (Action::Attach, false, row, false),
            (Action::Observe, false, row, false),
            (Action::Attach, true, None, false),
        ] {
            assert_eq!(
                allowed(action, row, connected),
                want,
                "{action:?} {connected} {}",
                row.is_some()
            );
        }
    }

    #[test]
    fn keys_move_jump_and_ask_for_an_attach_only_when_allowed() {
        let s = shared(
            vec![
                agent("t1", "working", 0, json!({})),
                agent("t2", "blocked", 0, json!({})),
                agent("t3", "idle", 0, json!({})),
                agent("t4", "error", 0, json!({})),
            ],
            true,
        );
        let rows = s.model.rows();
        let order: Vec<&str> = rows.iter().map(|(_, t)| t.address.as_str()).collect();
        assert_eq!(order, ["t2", "t4", "t1", "t3"]);
        let mut c = Cursor::default();
        c.fix(&rows);
        assert_eq!(c.address.as_deref(), Some("t2"));
        assert_eq!(on_key(Event::Down, &mut c, &rows, true), Cmd::None);
        assert_eq!(c.address.as_deref(), Some("t4"));
        on_key(Event::Last, &mut c, &rows, true);
        assert_eq!(c.address.as_deref(), Some("t3"));
        on_key(Event::Down, &mut c, &rows, true);
        assert_eq!(c.address.as_deref(), Some("t3"), "the last row stays");
        on_key(Event::Next, &mut c, &rows, true);
        assert_eq!(
            c.address.as_deref(),
            Some("t2"),
            "n wraps to the first that needs you"
        );
        on_key(Event::Next, &mut c, &rows, true);
        assert_eq!(c.address.as_deref(), Some("t4"));
        on_key(Event::Prev, &mut c, &rows, true);
        assert_eq!(c.address.as_deref(), Some("t2"));
        on_key(Event::First, &mut c, &rows, true);
        on_key(Event::Up, &mut c, &rows, true);
        assert_eq!(c.address.as_deref(), Some("t2"));
        assert_eq!(
            on_key(Event::Enter, &mut c, &rows, true),
            Cmd::Attach {
                address: "t2".into(),
                observe: false
            }
        );
        assert_eq!(
            on_key(Event::Peek, &mut c, &rows, true),
            Cmd::Attach {
                address: "t2".into(),
                observe: true
            }
        );
        assert!(matches!(
            on_key(Event::Enter, &mut c, &rows, false),
            Cmd::Refused(_)
        ));
        assert!(matches!(
            on_key(Event::Peek, &mut c, &rows, false),
            Cmd::Refused(_)
        ));
        assert_eq!(on_key(Event::Help, &mut c, &rows, true), Cmd::Help);
        assert_eq!(on_key(Event::Close, &mut c, &rows, true), Cmd::Quit);
        assert_eq!(on_key(Event::Esc, &mut c, &rows, true), Cmd::Quit);
        assert_eq!(on_key(Event::Interrupt, &mut c, &rows, true), Cmd::Quit);
        // No row needs you: n stays.
        let calm = shared(vec![agent("t1", "working", 0, json!({}))], true);
        let calm_rows = calm.model.rows();
        let mut c = Cursor::default();
        c.fix(&calm_rows);
        on_key(Event::Next, &mut c, &calm_rows, true);
        assert_eq!(c.address.as_deref(), Some("t1"));
        // Nothing to attach on an empty board.
        let empty = shared(vec![], true);
        let mut c = Cursor::default();
        assert!(matches!(
            on_key(Event::Enter, &mut c, &empty.model.rows(), true),
            Cmd::Refused(_)
        ));
    }

    #[test]
    fn the_cursor_follows_its_row_and_falls_back_to_its_place() {
        let mut s = shared(many(3), true);
        let mut c = Cursor::default();
        {
            let rows = s.model.rows();
            c.fix(&rows);
            on_key(Event::Down, &mut c, &rows, true);
        }
        assert_eq!(c.address.as_deref(), Some("t1"));
        s.model.apply_line(
            &json!({"jsonrpc": "2.0", "method": "event", "params": {"seq": 1, "terminal": "t1", "type": "finished", "data": {}}}).to_string(),
            0,
        );
        let rows = s.model.rows();
        c.fix(&rows);
        assert_eq!(c.address.as_deref(), Some("t2"), "the row now in its place");
    }

    #[test]
    fn frames_fit_80x24_and_200x50() {
        for size in [
            Size {
                width: 80,
                height: 24,
            },
            Size {
                width: 200,
                height: 50,
            },
        ] {
            let mut rows = many(60);
            rows.push(agent(
                "tz",
                "blocked",
                0,
                json!({"mux.managed": "1", "mux.id": "aaaaaaaaaaaa", "mux.team": "work:$3", "mux.name": "w1"}),
            ));
            let s = shared(rows, true);
            let listed = s.model.rows();
            // At the top, then scrolled to the last row.
            let mut top = Cursor::default();
            top.fix(&listed);
            let text: Vec<String> = draw(&s, &top, size, false)
                .iter()
                .map(|l| plain(l))
                .collect();
            assert!(
                text[1].contains("needs you") && text[1].contains("w1"),
                "{}",
                text[1]
            );
            let mut c = top.clone();
            on_key(Event::Last, &mut c, &listed, true);
            for color in [false, true] {
                let out = draw(&s, &c, size, color);
                assert_eq!(out.len(), size.height, "{size:?}");
                for line in &out {
                    assert!(
                        paint::width(&plain(line)) <= size.width,
                        "{size:?}: {line:?}"
                    );
                }
                let text: Vec<String> = out.iter().map(|l| plain(l)).collect();
                assert!(text[0].contains("a5a828bb"), "the core id: {}", text[0]);
                assert!(
                    text[0].contains("1 needs you") && text[0].contains("60 working"),
                    "{}",
                    text[0]
                );
                assert!(
                    text.last().unwrap().contains("Enter"),
                    "the hint row: {:?}",
                    text.last()
                );
                assert!(
                    text.iter().any(|l| l.contains("agent-t59")),
                    "the selection scrolled into view"
                );
                if color {
                    assert!(out.iter().any(|l| l.contains("\u{1b}[7m")
                        || l.contains(";7m")
                        || l.contains("[7;")));
                }
            }
        }
    }

    #[test]
    fn a_disconnected_feed_greys_the_rows_and_says_so() {
        let mut s = shared(vec![agent("t1", "blocked", 0, json!({}))], false);
        s.down_since = Some(100_000);
        s.reason = Some("the feed closed".into());
        // As the board draws: the cursor on the only row.
        let mut c = Cursor::default();
        c.fix(&s.model.rows());
        let out = draw(
            &s,
            &c,
            Size {
                width: 80,
                height: 24,
            },
            true,
        );
        assert!(
            plain(&out[0]).contains("feed down 20s"),
            "{}",
            plain(&out[0])
        );
        // Every row dim, none red.
        assert!(out[1].contains("\u{1b}[2"), "{:?}", out[1]);
        assert!(!out[1].contains("31m"), "{:?}", out[1]);
    }

    #[test]
    fn the_selected_row_is_marked_without_color() {
        let s = shared(many(3), true);
        let mut c = Cursor::default();
        let rows = s.model.rows();
        c.fix(&rows);
        on_key(Event::Down, &mut c, &rows, true);
        let out = draw(
            &s,
            &c,
            Size {
                width: 80,
                height: 10,
            },
            false,
        );
        let marked: Vec<&String> = out.iter().filter(|l| l.starts_with('\u{203a}')).collect();
        assert_eq!(marked.len(), 1, "{out:?}");
        assert!(marked[0].contains("agent-t1"), "{marked:?}");
    }

    #[test]
    fn enter_on_a_row_that_went_is_refused_not_moved() {
        let mut s = shared(many(2), true);
        let mut c = Cursor::default();
        c.fix(&s.model.rows());
        assert_eq!(c.address.as_deref(), Some("t0"));
        // t0 finishes between the frame and the key.
        s.model.apply_line(
            &json!({"jsonrpc": "2.0", "method": "event", "params": {"seq": 1, "terminal": "t0", "type": "finished", "data": {}}}).to_string(),
            0,
        );
        let rows = s.model.rows();
        assert_eq!(
            on_key(Event::Enter, &mut c, &rows, true),
            Cmd::Refused("that agent is gone")
        );
        // Now on the row in its place, which a second Enter takes.
        assert_eq!(c.address.as_deref(), Some("t1"));
        assert_eq!(
            on_key(Event::Enter, &mut c, &rows, true),
            Cmd::Attach {
                address: "t1".into(),
                observe: false
            }
        );
    }

    #[test]
    fn each_row_that_starts_needing_you_rings_once() {
        assert_eq!(bells(0), "");
        assert_eq!(bells(2), "\u{7}\u{7}");
    }

    #[test]
    fn agent_text_never_reaches_the_frame_as_controls() {
        let mut row = agent("t1", "working", 0, json!({}));
        row["name"] = json!("evil\u{1b}]0;x\u{7}\u{1b}[2J");
        row["cwd"] = json!("/tmp/\u{1b}[31mred");
        let s = shared(vec![row], true);
        let out = draw(
            &s,
            &Cursor::default(),
            Size {
                width: 80,
                height: 24,
            },
            false,
        );
        assert!(
            out.iter()
                .all(|l| !l.contains('\u{1b}') && !l.contains('\u{7}')),
            "{out:?}"
        );
    }

    #[test]
    fn the_hint_row_follows_the_keymap() {
        let s = shared(many(1), true);
        let keys = Keymap::parse("next=j,peek=w");
        let view = View {
            shared: &s,
            cursor: &Cursor::default(),
            notice: None,
            help: false,
            now_ms: 0,
        };
        let out = lines(
            &view,
            Size {
                width: 200,
                height: 10,
            },
            Look::default(),
            &keys,
        );
        let hint = out.last().unwrap();
        assert!(
            hint.contains("j/N needs you") && hint.contains("w watch"),
            "{hint}"
        );
    }

    #[test]
    fn help_lists_every_key() {
        let s = shared(many(1), true);
        let view = View {
            shared: &s,
            cursor: &Cursor::default(),
            notice: None,
            help: true,
            now_ms: 0,
        };
        let text = lines(
            &view,
            Size {
                width: 80,
                height: 24,
            },
            Look::default(),
            &Keymap::default(),
        )
        .join("\n");
        for key in ["Enter", "ctrl+\\", "p", "n", "N", "g", "G", "q"] {
            assert!(text.contains(key), "{key}: {text}");
        }
    }
}
