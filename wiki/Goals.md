# Goals

[简体中文](Goals-zh-CN)

A goal is a standing instruction an agent keeps working toward until it is met or you clear it. You can give one to a single agent, or to every agent of your herdr-core core (the session goal), at any time, while they run.

**Not delivered yet.** In this release `goal` only records: no agent is told its goal until the goal keeper runs, which comes next. Every change answers `recorded; delivered when the goal keeper runs`.

## Set, replace, clear, list

| Command | What it does |
|---|---|
| `goal <address> "<text>"` | sets or replaces one agent's goal |
| `goal -Session "<text>"` | sets or replaces the session goal, for every agent on your core that has no goal of its own |
| `goal -Clear <address>` | ends one agent's goal |
| `goal -Clear -Session` | ends the session goal; every agent goal stays |
| `goal -Clear -All` | ends the session goal and every agent goal |
| `goal -List` | shows the session goal and each agent goal |

An agent's own goal wins over the session goal. A goal is one line of text, at most 4000 characters as Claude Code counts them (UTF-16 units), and not one of Claude Code's own clear words (`clear`, `stop`, `off`, `reset`, `none`, `cancel`), which it would read as a clear. Only you change goals: an agent's call, a managed member's included, is refused; anyone may list them. Managed members may have goals; nothing is ever killed.

## Where it is kept

Each core has one goals record, `<state root>/goals/<core id>.json` (the id in lowercase), changed only under that record's lock (on Windows a lock file in the goals folder, shared by every logon session of your account): read, changed, written durably. A read, `-List` included, is refused unless the state root and the goals folder are private to you; the record is read as a regular file only. A read takes no lock and makes nothing: no goals folder means no goals, and a write replaces the record whole, so a read sees it before or after a change. Only a folder or file that is not there means no goals: any other failure to look it up is refused, with the path and the system's error. A record that holds a goal or address `goal` would refuse now (one an earlier version stored), or one address twice, is refused whole: it is not listed and no change is written over it. The refusal names the file: remove that goal from it, or the file, then set the goal again. A change that would make it larger than 512 KB (524,288 bytes) is refused, so it always reads back; a record larger than that on disk is refused on every read and every change, a repeat of the same goal included, and the refusal names the file. A success is on disk when it is answered, a repeat of the same goal included. `-List` reads it. The core is the one `hc server status` reports for you, so goals never cross to another core.

## How an agent will get it

The goal keeper will give each client its goal in its own goal form, from the record, through `hc send`, which waits while a person is typing at the agent's prompt:

| Client | Set or replace | Clear | Met |
|---|---|---|---|
| Claude Code | `/goal <text>` (replaces the one before) | `/goal clear` | Claude Code reports "Goal achieved" itself |
| Copilot CLI | the text as an ordinary message | nothing to clear | no signal |

Copilot has no goal of its own (measured on 1.0.118): only an autopilot mode, started with `--mode autopilot` or switched with Shift+Tab, which continues up to a set number of times. It cannot read a goal, report one met, or clear one, and mux-agents cannot read which mode it is in. So a Copilot agent gets its goal as a message, and the keeper's nudge is what keeps it working; `-Clear` only stops the nudges and removes the record. Until the keeper runs, nothing keeps a Copilot agent working past its own autopilot.

## The keeper

The keeper is not running yet: this release only records goals. Its rules are fixed and tested:

While goals remain, one keeper per core follows the core's events and gives an idle agent one "continue toward your goal" nudge:

- only after the agent has sat idle at its prompt (idle or done) for 5 minutes;
- never while it is working or waiting for you, never over a person's draft;
- at most one per idle period (its turn and when its idle began).

The keeper reaches its core only by a raw connect to the core's socket, never through hc commands that start a core (`server status`, `server start`, `events` start one when none runs; measured). A stopped core refuses that connect and nothing starts: the keeper waits, then ends. It also ends when no goals remain.
