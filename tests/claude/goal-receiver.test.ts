import type { On } from 'claude-code'
import { expect, mock, test } from 'claude-code/testing'

import { register } from '../../hooks/register'
import { reset } from '../../hooks/deliver'

const command = 'mux-agents-accept-goal'
const builtin = { name: 'goal', source: 'builtin' }
const own = { name: command, source: 'plugin', plugin: 'mux-agents' }
const member = { ok: true, verb: 'read', member: true, leader: false, id: '0123456789ab', gen: '0' }
const unavailable = 'Goal delivery and activation are unavailable.'
const discovered = `Local receiver command and built-in /goal found. Live receiver capability is not verified. ${unavailable}`
const changed = `Cannot confirm this is still the same local teammate. Reopen the check in this teammate’s own session. ${unavailable}`
const countCall = [['sh', '/plugin/scripts/mux-agent', 'read', '-Count'], { timeoutMs: 10000 }]

// Exercise the installed callbacks without registering new API events on the older test engine.
function receiver(on: On) {
  const clock = mock.clock(on)
  const w = {
    info: { platform: 'macos', isHosted: false, isWorkspaceRemote: false } as Record<string, unknown>,
    version: '2.1.332', surfaces: ['terminal'], session: 'first', env: { HC_TERMINAL_ID: 'here', MUX_AGENTS_WAKE: '0' } as Record<string, string>,
    commands: [builtin] as { name: string; source: string; plugin?: string }[], registered: [] as string[], specs: [] as object[],
    result: command as string | undefined, processes: [] as unknown[], actions: [] as string[],
    count: { exitCode: 0, stdout: JSON.stringify(member), stderr: '', isStdoutTruncated: false, isStderrTruncated: false },
  }
  const $ = {
    plugin: { name: 'mux-agents', root: '/plugin' }, env: { async get(key: string) { return w.env[key] } },
    session: { async info() { return w.info }, async id() { return w.session }, async version() { return { version: w.version } }, async surfaces() { return w.surfaces } },
    command: {
      async list() { return w.commands }, async register(spec: { name: string }) {
        w.registered.push(spec.name)
        if (spec.name !== command) return { command: spec.name }
        w.specs.push(spec)
        if (w.result === undefined) throw Error('registration refused')
        if (w.result === command) w.commands = [...w.commands.filter(c => c.name !== command), own]
        return { command: w.result }
      }, async run() { w.actions.push('command.run') },
    },
    clock: { every(ms: number) { w.actions.push(`mail timer ${ms}`); return { cancel() {} } } },
    process: { async run(argv: string[], init: unknown) { w.processes.push([argv, init]); return w.count } },
  }
  function load() {
    const hooks = new Map<string, Function>(), catches = new Map<string, Function>()
    register(((name: string, match: Function | { command?: string }, fn?: Function) => {
      const key = typeof match === 'function' ? name : `${name}:${match.command}`
      hooks.set(key, typeof match === 'function' ? match : fn!)
      return { catch(f: Function) { catches.set(key, f) } }
    }) as On, {})
    const begin = (isInteractive = true, surface: string | null = 'terminal') => hooks.get('session.start')!($, { isInteractive, surface }, () => ({ cwd: '/' }))
    const settle = () => clock.settle()
    return {
      begin, settle, async start(isInteractive = true, surface: string | null = 'terminal') {
        const result = await begin(isInteractive, surface)
        await settle()
        return result
      },
      failed: (called: boolean) => {
        const fallback = catches.get(`command.run:${command}`)
        const next = Object.assign(() => ({ text: 'Delegated result.' }), { called })
        return fallback ? fallback($, {}, next) : next()
      },
      check: (kind = 'composer', args = '') => {
        const hook = hooks.get(`command.run:${command}`)
        return hook ? hook($, { command, origin: { kind }, args }, () => ({ text: 'Not handled by this load.' })) : { text: 'Not handled by this load.' }
      },
    }
  }
  return { w, $, load, ...load() }
}

