# Sessions

[简体中文](Sessions-zh-CN)

A session is a named, isolated hc core of your own, with a multiplexer session of the same name to work in. Agents in one session never appear in another, and the board of a session shows only its agents. Each one is a record under the state root; nothing a pane inherits chooses its core.

## Status

`mux-agent open` is available: it opens the workspace of a folder, or a session by name, and makes it when it is missing ([Usage](Usage) has the command, its `-Socket` and the shell shortcuts). `mux-agent board <name>` shows one session's core. The verbs `new` and `env` are planned. The sections below say what each piece does.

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

`open` registers a new workspace under the registry lock: it picks a core name no record uses and no running core has, starts that core with one bounded `hc server start`, and registers it, with the folder, only when the core is fresh: under 10 s of uptime, no terminals, and an id no other session has. A core that is not fresh is never stopped: it may be someone's. A registered session's core is started (or found running) and must answer with its registered id before `open` asks the multiplexer anything.

Every hc call made for a session drops every inherited `HC_*` variable (by its bytes; on Windows in any case) and sets only that session's: its `HC_SESSION`, or for `default` only the recorded `HC_SOCKET`. Then `server status` must report the registered core id; a different id is refused. A `default` that answers with a named session's core id is that session's core reached through an exported `HC_SOCKET`, and the core check refuses it.

## Its multiplexer session

`open` works on one multiplexer server. Inside a pane it is that pane's own server (a `-Socket` naming another is refused). Outside a pane it is the platform multiplexer (tmux on macOS, rmux on Windows) at `-Socket`, and without `-Socket` it is your default server, named by its label (`-L default`), so the multiplexer finds and checks its own socket folder; `open` builds no socket path of its own. The default-server path is exercised only through tmux's own `-L default`; live tests always use a private `-S` server. On Windows, `open` outside a pane without `-Socket` is refused ("outside a pane on Windows, open needs -Socket: the default rmux pipe name is not measured"): no pipe name is guessed.

- **Making the session.** One command sequence makes `=<name>` in the workspace folder with `HC_SESSION=<core>`, marks it (`@swarm-session <core>`), sets `destroy-unattached off`, sets `remain-on-exit off` on its first window, and gives the first pane its token. That pane runs `mux-agent standby`, which only waits and ends by itself within 20 s. Then every `HC_*` is cleared from the server and from the session (the session then sets its core), the board's spec is written for that pane, and the guarded refresh swaps the standby for `mark … board <name>`. It runs only while the pane still shows the standby's launch and its token, and the guard of the board's launch must then read exactly `1`. A pane someone typed into or replaced in that window is never overwritten: `open` refuses.
- **Getting there.** From outside, `open` becomes the attaching client (`attach-session -t =<name>`; on Windows it runs the client and waits). Inside a pane, the client switches (`switch-client -t =<name>`).
- **After `kill-server`.** The session is gone from the server but registered: `open` makes it again for the same core, and the board lists every agent that core still runs.

- **Finding the session.** A session is ours only when both hold: its own `@swarm-session` (read with `show-options -q -v -t =<name>:`, which never shows a global mark) is set, and the server itself finds that the session is named exactly `<name>` and that its mark is exactly the registered core (`display-message -p -t =<name>: '#{==:#{session_name},<name>}#{==:#{@swarm-session},<core>}'`, two bytes of `0` or `1`). Any other answer is unreadable and refused, never read as absent.
- **Clearing `HC_*`.** Both listings of a scope are read (plain, and hidden with `-h`). Each `HC_*` name they give must exist under exactly those bytes (`show-environment [-g|-t =<name>:] [-h] <name>` exits 0) before anything is unset. Otherwise the whole scrub is refused, naming the variable. A line that is not `-NAME` or `NAME=value` with NAME in `A-Z a-z 0-9 _`, a blank line, or a listing whose last line has no line end refuses the whole scrub, naming the line number. Only a zero-byte listing is empty.

One rule holds for every piece, `open` included: nothing is decided from text the multiplexer printed. What `open` and the board read back from the multiplexer is only a pane id (`-P -F '#{pane_id}'`), the guard's `0` or `1`, the lookup's two bytes and whether a session's own mark is empty; a name, an option or an environment value it printed is never compared or parsed to choose a session, a core or a pane.

`board <name>` shows that registered session's core; without a name, the session the board's own pane is in when the server finds it marked with its core (the lookup's rule); else `default`. Its core must answer with its registered id before anything shows, and a takeover carries the session to the next board.

### Measured reads

Measured on tmux 3.8, tmux 3.2a and rmux 0.10, from an outside client with `LC_ALL=C`, with and without `-u`. `open` passes `-u` all the same, but neither rule depends on it.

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

Every pane the board starts runs one command string, `"<mux-agent>" "mark" "<token>"`. Each value is checked first: only ASCII letters, digits, `/ . _ - + : @ ,` and space (and `\` on Windows) may appear, and each value is its own double-quoted argument. A comma is escaped in the guard's format; braces are refused by the allowlist. The token is `swn-` and 32 hex. `mark` reads only the token's own spec, `<state>/specs/<token>.json` under its own state root, so the state root is never part of the command string: a root with a `~` short name or a Windows `\\?\` prefix is fine. `mark` runs the spec's program only in the pane and on the multiplexer server the spec names (its socket, from `RMUX` or `TMUX`). The spec is read only through a handle that is that file: the `specs` folder must be a real folder, not a link; the file is opened without following a link at its name; and the open file must be a regular file you own that neither your group nor other users may write, by its mode or by any ACL entry (any extended ACL refuses). Anything else is refused and nothing runs. The program gets the pane's environment without any `HC_*`, plus the session's `HC_SESSION` when the spec names a core, or for `default` only the `HC_SOCKET` its record holds.

The board refreshes, kills or retries a pane only through `if-shell -F` with a guard that holds two things:

- the pane's whole `#{pane_start_command}` is exactly what the multiplexer reports for the board's launch string (tmux 3.8, tmux 3.2a and rmux wrap it in `"`, and write each `\` in it as `\\` and each `"` as `\"`; measured, on Windows rmux too), and
- the pane's `@swarm-nonce` is its token.

There is no pattern match and no fallback. A foreign program whose argument holds ` mark <token> `, or a pane you respawned with another program, is never touched. The one retry, 300 ms after a refresh, runs only when the guard holds and the pane has no process (`#{pane_dead}`): a program that took the pane during the delay keeps running. A window or a session is never a target. Windows rmux is measured too: the guard holds on the board's own pane there, is refused for another token and after a foreign respawn, and a launch path with spaces and `\` arrives whole.
