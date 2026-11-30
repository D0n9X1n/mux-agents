# Sessions

[简体中文](Sessions-zh-CN)

A session is a named, isolated hc core of your own, with a multiplexer session of the same name to work in. Agents in one session never appear in another, and the board of a session shows only its agents. Each one is a record under the state root; nothing a pane inherits chooses its core.

## Status

The verbs `new`, `open` and `env` are planned, not available yet. What exists now: the record and its registry, the core checks, the guarded pane commands, and `mux-agent mark`, the one verb wired so far, which panes the board starts run. The sections below say what each piece does, and what `new` will do with it. How `open` makes and finds its multiplexer session is planned (slice 3a).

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
| a claim | on disk when it returns: after the name is linked, the registry folder and every folder above it are flushed, so every folder on the way is in its parent; a failed flush removes nothing, and the next claim flushes the chain again |
| a record read would refuse | never written: `claim` and `update` check it by the same rules first |
| an update of a name never claimed | refused, and no record is made |

## Its core

`new` (planned) will take the registry lock, pick a core name no record uses and no running core has, start that core once, and register it only when the core is fresh: under 10 s of uptime, no terminals, and an id no other session has. A core that is not fresh is never stopped: it may be someone's.

Every hc call made for a session drops every inherited `HC_*` variable (by its bytes; on Windows in any case) and sets only that session's: its `HC_SESSION`, or for `default` only the recorded `HC_SOCKET`. Then `server status` must report the registered core id; a different id is refused. A `default` that answers with a named session's core id is that session's core reached through an exported `HC_SOCKET`, and the core check refuses it.

## Its multiplexer session

The verb `open` is planned (slice 3a). Its two reads are built: how it finds the multiplexer session `=<name>` again, and how it clears the `HC_*` variables a server copies from the client that started it.

- **Finding the session.** A session is ours only when both hold: its own `@swarm-session` (read with `show-options -q -v -t =<name>:`, which never shows a global mark) is set, and the server itself finds that the session is named exactly `<name>` and that its mark is exactly the registered core (`display-message -p -t =<name>: '#{==:#{session_name},<name>}#{==:#{@swarm-session},<core>}'`, two bytes of `0` or `1`). Any other answer is unreadable and refused, never read as absent.
- **Clearing `HC_*`.** Both listings of a scope are read (plain, and hidden with `-h`). Each `HC_*` name they give must exist under exactly those bytes (`show-environment [-g|-t =<name>:] [-h] <name>` exits 0) before anything is unset. Otherwise the whole scrub is refused, naming the variable. A line that is not `-NAME` or `NAME=value` with NAME in `A-Z a-z 0-9 _`, a blank line, or a listing whose last line has no line end refuses the whole scrub, naming the line number. Only a zero-byte listing is empty.

One rule holds for every piece that is built, and `open` will follow it: nothing is decided from text the multiplexer printed. What the board reads back from the multiplexer is only a pane id (`-P -F '#{pane_id}'`) and the guard's `0` or `1`; a name, an option or an environment value it printed is never compared or parsed to choose a session, a core or a pane.

### Measured reads

Measured on tmux 3.8, tmux 3.2a and rmux 0.10, from an outside client with `LC_ALL=C`, with and without `-u`. `open` will pass `-u` all the same, but neither rule depends on it.

| Case | What the client prints | What the rule sees |
|---|---|---|
| A local mark of the core followed by U+200B | tmux 3.8 and 3.2a without `-u`: the core alone; with `-u`, and rmux either way: the core and the three extra bytes | the server's comparison is `0` on all three |
| A global mark set to the core, no local mark | `#{@swarm-session}` is the core (inherited); `show-options -q -v` is empty | not ours: no local mark |
| No session of that name | the probe prints `0` for the name | absent |
| A variable named `HC_A<tab>B` | tmux without `-u`: `HC_A_B=…`; with `-u`, and rmux: the tab | `show-environment HC_A_B` exits 1 (`unknown variable`): the scrub is refused |
| A variable whose name holds a newline | tmux without `-u`: `_`; with `-u`, and rmux: two lines | a part that does not parse, or does not exist, refuses |
| A hidden variable | listed only with `-h`; `show-environment -h <name>` exits 0 | checked and unset with the hidden listing |
| A variable marked removed | listed as `-NAME`; `show-environment <name>` exits 0 | unset like any other |

## Panes the board starts

Every pane the board starts runs one command string, `"<mux-agent>" "mark" "<token>" "<spec file>"`. Each value is checked first: only ASCII letters, digits, `/ . _ - + : @ ,` and space (and `\` on Windows) may appear, and each value is its own double-quoted argument. A comma is escaped in the guard's format; braces are refused by the allowlist. The token is `swn-` and 32 hex, and the spec file is `<state>/specs/<token>.json`, so no other spec path holds it. `mark` runs the spec's program only in the pane and on the multiplexer server the spec names (its socket, from `RMUX` or `TMUX`), and only from the spec under its own state root, checked before it is read. The spec is read only through a handle that is that file: the `specs` folder must be a real folder, not a link; the file is opened without following a link at its name; and the open file must be a regular file you own that neither your group nor other users may write, by its mode or by any ACL entry (any extended ACL refuses). Anything else is refused and nothing runs. The program gets the pane's environment without any `HC_*`, plus the session's `HC_SESSION` when the spec names a core, or for `default` only the `HC_SOCKET` its record holds.

The board refreshes, kills or retries a pane only through `if-shell -F` with a guard that holds two things:

- the pane's whole `#{pane_start_command}` is exactly what the multiplexer reports for the board's launch string (tmux 3.8, tmux 3.2a and rmux wrap it in `"`, and write each `\` in it as `\\` and each `"` as `\"`; measured, on Windows rmux too), and
- the pane's `@swarm-nonce` is its token.

There is no pattern match and no fallback. A foreign program whose argument holds ` mark <token> `, or a pane you respawned with another program, is never touched. The one retry, 300 ms after a refresh, runs only when the guard holds and the pane has no process (`#{pane_dead}`): a program that took the pane during the delay keeps running. A window or a session is never a target. Windows rmux is measured too: the guard holds on the board's own pane there, is refused for another token and after a foreign respawn, and a launch path with spaces and `\` arrives whole.