for (const platform of ['macos', 'linux', 'wsl']) {
  test(`on ${platform} the diagnostic advertises only local support, then rechecks the same member read-only`, async (_, on) => {
    const { w, start, check } = receiver(on)
    w.info.platform = platform
    await start()
    expect(w.specs).toEqual([{ name: command, description: 'This build only checks local support. No goal is changed.', isTerminalOnly: true }])
    expect(w.processes.length).toBeGreaterThan(0)
    for (const call of w.processes) expect(call).toEqual(countCall)
    w.processes.length = 0
    expect(await check()).toEqual({ text: discovered })
    expect(w.processes).toEqual([countCall])
    expect(w.actions).toEqual([])
  })
}

test('a command argument gets diagnostic usage without echoing the argument or invoking anything', async (_, on) => {
  const { w, start, check } = receiver(on)
  await start()
  w.processes.length = 0
  expect(await check('composer', 'private-input')).toEqual({ text: `This diagnostic takes no arguments. Run /mux-agents-accept-goal without an ID. ${unavailable}` })
  expect(w.processes).toEqual([])
  expect(w.actions).toEqual([])
})

test('discovery rejects unsupported hosts, non-HC sessions and ambiguous commands before registration', async (_, on) => {
  const { w, start } = receiver(on)
  await start()
  expect(w.registered).toContain(command)
  for (const change of [
    (x: typeof w) => { x.info.platform = 'windows' }, x => { delete x.info.platform }, x => { x.version = '2.1.325' }, x => { x.version += '-dev' },
    x => { x.info.isHosted = true }, x => { x.info.isWorkspaceRemote = true }, x => { x.env.CLAUDE_CODE_REMOTE = 'true' },
    x => { x.surfaces = [] }, x => { x.surfaces = ['terminal', 'mobile'] }, x => { x.surfaces = ['desktop'] },
    x => { delete x.env.HC_TERMINAL_ID }, x => { x.env.TMUX = 'attached' }, x => { x.env.RMUX = 'attached' },
    x => { x.commands = [] }, x => { x.commands = [{ ...builtin, source: 'user' }] }, x => { x.commands.push({ ...builtin, source: 'plugin' }) },
    x => { x.commands.push({ ...own, plugin: 'other' }) }, x => { x.count.stdout = JSON.stringify({ ...member, member: false }) },
    x => { x.count.stdout = JSON.stringify({ ...member, leader: true }) },
  ] as ((x: typeof w) => void)[]) {
    const r = receiver(on)
    change(r.w)
    await r.start()
    expect(r.w.registered.includes(command)).toBe(false)
    expect(r.w.actions).toEqual([])
  }
  for (const [interactive, surface] of [[false, 'terminal'], [true, null]] as const) {
    const r = receiver(on)
    await r.start(interactive, surface)
    expect(r.w.registered.includes(command)).toBe(false)
  }
})

test('a failed or mismatched registration never serves the receiver command, even when the name is listed', async (_, on) => {
  for (const result of [undefined, 'different-command']) {
    const { w, start, check } = receiver(on)
    w.result = result
    w.commands.push(own)
    await start()
    expect(w.registered).toContain(command)
    w.processes.length = 0
    expect((await check()).text).toBe('Not handled by this load.')
    expect(w.processes).toEqual([])
    expect(w.actions).toEqual([])
  }
})

test('the self-check rejects non-composer input and changed local observations before a process', async (_, on) => {
  for (const change of [
    (x: ReturnType<typeof receiver>['w']) => { x.surfaces = [] }, x => { x.info.isWorkspaceRemote = true }, x => { x.version = '2.1.333' },
    x => { x.commands = [own] }, x => { x.commands = [builtin, { ...own, plugin: 'other' }] }, x => { x.session = 'second' },
  ] as ((x: ReturnType<typeof receiver>['w']) => void)[]) {
    const { w, start, check } = receiver(on)
    await start()
    w.processes.length = 0
    for (const origin of ['sdk', 'plugin', 'bridge', 'model']) expect(await check(origin)).toEqual({ text: `Type the check in this teammate’s terminal. ${unavailable}` })
    change(w)
    const { text } = await check()
    expect(text).toBe(changed)
    expect(w.processes).toEqual([])
    expect(w.actions).toEqual([])
  }
})

