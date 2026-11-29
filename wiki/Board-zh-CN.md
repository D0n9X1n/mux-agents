# 面板

[English](Board)

`mux-agent board` 是一个全屏、实时的列表，列出你默认 herdr-core 核心上的代理，顺序与 Herdr 相同：最需要你的在前。它可以在任何终端中运行（tmux、rmux、herdr 终端或普通终端），并且不写入任何东西：不写标签、不建窗格、不改团队状态。按 Enter 接管一个代理，按 `ctrl+\` 回来。

<p align="center"><img src="https://raw.githubusercontent.com/D0n9X1n/mux-agents/main/assets/preview/mux-agents-board.png" alt="面板：标题行显示核心 id、live 和各状态数量；五个代理按需要你、完成、工作中、工作中、空闲排列，第一个被选中；mux-agents 团队的成员显示其名字和团队；底部是按键提示行"></p>

## 显示什么

| 部分 | 含义 |
|---|---|
| 标题行 | 核心的 id（前 8 个字符），`live`、`connecting` 或 `feed down <age> (<why>)`，以及各状态的代理数量 |
| 一条提示 | 被拒绝的按键、接管回来后的 `feed lost <n> s while you were away`，或核心 id 与之前不同时的 `the core changed` |
| 每个代理一行 | 它的状态、名字、客户端、状态改变至今多久、文件夹的最后两级；mux-agents 成员还显示 `[mux <name> · <team>]` |
| 最后一行 | 按键 |

从未报告过状态（OSC 7501）的终端不是代理，不会列出；已结束的终端会离开列表。

| 状态 | 何时 |
|---|---|
| needs you（需要你） | 代理报告 `blocked` 或 `error` |
| done（完成） | 它完成了一个你还没看过的回合：`turn` 超过 `herdr.seen`，或超过你上次在本面板上从它回来时的回合 |
| working（工作中） | 它报告 `working` |
| idle（空闲） | 其他情况 |

排序是 `herdr.pinned` 在前，然后依次是需要你、完成、工作中和空闲，状态改变越新越靠前。代理开始需要你时，面板让终端响铃一次；面板启动时已经处于的状态不会响铃。

## 按键

| 按键 | 作用 |
|---|---|
| `↑` `↓`、`k` `j` | 移动 |
| `g` `G` | 第一行、最后一行 |
| `n` `N` | 下一个、上一个需要你的代理 |
| Enter | 接管该代理（`hc attach <id> --history 2000`）；`ctrl+\` 回来 |
| `p` | 只观看（`--observe`）：你的按键不会到达它；`ctrl+\` 回来 |
| `?` | 按键说明 |
| `q`、Esc | 退出（Esc 会先关闭按键说明） |

紧接在 Enter 或 `p` 之后输入的按键，以及你按 `ctrl+\` 回来时仍在等待的按键，都会被丢弃：它们不会误到达面板或代理。接管被杀掉（例如从外部关闭）时会回到面板；代理继续运行。

## 事件流中断时

面板跟随 `hc events --json`：先是一个快照，然后是每一次变化，每条一行。没有核心在运行时它会启动核心（有时限的 `hc server start`），并在事件流不可信时丢弃并重建列表：编号出现缺口、收到 `missed` 通知、事件流结束，或 35 秒没有任何消息（核心每 15 秒发送一次心跳）。事件流中断期间各行变灰，Enter 和 `p` 会被拒绝；面板每秒重试一次，在你接管代理期间也是如此，并在你回来时告诉你中断了多久。

事件流以 `mux-agent feed-guard -- hc events --json` 运行：不管面板以何种方式退出，守护进程都会结束 `hc events`；`hc events` 结束时守护进程也会立刻退出。在 Windows 上二者都在一个关闭即终止的作业对象中启动。

## 哪个核心

面板只显示 `default` 核心：面板发出的每个 hc 调用都会去掉继承来的所有 `HC_*` 变量，所以在命名会话的窗格中启动的面板显示的仍是 `default`。
