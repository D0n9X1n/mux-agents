import type { EngineInterface, ProcessRunResult } from 'claude-code'

const RESERVED_NAMES = ['parent', 'root', 'all', 'leader', 'children', 'team']
const PLATFORM = 'Goal offer refused. Could not verify the platform.'
const USAGE = 'Goal offer refused. Use /goal @member <condition> with a valid member name.'
export const UNCONFIRMED = 'Goal offer unconfirmed. Check with the recipient before offering again.'

function validCondition(s: string): boolean {
  if (!s || s.length > 2000 || s !== s.trim() || s.startsWith('@') || /^(clear|stop|off|reset|none|cancel)$/i.test(s)) return false
  if (/[\u0000-\u001f\u007f-\u009f\u2028\u2029\ud800-\udfff]/u.test(s)) return false
  // Each percent escape accounts for one UTF-8 byte; the remaining URI characters are ASCII.
  return encodeURIComponent(s).replace(/%[0-9A-F]{2}/g, 'x').length <= 2000
}

function receipt(ran: ProcessRunResult, target: string): string {
  if (ran.isStdoutTruncated !== false || ran.isStderrTruncated !== false || typeof ran.stdout !== 'string') return UNCONFIRMED
  const r = JSON.parse(ran.stdout)
  if (!r || typeof r !== 'object' || Array.isArray(r)) return UNCONFIRMED
  if (ran.exitCode === 0 && r.ok === true && !('code' in r) && !('check' in r) && r.verb === 'goal' && r.status === 'offered' && r.to === target &&
      typeof r.id === 'string' && /^[0-9a-f]{16}$/.test(r.id)) return `Offered to @${target} (ID: ${r.id}).`
  if (r.ok !== false || r.code !== ran.exitCode) return UNCONFIRMED
  if (r.verb === null && r.code === 1 && r.check === 'entry') return 'Goal offer refused. Install a mux-agent binary with goal offer support.'
  if (r.code !== 2) return UNCONFIRMED
  if (r.verb === null && r.check === 'usage') return 'Goal offer refused. Update mux-agent to a version that supports goal offers.'
  if (r.verb !== 'goal') return UNCONFIRMED
  switch (r.check) {
    case 'target': return 'Goal offer refused. Choose another available team member with a unique recipient name.'
    case 'team': return 'Goal offer refused. Open a session in the intended team.'
    case 'authority': return 'Goal offer refused. Send it from the team leader’s session.'
    case 'tagged': return 'Goal offer refused. mux-agent could not verify this session as a team member. Check which session you are using.'
    case 'unsupported': return 'Goal offers are unsupported here. No offer was confirmed.'
    case 'busy': return 'Goal offer busy. Check for an existing offer before trying again later.'
    default: return UNCONFIRMED
  }
}

export async function offerGoal($: EngineInterface, args: string, signal: AbortSignal): Promise<string> {
  const prefix = /^ *@([a-z][a-z0-9-]{0,23}) /u.exec(args)
  if (!prefix?.[1] || RESERVED_NAMES.includes(prefix[1])) return USAGE
  const target = prefix[1]
  const condition = args.slice(prefix[0].length)
  if (!validCondition(condition)) return 'Goal offer refused. Use one literal line of up to 2000 UTF-8 bytes, without outer whitespace, control characters, an initial @ or a reset command.'
  try {
    const { platform } = await $.session.info()
    if (platform === 'windows') return 'Goal offers are not supported on Windows.'
    if (platform !== 'macos' && platform !== 'linux' && platform !== 'wsl') return PLATFORM
  } catch {
    return PLATFORM
  }
  if (signal.aborted) return 'Goal offer cancelled.'
  try {
    const ran = await $.process.run(['sh', `${$.plugin.root}/scripts/mux-agent`, 'goal', target, '-Stdin'], { stdin: condition, timeoutMs: 10000 })
    return signal.aborted ? UNCONFIRMED : receipt(ran, target)
  } catch {
    return UNCONFIRMED
  }
}
