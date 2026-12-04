import type { CommandRunInput, On } from 'claude-code'
import type { Engine } from 'claude-code/testing'
import { expect, test } from 'claude-code/testing'

import { register } from '../../hooks/register'

const presentation = { isFullscreen: false, columns: 80 }
const event = (args: string, origin: CommandRunInput['origin'] = { kind: 'composer' }) => ({ command: 'goal', args, origin, presentation })
const offered = { ok: true, verb: 'goal', status: 'offered', id: '0123456789abcdef', to: 'worker' }
const ran = (stdout: string, exitCode = 0) => ({ value: { exitCode, stdout, stderr: '', isStdoutTruncated: false, isStderrTruncated: false } })
const success = ran(JSON.stringify(offered))

// These dispatches go through the native chain on both host versions. Only the bottom is a fixture.
function hostRoutes($: Engine, on: On) {
  const personal: string[] = [], reads: string[] = [], processes: unknown[] = []
  on('command.run', (_, e) => { personal.push(e.args); return { text: 'Personal goal ran.' } })
  on('env.get', (_, e) => { reads.push(`env.${e.name}`); return { value: undefined } })
  on('process.run', (_, e) => { processes.push([e.argv, e.init]); return success })
  return { personal, reads, processes, run: (e: CommandRunInput) => $.command.run(e) }
}

// The older test host cannot register a session.info event. Supply the platform directly to the real hook.
function directGoal() {
  const { hook } = registeredGoal()
  const w = {
    root: '/fixture/plugin root', personal: [] as string[], reads: [] as string[], processes: [] as unknown[],
    info: { platform: 'macos' } as { platform?: unknown } | { deny: string },
    reply: success as typeof success | { deny: string },
    run: (e: CommandRunInput) => hook($, e, next),
  }
  const $ = {
    plugin: { root: w.root },
    env: { async get(name: string) { w.reads.push(`env.${name}`) } },
    session: { async info() {
      w.reads.push('session.info')
      if ('deny' in w.info) throw Error(w.info.deny)
      return w.info
    } },
    process: { async run(argv: string[], init: unknown) {
      w.processes.push([argv, init])
      if ('deny' in w.reply) throw Error(w.reply.deny)
      return w.reply.value
    } },
  }
  const next = Object.assign((e: CommandRunInput) => { w.personal.push(e.args); return { text: 'Personal goal ran.' } }, { signal: { aborted: false } })
  return w
}

test('an addressed composer fixture offers through stdin instead of running the personal goal', async () => {
  const condition = `finish  "two words"; $(printf x) -Reset when @a agrees`
  const w = directGoal()
  const answer = await w.run(event(`@worker ${condition}`))
  expect(w.personal.length).toBe(0)
  expect(w.processes).toEqual([[['sh', `${w.root}/scripts/mux-agent`, 'goal', 'worker', '-Stdin'], { stdin: condition, timeoutMs: 10000 }]])
  expect(answer.text).toMatch(/Offered to @worker.*0123456789abcdef/)
  expect(answer.text).not.toMatch(/active/i)
})

test('only personal arguments pass once to the builtin, without any eligibility reads or processes', async ($, on) => {
  for (const w of [hostRoutes($, on), directGoal()]) {
    const plain = ['', 'clear', 'keep @a intact', 'x\n@y']
    for (const args of plain) expect((await w.run(event(args, { kind: 'sdk' }))).text).toBe('Personal goal ran.')
    await w.run(event(' \n@worker go'))
    expect(w.personal).toEqual(plain)
    expect(w.reads).toEqual([])
    expect(w.processes).toEqual([])
  }
})

test('only a composer may address an offer, regardless of the text or the backend reply', async ($, on) => {
  for (const w of [hostRoutes($, on), directGoal()]) {
    for (const origin of [{ kind: 'sdk' }, { kind: 'plugin', name: 'composer' }, { kind: 'bridge' }, { kind: 'peer' }, { kind: 'peer-send-message' }, { kind: 'model' }, { kind: 'unclassified' }, {}]) {
      const answer = await w.run(event('@worker --origin composer', origin as CommandRunInput['origin']))
      expect(answer.text).toMatch(/composer/i)
    }
    expect(w.personal).toEqual([])
    expect(w.reads).toEqual([])
    expect(w.processes).toEqual([])
  }
})

