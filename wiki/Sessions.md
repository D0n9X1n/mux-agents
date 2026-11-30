# Sessions

[简体中文](Sessions-zh-CN)

A session is a named, isolated hc core of your own, with a multiplexer session of the same name to work in. Agents in one session never appear in another, and the board of a session shows only its agents. Each one is a record under the state root; nothing a pane inherits chooses its core.

## The record

Each session is one file, `<state root>/sessions/<name>.json`, in a private folder. It holds the session's core (`sw-` and 8 hex), the core's id when it was made, when it was made, and where its multiplexer session and board pane live. `default` is your own core: it is never made or removed here, and it records only an `HC_SOCKET` you exported when you first opened it.

| Rule | |
|---|---|
| name | `a-z`, `0-9` and `-`, 1 to 24 characters, not starting with `-` |
| refused names | `default`, and the Windows device names (`con`, `nul`, `com1` … `lpt9`) |
| two at once | of two `new` of one name, exactly one makes the record |
| a record that is not readable | an error, never read as absent |

## Its core

`new` takes the registry lock, picks a core name no record uses and no running core has, starts that core once, and registers it only when the core is fresh: under 10 s of uptime, no terminals, and an id no other session has. A core that is not fresh is never stopped: it may be someone's.

Every hc call made for a session drops every inherited `HC_*` variable (by its bytes; on Windows in any case) and sets only that session's: its `HC_SESSION`, or for `default` only the recorded `HC_SOCKET`. Then `server status` must report the registered core id; a different id is refused. A `default` whose core id is a named session's is an alias and is refused.

## Its multiplexer session

`open` makes the multiplexer session `=<name>` in one command sequence: made with `HC_SESSION` set to its core, marked `@swarm-session`, kept when nothing is attached, its panes not kept after they end. Then every `HC_*` is removed from the server's global environment and from the session's, except the session's own `HC_SESSION`: a server copies the environment of the client that started it.

`open` finds a session only by its exact name and its mark. A session of that name you made yourself is refused, and so is one alive on another multiplexer server.

## Panes the board starts

Every pane the board starts runs one command string, `"<mux-agent>" "mark" "<token>" "<spec file>"`. Each value is checked first: only ASCII letters, digits, `/ . _ - + : @ ,` and space (and `\` on Windows) may appear, and each value is its own double-quoted argument. The token is `swn-` and 32 hex, and the spec file is `<state>/specs/<token>.json`, so no other spec path holds it. `mark` runs the spec's program only in the pane the spec names.

The board refreshes, kills or retries a pane only through `if-shell -F` with a guard that holds two things:

- the pane's whole `#{pane_start_command}` is exactly what the multiplexer reports for the board's launch string (tmux 3.8, tmux 3.2a and rmux wrap it in `"` and write each `"` in it as `\"`; measured), and
- the pane's `@swarm-nonce` is its token.

There is no pattern match and no fallback. A foreign program whose argument holds ` mark <token> `, or a pane you respawned with another program, is never touched. The one retry, 300 ms after a refresh, runs only when the guard holds and the pane has no process (`#{pane_dead}`). A window or a session is never a target. On Windows rmux the guarded commands are refused until their report is measured there.
