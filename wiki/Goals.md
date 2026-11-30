# Goals

[简体中文](Goals-zh-CN)

A goal is a standing instruction an agent keeps working toward until you clear it. You can give one to a single agent, or to every agent of your herdr-core core (the session goal), at any time, while they run. The goal keeper gives each agent its goal and keeps an idle one going.

## Set, replace, clear, list

| Command | What it does |
|---|---|
| `goal <address> "<text>"` | sets or replaces one agent's goal |
| `goal -Session "<text>"` | sets or replaces the session goal, for every agent on your core that has no goal of its own |
| `goal -Clear <address>` | ends one agent's goal |
| `goal -Clear -Session` | ends the session goal; every agent goal stays |
| `goal -Clear -All` | ends the session goal and every agent goal |
| `goal -List` | shows each goal as set, and per agent whether it was delivered and at which turn |
| `up -Client <client> -Goal "<text>"` | starts a team whose leader has that goal |

An agent's own goal wins over the session goal. A goal is one line of text, at most 4000 characters as Claude Code counts them (UTF-16 units), and not one of Claude Code's own clear words (`clear`, `stop`, `off`, `reset`, `none`, `cancel`), which it would read as a clear. Only you change goals: an agent's call, a managed member's included, is refused; anyone may list them. Managed members may have goals; nothing is ever killed.

Every change answers `recorded; the goal keeper delivers it`, and starts the keeper when none runs. If the keeper cannot be started, the change stays recorded, the reply says nothing is delivered yet, and the next change tries again.

## Where it is kept

Each core has one goals record, `<state root>/goals/<core id>.json` (the id in lowercase), changed only under that record's lock (on Windows a lock file in the goals folder, shared by every logon session of your account): read, changed, written durably. Beside the goals it keeps, per agent, what the keeper last gave it: the goal it received (as a hash) and the turn it went in at, and the idle period it was last nudged for.

A read, `-List` included, creates nothing and takes no lock. A state root or goals folder that is not there means no goals. One that is there must be private to you (on Unix owned by you at 0700, with no link; on Windows the goals folder's access list must be yours alone, and the state root must be a folder with no junction or link on its path), else the read is refused. A state root that is a file is refused by name. Only a folder or file that is not there means no goals: any other failure to look it up is refused, with the path and the system's error. The record is read as a regular file only. A write replaces it whole, so a read sees it before or after a change.

A record that holds a goal or address `goal` would refuse now (one an earlier version stored), or any key twice in one object, is refused whole: it is not listed and no change is written over it. The refusal names the file: remove that goal from it, or the file, then set the goal again. A change that would make it larger than 512 KB (524,288 bytes) is refused, so it always reads back; a record larger than that on disk is refused on every read and every change, a repeat of the same goal included. A success is on disk when it is answered.

`goal` finds your core by one raw `hello` on the core's own socket (or, on Windows, its named pipe), never through an hc command, so goals never cross to another core. A stopped core is refused (`the hc core is not running`) and stays stopped: hc commands such as `hc server status` start a core when none runs (measured), and `goal` runs none.

## How an agent gets it

The keeper gives each client its goal in its own form, through `terminal.send`, which waits while a person is typing at the agent's prompt and never types into a program that is waiting for an answer:

| Client | Set or replace | Clear | Met |
|---|---|---|---|
| Claude Code | `/goal <text>` (replaces the one before) | `/goal clear` | not seen by mux-agents |
| Copilot CLI | the text as a message: `Your goal: <text>` | nothing to clear | no signal |

A change reaches a running agent within a few seconds, in the order it was made, and each change once. A send that is held (a draft, a blocked program) is tried again later. A session goal reaches every managed agent of the core, agents started later included; it never reaches a kept shell, a terminal that runs no client, or an agent of another core.

**Met.** Claude Code marks a goal met in its own transcript and status line; hc carries no such signal (measured: a terminal's status, turn and title, no goal). So mux-agents never sees a goal met: `-List` shows set, delivered and the turn, never "met", and a met goal stays recorded until you clear it with `-Clear`.

**Copilot.** Copilot has no goal of its own (measured on 1.0.118): only an autopilot mode, started with `--mode autopilot` or switched with Shift+Tab, which continues up to a set number of times. It cannot read a goal, report one met, or clear one, and mux-agents cannot read which mode it is in. So a Copilot agent gets its goal as a message, `up -Client copilot -Goal` starts it with `--mode autopilot` (unless its own flags pick a mode), and the keeper's nudge is what keeps it working. `-Clear` only stops the nudges and removes the record; it cannot take Copilot out of autopilot.

## The keeper

`goal` starts one keeper per core, a hidden hc terminal of that core running `mux-agent goal-keeper <core id>`: no pane, no view, labelled `mux.role=goal-keeper`, named for its core. A second keeper of the same core finds the keeper lock held and exits at once.

While goals remain, the keeper follows the core's events and gives an idle agent one "continue toward your goal" nudge:

- only after the agent has sat idle at its prompt (idle or done) for 5 minutes;
- never while it is working or waiting for you, never over a person's draft;
- at most one per idle period (its turn and when its idle began).

The idle time is 5 minutes. To change it, set `MUX_AGENTS_GOAL_IDLE_MS` (a positive number of milliseconds) in the environment of the `goal` call that starts the keeper; any other value keeps 5 minutes. A keeper already running keeps the value it started with.

Right before each send it reads the record again under the record's lock and asks the core its id again, so a change made meanwhile, or another core on the same socket, sends nothing stale. The send itself runs with the lock released, since hc may hold it for up to a minute while a person types; right after it returns, the keeper reads the record again under the lock, and a goal replaced meanwhile is sent at once, in the same pass. So one older goal can arrive just before its replacement, never after it. Each version is recorded as received only once it was sent.

The keeper reaches its core only by raw calls on the core's socket or named pipe, never through hc commands. It ends when no goals remain (once every clear is given), when another core answers on its socket, or when its core has not answered for 30 seconds; while its core is down it waits and starts nothing. When it ends, its terminal is removed.