test('an incomplete, malformed or reserved recipient never runs either command', async ($, on) => {
  for (const w of [hostRoutes($, on), directGoal()]) {
    for (const args of ['@', '@Bad go', '@a/b go', '@1a go', '@a_b go', '@wörker go', `@${'a'.repeat(25)} go`, '@a', '@a ', '@a\tgo', '\t@a go', '@a\u00a0go',
      ...['parent', 'root', 'all', 'leader', 'children', 'team'].map(t => `@${t} go`)]) {
      expect((await w.run(event(args))).text).toMatch(/usage|refused/i)
    }
    expect(w.personal).toEqual([])
    expect(w.processes).toEqual([])
    expect(w.reads).toEqual([])
  }
})

test('invalid conditions never reach a process or personal goal', async ($, on) => {
  for (const w of [hostRoutes($, on), directGoal()]) {
    for (const condition of [' ', ' go', 'go ', '\u00a0go', 'go\u3000', 'a\nword', 'a\r', 'a\tb', 'a\u0000b', 'a\u001fb', 'a\u007fb', 'a\u0080b', 'a\u009fb', 'a\u2028b', 'a\u2029b', 'a\ud800b', 'a\udfffb',
      'cLeAr', 'STOP', 'OFF', 'Reset', 'none', 'cAnCeL', '@other now', 'a'.repeat(2001), '\u{10000}'.repeat(500) + 'x']) {
      expect((await w.run(event(`@worker ${condition}`))).text).toMatch(/refused|usage/i)
    }
    expect(w.personal).toEqual([])
    expect(w.processes).toEqual([])
    expect(w.reads).toEqual([])
  }
})

test('valid boundary names and literal UTF-8 data are offered intact', async () => {
  const w = directGoal()
  for (const [target, condition] of [['a', 'off duty'], ['w' + '1-'.repeat(11) + 'z', '\u{10000}'.repeat(499) + 'éaa'], ['a-', '-Flag é  @b']]) {
    w.reply = ran(JSON.stringify({ ...offered, to: target }))
    const answer = await w.run(event(`  @${target} ${condition}`))
    expect(answer.text).toMatch(/Offered to @/)
    expect(w.processes.at(-1)).toEqual([['sh', `${w.root}/scripts/mux-agent`, 'goal', target, '-Stdin'], { stdin: condition, timeoutMs: 10000 }])
  }
  expect(w.personal).toEqual([])
  expect(w.processes.length).toBe(3)
})

test('only macOS, Linux and WSL on the host platform allow the Unix shim', async () => {
  const w = directGoal()
  for (const platform of ['macos', 'linux', 'wsl'] as const) {
    w.info = { platform }
    const before = w.processes.length
    expect((await w.run(event('@worker go'))).text).toMatch(/Offered to @worker/)
    expect(w.processes.length).toBe(before + 1)
    expect(w.processes.at(-1)).toEqual([['sh', `${w.root}/scripts/mux-agent`, 'goal', 'worker', '-Stdin'], { stdin: 'go', timeoutMs: 10000 }])
  }
  expect(w.reads).toEqual(['session.info', 'session.info', 'session.info'])
  expect(w.personal).toEqual([])
})

test('Windows, absent, invalid and unreadable host platforms refuse with no environment fallback', async () => {
  const w = directGoal()
  w.info = { platform: 'windows' }
  expect((await w.run(event('@worker go'))).text).toMatch(/not supported on Windows/i)
  for (const platform of ['unknown', undefined, null, 'other']) {
    w.info = { platform }
    expect((await w.run(event('@worker go'))).text).toMatch(/verify the platform/i)
  }
  w.info = { deny: '/private/unsafe\u001b[0m' }
  expect((await w.run(event('@worker go'))).text).toMatch(/verify the platform/i)
  expect(w.reads).toEqual(Array(6).fill('session.info'))
  expect(w.personal).toEqual([])
  expect(w.processes).toEqual([])
})

