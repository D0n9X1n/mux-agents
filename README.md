<p align="center"><picture><source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/assets/icon/mux-agents-light.svg"><img src="https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/assets/icon/mux-agents.svg" width="128" height="128" alt="mux-agents icon"></picture></p>

# mux-agents

Start Claude Code and Copilot CLI agents in tmux or rmux panes, see what each is doing, message them and stop them.

<p align="center">
  <a href="https://github.com/D0n9X1n/mux-agents/actions/workflows/ci.yml"><img src="https://github.com/D0n9X1n/mux-agents/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/D0n9X1n/mux-agents/releases/latest"><img src="https://img.shields.io/github/v/release/D0n9X1n/mux-agents?color=34d399" alt="Release"></a>
  <a href="https://github.com/D0n9X1n/mux-agents/blob/main/LICENSE"><img src="https://img.shields.io/github/license/D0n9X1n/mux-agents?color=60a5fa" alt="License: MIT"></a>
  <a href="https://github.com/D0n9X1n/mux-agents/wiki/Usage#requirements"><img src="https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-8b95a7" alt="Platforms: macOS, Linux, Windows"></a>
  <a href="https://github.com/D0n9X1n/mux-agents/blob/main/Cargo.toml"><img src="https://img.shields.io/badge/rust-1.89%2B-dea584?logo=rust&amp;logoColor=white" alt="Rust 1.89+"></a>
  <br>
  <a href="https://github.com/tmux/tmux"><img src="https://img.shields.io/badge/tmux-3.2%2B-1bb91f" alt="tmux 3.2+"></a>
  <a href="https://github.com/D0n9X1n/mux-agents/wiki/Usage#requirements"><img src="https://img.shields.io/badge/rmux-0.10%2B-a78bfa" alt="rmux 0.10+"></a>
  <a href="https://github.com/D0n9X1n/mux-agents/wiki/Usage#requirements"><img src="https://img.shields.io/badge/herdr--core-0.1.21%2B-f59e0b" alt="herdr-core 0.1.21+"></a>
  <a href="https://github.com/D0n9X1n/mux-agents#quick-start"><img src="https://img.shields.io/badge/Claude%20Code-plugin-d97757" alt="Claude Code plugin"></a>
  <a href="https://github.com/D0n9X1n/mux-agents#quick-start"><img src="https://img.shields.io/badge/Copilot%20CLI-plugin-24292f?logo=githubcopilot&amp;logoColor=white" alt="Copilot CLI plugin"></a>
</p>

<p align="center"><img src="https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/assets/preview/mux-agents-preview.png" alt="tmux with your Claude Code chat on the left half, three helper agents stacked in the other half, and the side bar on the right: your chat as main, who needs you first, and a soft band on the agent you are looking at"></p>

## Features

- **Helpers in panes you can see.** Ask in your chat; choose once per session whether agents open as tabs or as panes beside you, and the side bar opens on its own.
- **They start with your context.** A same-client agent forks your conversation; any other agent starts from a brief you write.
- **Agents outlive their panes.** Each agent runs in its own terminal, apart from the pane you see: closing a view, killing the multiplexer server or rebooting does not end it, and `up` brings the team's views, side bar and agents back. `stop` ends an agent and everything it started; `resume` brings a stopped one back with its conversation; a failed one shows `recover` on the bar, and `resume` retries it (`-Fresh` starts a new conversation).
- **A live side bar.** The team as a tree: who needs you, who just finished, who is working and who is idle, as herdr shows it, with what each is doing right now; click one to jump to it.
- **Mailboxes, not keystrokes.** Agents report back through files; nothing ever types into another pane.
- **A team notebook.** Members share durable notes; each new member sees the newest titles at launch, and the others get one mail per new note.
- **Safe by default.** An agent never gets more than its caller already has; a refused spawn names the reason.
- **Fast and native.** One small Rust binary on macOS, Linux and Windows; `list` with six agents takes about 23 ms, and no PowerShell or .NET is needed.
- **Kept shells.** When `restore` or `up` brings an agent back after a crash, its old terminal stays open as a plain shell, so nothing you left there is lost. The side bar lists these under `kept shells` until you close one: select it, press Enter, then `y`. From a pane in the team's session, `mux-agent kept` lists them and `mux-agent kept -Close <address>` closes one. A closed shell never comes back.
- **tmux or rmux, and a board for any terminal.** tmux 3.2+ on macOS and Linux, rmux 0.10+ everywhere. `mux-agent board` lists every agent on your default herdr-core core, full screen and by who needs you, in any terminal; Enter takes one over, `p` watches it, `ctrl+\` comes back, and it writes nothing ([Board](https://github.com/D0n9X1n/mux-agents/wiki/Board)).

<table>
  <tr><td colspan="2"><img src="https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/assets/preview/mux-agents-board.png" alt="mux-agent board: the core id, live, and five agents ranked needs you, done, working, working, idle; a mux-agents member shows its name and team"></td></tr><tr>
    <td width="50%"><img src="https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/assets/preview/mux-agents-sidebar.png" alt="The side bar: the team tree with the leader, members and a member's own children, each in its own color with its state and age; a soft band marks the member on screen and a chevron the one picked with the keys"></td>
    <td width="50%"><img src="https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/assets/preview/mux-agents-list.png" alt="mux-agent list answering one JSON object: each agent's client, activity and current step, and a failed agent marked needsRecovery with the reason"></td>
  </tr>
  <tr>
    <td width="50%"><img src="https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/assets/preview/mux-agents-mail.png" alt="A member sends its report to the parent through a file, and the leader's read -Wait returns it with a teammate's notebook note and review"></td>
    <td width="50%"><img src="https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/assets/preview/mux-agents-safety.png" alt="A spawn four levels deep refused with check depth, the team's depth limit of 3, and exit 2"></td>
  </tr>
</table>

## Quick start

Install in Claude Code, Copilot CLI or both. The install carries prebuilt binaries for every platform, so there is nothing to build or download:

```sh
claude plugin marketplace add D0n9X1n/mux-agents && claude plugin install mux-agents@mux-agents
copilot plugin marketplace add D0n9X1n/mux-agents && copilot plugin install mux-agents@mux-agents
```

Terminal CLI only (Claude Code or Copilot CLI inside tmux or rmux); the desktop app and other non-terminal surfaces are skipped.

Requires herdr-core 0.1.21 or later, with `hc` (or `herdr-core`) on `PATH`: every agent runs in an hc terminal, so it keeps running when its pane closes.

Start the client inside tmux or rmux, then just ask: *"spawn a Copilot agent to review the diff, a Claude agent to write the parser tests, and open the side bar"*.

```sh
tmux                                   # or: rmux
claude --dangerously-skip-permissions  # or: copilot --allow-all
```

Upgrade with one line:
```sh
claude plugin marketplace update mux-agents && claude plugin update mux-agents@mux-agents
copilot plugin marketplace update mux-agents && copilot plugin update mux-agents@mux-agents
```

## Learn more

[Usage](https://github.com/D0n9X1n/mux-agents/wiki/Usage) (commands, side bar, safety checks, upgrades, troubleshooting) · [Wiki](https://github.com/D0n9X1n/mux-agents/wiki) (English · 简体中文) · [Releases](https://github.com/D0n9X1n/mux-agents/releases) · [Contributing](https://github.com/D0n9X1n/mux-agents/blob/main/CONTRIBUTING.md) · [Security](https://github.com/D0n9X1n/mux-agents/blob/main/SECURITY.md) · MIT