test('only the same member and generation may report local discovery; no discovery survives a new load', async (_, on) => {
  const { w, start, check, load } = receiver(on)
  await start()
  expect((await load().check()).text).toBe('Not handled by this load.')
  for (const patch of [
    { stdout: JSON.stringify({ ...member, gen: '1' }) }, { stdout: JSON.stringify({ ...member, id: '0123456789ac' }) },
    { stdout: JSON.stringify({ ...member, member: false }) }, { stdout: JSON.stringify({ ...member, verb: 'goal' }) },
    { stdout: 'malformed-private-data' }, { exitCode: 2 }, { isStdoutTruncated: true }, { isStderrTruncated: true },
  ]) {
    w.count = { ...w.count, stdout: JSON.stringify(member), exitCode: 0, isStdoutTruncated: false, isStderrTruncated: false, ...patch }
    const { text } = await check()
    expect(text).toBe(changed)
  }
  expect(w.actions).toEqual([])
})

test('a failed self-check cannot fall through to a lower command; an already delegated result is preserved', async (_, on) => {
  const { w, start, failed } = receiver(on)
  await start()
  w.processes.length = 0
  expect(await failed(false)).toEqual({ text: unavailable })
  expect(await failed(true)).toEqual({ text: 'Delegated result.' })
  expect(w.actions).toEqual([])
  expect(w.processes).toEqual([])
})

// Hold one operation after capturing its answer; later calls can complete before this one does.
function holdNext<A extends unknown[], T>(operation: (...args: A) => Promise<T>) {
  let entered!: () => void, release!: () => void, first = true
  const holding = new Promise<void>(resolve => { entered = resolve })
  const wait = new Promise<void>(resolve => { release = resolve })
  return { holding, release, call: async (...args: A) => {
    if (!first) return operation(...args)
    first = false
    const answer = await operation(...args)
    entered()
    await wait
    return answer
  } }
}

test('a receiver name taken while its member read is pending is left with the new owner', async (_, on) => {
  const { w, $, start, begin, settle, check } = receiver(on)
  await start()
  w.registered.length = 0
  const old = holdNext($.process.run)
  $.process.run = old.call
  const started = begin()
  await old.holding
  w.commands = [builtin, { ...own, plugin: 'other' }]
  old.release()
  await started
  await settle()
  expect(w.registered.includes(command)).toBe(false)
  expect(w.commands).toEqual([builtin, { ...own, plugin: 'other' }])
  expect(await check()).toEqual({ text: 'Not handled by this load.' })
})

test('a registration already sent before a newer start cannot replace its owner when its answer arrives', async (_, on) => {
  const { w, $, start, begin, check, settle } = receiver(on)
  const register = $.command.register
  const old = holdNext(register)
  $.command.register = spec => spec.name === command ? old.call(spec) : register(spec)
  const started = begin()
  await old.holding
  try {
    w.session = 'successor'
    await start()
    expect(await check()).toEqual({ text: discovered })
  } finally { old.release() }
  await started
  await settle()
  expect(await check()).toEqual({ text: discovered })
})

test('a read-only check already waiting on its count cannot report discovery for a superseded start', async (_, on) => {
  const { w, $, start, check } = receiver(on)
  await start()
  const old = holdNext($.process.run)
  $.process.run = old.call
  const answer = check()
  await old.holding
  try {
    w.session = 'successor'
    await start()
  } finally { old.release() }
  expect(await answer).toEqual({ text: changed })
  expect(await check()).toEqual({ text: discovered })
})

test('a held receiver count neither blocks mail and session.start nor registers over a later start', async (_, on) => {
  const { w, $, start, begin, check, settle } = receiver(on)
  await start() // Populate only the board's membership cache before holding the independent receiver check.
  reset()
  delete w.env.MUX_AGENTS_WAKE
  const old = holdNext($.process.run)
  $.process.run = old.call
  w.registered.length = 0
  let result: unknown
  const pending = begin().then((r: unknown) => { result = r })
  try {
    await old.holding
    expect(w.processes.at(-1)).toEqual(countCall)
    expect(result).toEqual({ cwd: '/' })
    expect(w.actions).toEqual(['mail timer 5000'])
    expect(await check()).toEqual({ text: 'Not handled by this load.' })
    w.session = 'successor'
    w.count = { ...w.count, stdout: JSON.stringify({ ...member, gen: '1' }) }
    await start()
    expect(await check()).toEqual({ text: discovered })
  } finally {
    old.release()
    await pending
    await settle()
    reset()
  }
  expect(w.registered.filter(n => n === command)).toEqual([command])
  expect(await check()).toEqual({ text: discovered })
})