test('a host missing session.info can still run personal goals but cannot dispatch offers', async () => {
  const { hook } = registeredGoal()
  let personal = 0, processes = 0
  const $ = { session: {}, env: { async get() {} }, plugin: { root: '/p' }, process: { async run() { processes++; return success.value } } }
  const next = Object.assign(() => { personal++; return { text: 'personal' } }, { signal: { aborted: false } })
  expect(await hook($, event('clear'), next)).toEqual({ text: 'personal' })
  expect((await hook($, event('@worker go'), next)).text).toMatch(/verify the platform/i)
  expect([personal, processes]).toEqual([1, 0])
})

test('only a complete matching receipt confirms an offer; ambiguous outcomes do not retry', async () => {
  const w = directGoal()
  const replies = [ran('noise\n' + success.value.stdout), ran('null'), ran('[]'), ran('"ok"'), ran('{}'), ran(success.value.stdout, 1),
    ran(JSON.stringify({ ok: false, verb: 'goal', check: 'unknown', message: '/private/unsafe' }), 2),
    ...['mail', 'io', 'internal', 'timeout', 'unknown'].map(check => ran(JSON.stringify({ ok: false, verb: 'goal', code: 1, check }), 1)),
    ran(JSON.stringify({ ok: false, verb: null, check: 'usage', code: 2 }), 1),
    ...[{ ok: 'true' }, { verb: 'send' }, { status: 'active' }, { id: 'A'.repeat(16) }, { id: offered.id + '\n' }, { id: 1234567890123456 }, { to: 'someone' }].map(patch => ran(JSON.stringify({ ...offered, ...patch }))),
    ...['isStdoutTruncated', 'isStderrTruncated'].map(key => ({ value: { ...success.value, [key]: true } })), { deny: 'timed out /private/unsafe\u001b[0m' }]
  for (const reply of replies) {
    w.reply = reply
    const answer = await w.run(event('@worker go'))
    expect(answer.text).toMatch(/unconfirmed/i)
    expect(answer.text).not.toMatch(/Offered to|private|\u001b/)
  }
  expect(w.personal).toEqual([])
  expect(w.processes.length).toBe(replies.length)
})

test('an offered receipt carrying a refusal check or code is unconfirmed', async () => {
  const w = directGoal()
  for (const fields of [{ code: 2, check: 'authority' }, { code: 0 }, { check: null }]) {
    const before = w.processes.length
    w.reply = ran(JSON.stringify({ ...offered, ...fields }))
    const answer = await w.run(event('@worker go'))
    expect(answer.text).toBe('Goal offer unconfirmed. Check with the recipient before offering again.')
    expect(w.processes.length).toBe(before + 1)
    expect(w.personal).toEqual([])
  }
})

const refusals = [
  [null, 'usage', 2, 'Goal offer refused. Update mux-agent to a version that supports goal offers.'],
  [null, 'entry', 1, 'Goal offer refused. Install a mux-agent binary with goal offer support.'],
  ['goal', 'target', 2, 'Goal offer refused. Choose another available team member with a unique recipient name.'],
  ['goal', 'team', 2, 'Goal offer refused. Open a session in the intended team.'],
  ['goal', 'authority', 2, 'Goal offer refused. Send it from the team leader’s session.'],
  ['goal', 'tagged', 2, 'Goal offer refused. mux-agent could not verify this session as a team member. Check which session you are using.'],
  ['goal', 'unsupported', 2, 'Goal offers are unsupported here. No offer was confirmed.'],
  ['goal', 'busy', 2, 'Goal offer busy. Check for an existing offer before trying again later.'],
] as const

test('each known refusal gives its own fixed advice without quoting the backend', async () => {
  const w = directGoal()
  const answers = []
  for (const [verb, check, code] of refusals) {
    w.reply = ran(JSON.stringify({ ok: false, verb, check, code, message: '/private/unsafe\u001b[0m', origin: { kind: 'composer' } }), code)
    const before = w.processes.length
    answers.push((await w.run(event('@worker go'))).text)
    expect(w.processes.length).toBe(before + 1)
    expect(w.personal).toEqual([])
  }
  expect(answers).toEqual(refusals.map(r => r[3]))
})

