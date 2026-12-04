import type { EngineInterface, CommandRunInput, SessionStartInput } from 'claude-code'

const NAME = 'mux-agents-accept-goal'
const SPEC = { name: NAME, description: 'This build only checks local support. No goal is changed.', isTerminalOnly: true } as const
export const RECEIVER_UNAVAILABLE = 'Goal delivery and activation are unavailable.'
export const RECEIVER_CHANGED = `Cannot confirm this is still the same local teammate. Reopen the check in this teammate’s own session. ${RECEIVER_UNAVAILABLE}`

// The older host's declarations omit session.info. Call it only after matching the full engine version.
type ReceiverHost = EngineInterface & { session: { info(): Promise<{ platform?: string; isHosted?: boolean; isWorkspaceRemote?: boolean }> } }
export type Receiver = { session: string; id: string; gen: string }

async function localCommands($: EngineInterface, registered: boolean): Promise<boolean> {
  const commands = await $.command.list()
  const goals = commands.filter(c => c.name === 'goal')
  if (goals.length !== 1 || goals[0]?.source !== 'builtin') return false
  const names = commands.filter(c => c.name === NAME)
  if (names.length || registered) {
    if (names.length !== 1 || names[0]?.source !== 'plugin' || names[0].plugin !== $.plugin.name) return false
  }
  return true
}

// Only local discovery, never an attestation. Do not write these observations to team state or the transcript.
async function localOwner($: ReceiverHost, registered?: Receiver): Promise<Receiver | undefined> {
  if ((await $.session.version()).version !== '2.1.332') return
  const info = await $.session.info()
  if (!['macos', 'linux', 'wsl'].includes(info.platform ?? '') || info.isHosted !== false || (info.isWorkspaceRemote ?? false) !== false) return
  if (await $.env.get('CLAUDE_CODE_REMOTE') === 'true' || !(await $.env.get('HC_TERMINAL_ID')) || await $.env.get('TMUX') || await $.env.get('RMUX')) return
  const surfaces = await $.session.surfaces()
  if (surfaces.length !== 1 || surfaces[0] !== 'terminal') return
  if (!await localCommands($, Boolean(registered))) return
  const session = await $.session.id()
  if (typeof session !== 'string' || !session || (registered && session !== registered.session)) return
  const r = await $.process.run(['sh', `${$.plugin.root}/scripts/mux-agent`, 'read', '-Count'], { timeoutMs: 10000 })
  if (r.exitCode !== 0 || r.isStdoutTruncated !== false || r.isStderrTruncated !== false) return
  const c = JSON.parse(r.stdout)
  if (c?.ok !== true || c.verb !== 'read' || c.member !== true || c.leader !== false ||
      typeof c.id !== 'string' || !/^[0-9a-f]{12}$/.test(c.id) || typeof c.gen !== 'string' || !/^[a-z0-9_-]{1,64}$/.test(c.gen)) return
  return { session, id: c.id, gen: c.gen }
}

// The registration owner is local to this load, never persisted or shared with senders.
export async function registerReceiver($: EngineInterface, e: SessionStartInput, isCurrent: () => boolean): Promise<Receiver | undefined> {
  if (e.isInteractive !== true || e.surface !== 'terminal') return
  try {
    const current = await localOwner($ as ReceiverHost)
    // A different plugin may have taken the name during the process read. Check the listing again before registering.
    if (!current || !isCurrent() || !await localCommands($, false)) return
    if (isCurrent() && (await $.command.register(SPEC)).command === NAME) return current
  } catch { /* No local command claimed. Other plugin features still start. */ }
}

export async function checkReceiver($: EngineInterface, e: CommandRunInput, owner: Receiver): Promise<string> {
  if (e.origin?.kind !== 'composer') return `Type the check in this teammate’s terminal. ${RECEIVER_UNAVAILABLE}`
  if (e.args !== '') return `This diagnostic takes no arguments. Run /${NAME} without an ID. ${RECEIVER_UNAVAILABLE}`
  try {
    const current = await localOwner($ as ReceiverHost, owner)
    if (current && current.id === owner.id && current.gen === owner.gen) {
      return `Local receiver command and built-in /goal found. Live receiver capability is not verified. ${RECEIVER_UNAVAILABLE}`
    }
  } catch { /* Missing, refused or malformed local observation. */ }
  return RECEIVER_CHANGED
}
