# Board

[简体中文](Board-zh-CN)

`mux-agent board` is a full-screen, live list of the agents on your default herdr-core core, ordered as Herdr orders them: who needs you first. It runs in any terminal (tmux, rmux, a herdr terminal or a plain one) and writes nothing: no label, no pane, no team state. Enter takes over an agent and `ctrl+\` brings you back.

<p align="center"><img src="https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/assets/preview/mux-agents-board.png" alt="The board: a header with the core id, live, and the counts; five agents ranked needs you, done, working, working, idle, the first one selected; a member of a mux-agents team shows its name and team; the key hint row at the bottom"></p>

## What it shows

| part | what it is |
|---|---|
| header | the core's id (first 8 characters), `live`, `connecting` or `feed down <age> (<why>)`, and how many agents are in each state |
| a notice | a refused key, why a takeover did not happen or how it ended, or `the core changed` when the core's id is not the one before |
| one row per agent | its state, name, client, how long since its state changed, the last two parts of its folder; a mux-agents member also shows `[mux <name> · <team>]` |
| the last line | the keys |

A terminal that never reported a state (OSC 7501) is not an agent and is not listed; a finished terminal leaves the list.

| state | when |
|---|---|
| needs you | the agent reports `blocked` or `error` |
| done | it finished a turn you have not seen: `turn` is past `herdr.seen`, or past the turn it was at when you last came back from it on this board; an agent whose first report is `done` is still at turn 0, so it shows idle |
| working | it reports `working` |
| idle | anything else |

Rows are ordered `herdr.pinned` first (any nonempty value), then needs you, done, working and idle, the newest state change first; `›` marks the selected row. The board rings the terminal bell once for each agent that starts needing you; a state it already had when the board started does not ring.

## Keys

| key | what it does |
|---|---|
| `↑` `↓`, `k` `j` | move |
| `g` `G` | first, last row |
| `n` `N` | next, previous agent that needs you |
| Enter | take over the agent (`hc attach <id> --history 2000`); `ctrl+\` comes back |
| `p` | watch it only (`--observe`): your keys never reach it; `ctrl+\` comes back |
| `?` | the keys |
| `q`, Esc | quit (Esc first closes the keys) |

The board never takes over an agent in its own process. On Enter or `p` it ends its feed, gives the terminal back and becomes `mux-agent take` (Windows: runs it, then starts a new board). `take` checks that the core is still the one the row was on and the agent is still live, runs `hc attach`, puts the terminal back exactly as it found it, and becomes the board again, with the row still selected and what the board had seen kept; the row you came back from counts as seen, from the new board's first snapshot. Keys typed and Ctrl-C while `take` checks reach nobody. The new board reads the core from the start; if it is not the one the takeover began on, it shows the core change and drops what it had seen.

The keys you type right after Enter or `p` (taken or refused), and any still waiting when you come back with `ctrl+\`, are dropped: they never reach the board or the agent by mistake. If the agent you selected finished just before you pressed Enter, the board refuses rather than take over the row that moved into its place. Killing the takeover (closing it from outside, for example) comes back to the board with your terminal as it was; the agent keeps running.

## When the feed is lost

The board follows `hc events --json`: a snapshot, then each change, one line each. It starts the core if none runs (`hc server start`, bounded; a timeout ends only that `hc`, and no job of the board holds the core it starts, so the core outlives the call), and drops and rebuilds the list whenever the feed cannot be trusted: a gap in its numbering, a `missed` notice, the feed ending, or 35 seconds without a word (the core sends a heartbeat every 15). While the feed is down the rows go grey, the header says for how long, and Enter and `p` refuse; the board tries again every second. During a takeover no board runs, so none follows the feed; the board that comes back starts it again.

Two things the board cannot rule out, because hc offers no way to:

- `hc events` starts a core if none answers. The board's own start step runs just before it, so this happens only if the core stops between `server status` and the subscription. No data is lost. On Windows the replacement core ends with the feed, the next start step starts one, and the board shows the core change.
- `hc attach` names a terminal by address, not by core. `take` checks that the core is still the one the row was on, and the agent still live, just before `hc attach`; a core replaced in the instant between that check and the attach is not detected.

The feed runs as `mux-agent feed-guard -- hc events --json`: the guard ends `hc events` when the board goes, however it ends, and ends itself at once when `hc events` does. On Windows both start inside a kill-on-close job.

## Which core

The board shows the `default` core only: every inherited `HC_*` variable is dropped for every hc call the board makes (`--version` included), so a board started in a named session's pane still shows `default`.