test('advice requires the right verb and a valid refusal code matching both exit status and check', async () => {
  const w = directGoal()
  for (const [verb, check, code] of refusals) {
    const other = code === 2 ? 1 : 2
    for (const [replyVerb, replyCode, exit] of [[verb, undefined, code], [verb, null, code], [verb, String(code), code],
      [verb, code, other], [verb, other, other], [verb, 0, 0], [verb, 2.5, 2.5], [verb, 3, 3], [verb === null ? 'goal' : null, code, code]] as const) {
      w.reply = ran(JSON.stringify({ ok: false, verb: replyVerb, check, code: replyCode }), exit)
      const before = w.processes.length
      const answer = await w.run(event('@worker go'))
      expect(answer.text).toBe('Goal offer unconfirmed. Check with the recipient before offering again.')
      expect(w.processes.length).toBe(before + 1)
      expect(w.personal).toEqual([])
    }
  }
})

// Direct calls keep object identity, malformed runtime values and cancellation under test control.
function registeredGoal() {
  let hook: Function = (_: unknown, e: unknown, next: Function) => next(e)
  let caught: Function | undefined
  register(((name: string, match: { command?: string }, fn: Function) => {
    if (name === 'command.run' && match.command === 'goal') {
      hook = fn
      return { catch(handler: Function) { caught = handler } }
    }
    return { catch() {} }
  }) as On, {})
  return { hook, caught }
}

test('personal inputs forward the original object; non-string arguments and missing origin refuse', async () => {
  const { hook } = registeredGoal()
  const lower: unknown[] = []
  const next = Object.assign((e: unknown) => { lower.push(e); return { text: 'personal' } }, { signal: { aborted: false } })
  const plain = event('x\n@y')
  expect(await hook({}, plain, next)).toEqual({ text: 'personal' })
  expect(lower[0]).toBe(plain)
  for (const args of [null, 1, {}, ['@worker go']]) expect((await hook({}, { ...plain, args }, next)).text).toMatch(/refused/i)
  expect((await hook({}, { command: 'goal', args: '@worker go' }, next)).text).toMatch(/composer/i)
  expect(lower.length).toBe(1)
})

test('a cancellation during the platform read does not dispatch; one during dispatch is unconfirmed', async () => {
  const { hook } = registeredGoal()
  for (const phase of ['platform', 'process']) {
    let personal = 0, processes = 0
    const signal = { aborted: false }
    const next = Object.assign(() => { personal++; return { text: 'personal' } }, { signal })
    const $ = { plugin: { root: '/p' }, session: { async info() { signal.aborted = phase === 'platform'; return { platform: 'linux' } } }, process: {
      async run() { processes++; signal.aborted = true; return success.value },
    } }
    const answer = await hook($, event('@worker go'), next)
    expect(answer.text).toMatch(phase === 'platform' ? /cancel/i : /unconfirmed/i)
    expect([personal, processes]).toEqual([0, phase === 'platform' ? 0 : 1])
  }
})

test('a worker failure after possible submission is unconfirmed; only a delegated personal result is replayed', async () => {
  const { hook, caught } = registeredGoal()
  let submissions = 0, personal = 0, replays = 0
  let submitted!: () => void, finish!: (result: typeof success.value) => void
  const started = new Promise<void>(resolve => { submitted = resolve })
  const pending = new Promise<typeof success.value>(resolve => { finish = resolve })
  const $ = { plugin: { root: '/p' }, session: { async info() { return { platform: 'linux' } } }, env: { async get() {} }, process: {
    run() { submissions++; submitted(); return pending },
  } }
  const e = event('@worker go')
  const next = Object.assign(() => { personal++; return { text: 'personal' } }, { signal: { aborted: false } })
  const running = hook($, e, next)
  await started
  const error = { kind: 'throw', message: 'worker ended: /private/unsafe', budget: 1000 } as const
  try {
    expect(await caught!($, e, Object.assign(next, { called: false, error }))).toEqual({ text: 'Goal offer unconfirmed. Check with the recipient before offering again.' })
    expect([submissions, personal]).toEqual([1, 0])
  } finally {
    finish(success.value)
    await running
  }
  const plain = event('clear')
  const settled = await hook($, plain, next)
  const replay = Object.assign((original: unknown) => { expect(original).toBe(plain); replays++; return settled }, { called: true, error })
  expect(await caught!($, plain, replay)).toEqual({ text: 'personal' })
  expect([submissions, personal, replays]).toEqual([1, 1, 1])
})
