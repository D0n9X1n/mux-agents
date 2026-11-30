# Sessions

[简体中文](Sessions-zh-CN)

A session is a named, isolated hc core of your own, with a multiplexer session of the same name to work in. Agents in one session never appear in another, and the board of a session shows only its agents. Each one is a record under the state root; nothing a pane inherits chooses its core.

## Status

The verbs `new`, `open` and `env` are planned, not available yet. What exists now: the record and its registry, the core checks, the multiplexer command sequences `open` will run, the guarded pane commands, and `mux-agent mark`, the one verb wired so far, which panes the board starts run. The sections below say what each piece does, and what `new` and `open` will do with it.

## Threat model

Sessions protect you from acting on the wrong pane, session or core: by mistake, through a stale record, through your own config, or through another program's ordinary behaviour. They do not defend against a program running as you that sets out to subvert them. Such a program can already write the state root and drive the multiplexer and the core directly.

What binds a pane: the guard requires the whole reported start command, which holds the pane's random token, as well as the pane's token; a window that merely carries a copied token never matches a pane running another program.

## The record

Each session is one file, `<state root>/sessions/<name>.json`, in a private folder. It holds the session's core (`sw-` and 8 hex), the core's id when it was made, when it was made, and where its multiplexer session and board pane live. `default` is your own core: it is never made or removed here, and it records only an `HC_SOCKET` you exported when you first opened it.

| Rule | |
|---|---|
| name | `a-z`, `0-9` and `-`, 1 to 24 characters, not starting with `-` |
| refused names | `default`, and the Windows device names (`con`, `nul`, `com1` … `lpt9`) |
| two at once | of two `new` of one name, exactly one makes the record |
| a record that is not readable | an error, never read as absent |
| anything at the name that is not a regular file | unreadable, never opened: a link (dangling or not) or a FIFO is refused, never read as absent |
| a record over 1 MiB | never written: the state reader takes no more |
| a claim | on disk when it returns: the folder is flushed after the name is linked |
| a record read would refuse | never written: `claim` and `update` check it by the same rules first |
| an update of a name never claimed | refused, and no record is made |

## Its core

`new` (planned) will take the registry lock, pick a core name no record uses and no running core has, start that core once, and register it only when the core is fresh: under 10 s of uptime, no terminals, and an id no other session has. A core that is not fresh is never stopped: it may be someone's.

Every hc call made for a session drops every inherited `HC_*` variable (by its bytes; on Windows in any case) and sets only that session's: its `HC_SESSION`, or for `default` only the recorded `HC_SOCKET`. Then `server status` must report the registered core id; a different id is refused. A `default` that answers with a named session's core id is that session's core reached through an exported `HC_SOCKET`, and the core check refuses it.

## Its multiplexer session

`open` (planned) will make the multiplexer session `=<name>` in one command sequence: made with `HC_SESSION` set to its core, marked with the session's own option `@swarm-session` set to that core's name, kept when nothing is attached. `remain-on-exit off` is a window option, so it covers only the session's first window; every window the board makes must set it too, and slice 4, which makes them, pins that with its own test. Its first program is a `mark` launch, so the program gets its environment from its spec, never from the server.

Then every `HC_*` is removed from the server's global environment and from the session's, `HC_SESSION` included, hidden ones (`show-environment -h`) too: by its bytes, in any case on Windows. In the session, the same command sequence then sets `HC_SESSION` to the registered core, so nothing is kept by comparing a value (a value with a CR, or one cut at a newline, never passes as the core): a server copies the environment of the client that started it. A variable name with any byte outside `A-Z`, `a-z`, `0-9` and `_` (the multiplexer reads `HC_SCOPE;` as the end of a command) refuses the whole scrub, and none of it runs; so does any listing line that is not `-NAME` or `NAME=value` with such a name, so a newline in a name never passes as two variables.

`open` will find a session only in one listing of the server's sessions, by its exact name: never through a target, since `has-session -t =<name>` also resolves an attached client's name (`=ttys001`) on tmux 3.2a and 3.8. The listing holds only names, one per line, with no separator: tmux 3.2a prints a tab as `_` to a client in the C locale. Then only that session's own mark is read (`show-options -q -v -t =<name>:`, no `-g`), and it must be exactly the registered core: a global `@swarm-session` shows in every session through `#{@swarm-session}`, but never there. A longer name never answers for a shorter one. A session of that name you made yourself is refused, and so is one alive on another multiplexer server.

## Panes the board starts

Every pane the board starts runs one command string, `"<mux-agent>" "mark" "<token>" "<spec file>"`. Each value is checked first: only ASCII letters, digits, `/ . _ - + : @ ,` and space (and `\` on Windows) may appear, and each value is its own double-quoted argument. A comma is escaped in the guard's format; braces are refused by the allowlist. The token is `swn-` and 32 hex, and the spec file is `<state>/specs/<token>.json`, so no other spec path holds it. `mark` runs the spec's program only in the pane and on the multiplexer server the spec names (its socket, from `RMUX` or `TMUX`), and only from the spec under its own state root, checked before it is read. The spec is read only through a handle that is that file: the `specs` folder must be a real folder, not a link; the file is opened without following a link at its name; and the open file must be a regular file you own that neither your group nor other users may write. Anything else is refused and nothing runs. The program gets the pane's environment without any `HC_*`, plus the session's `HC_SESSION` when the spec names a core, or for `default` only the `HC_SOCKET` its record holds.

The board refreshes, kills or retries a pane only through `if-shell -F` with a guard that holds two things:

- the pane's whole `#{pane_start_command}` is exactly what the multiplexer reports for the board's launch string (tmux 3.8, tmux 3.2a and rmux wrap it in `"` and write each `"` in it as `\"`; measured), and
- the pane's `@swarm-nonce` is its token.

There is no pattern match and no fallback. A foreign program whose argument holds ` mark <token> `, or a pane you respawned with another program, is never touched. The one retry, 300 ms after a refresh, runs only when the guard holds and the pane has no process (`#{pane_dead}`): a program that took the pane during the delay keeps running. A window or a session is never a target. On Windows rmux, and in any Windows build whatever its caller says, every guarded command is refused, by name ("guarded pane commands are not measured on Windows rmux yet"), until its report is measured there.
