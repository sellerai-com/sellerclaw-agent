import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { test } from 'node:test'

import { OWN, SAMPLES } from '../samples.js'
import { SCREENS, draw, spoken } from '../screens.js'

const here = (path) => new URL(path, import.meta.url)
const read = (path) => readFileSync(here(path), 'utf8')
const RUST = read('../../core/src/view.rs') + read('../../core/src/cloud.rs')
const LANGS = readdirSync(here('../i18n')).map((file) => file.replace('.json', ''))
const TEXTS = Object.fromEntries(LANGS.map((lang) => [lang, JSON.parse(read(`../i18n/${lang}.json`))]))
const SYSTEMS = ['linux', 'mac', 'win']

const snake = (name) => name.replace(/(?<!^)([A-Z])/g, '_$1').toLowerCase()

/** The variants of a Rust enum as they travel in JSON: name -> its fields. */
function variants(name) {
  const code = RUST.replace(/\/\/.*$/gm, '')
    // Never sent by the window.
    .replace(/#\[serde\(skip\)\]\s*\w+,/g, '')
    .replace(/#\[.*?\]/g, '')
  let at = code.indexOf('{', code.indexOf(`pub enum ${name} `)) + 1
  const parts = ['']
  for (let depth = 1; depth > 0; at++) {
    if (code[at] === '{') depth++
    if (code[at] === '}') depth--
    if (code[at] === ',' && depth === 1) parts.push('')
    else if (depth > 0) parts[parts.length - 1] += code[at]
  }
  const found = parts.map((part) => part.trim()).filter(Boolean)
  return Object.fromEntries(
    found.map((part) => {
      const [, variant, fields = ''] = part.match(/^(\w+)\s*(?:\{([^}]*)\})?$/s)
      return [snake(variant), [...fields.matchAll(/(\w+)\s*:/g)].map((field) => field[1]).sort()]
    }),
  )
}

const everyView = Object.entries({ ...SAMPLES, ...OWN }).flatMap(([name, view]) =>
  SYSTEMS.map((os) => ({ name: `${name} on ${os}`, view: { os, version: '1.0.0', ...view } })),
)

test('every screen of the program has a drawing and a sample with exactly its fields', () => {
  const screens = variants('Screen')
  assert.ok(Object.keys(screens).length > 30, 'view.rs was not understood')
  assert.deepEqual([...SCREENS].sort(), Object.keys(screens).sort())
  assert.deepEqual([...new Set(Object.values(SAMPLES).map((view) => view.screen))].sort(), Object.keys(screens).sort())
  for (const [name, { screen, ...fields }] of Object.entries(SAMPLES))
    assert.deepEqual(Object.keys(fields).sort(), screens[screen], name)
})

test('every value a screen can carry has a sample', () => {
  const shown = (field, screen) => new Set(Object.values(SAMPLES).filter((v) => v.screen === screen).map((v) => v[field]))
  assert.deepEqual([...shown('reason', 'blocked')].sort(), Object.keys(variants('Block')).sort())
  assert.deepEqual([...shown('report', 'failed')].sort(), Object.keys(variants('ReportState')).sort())
  assert.deepEqual([...shown('phase', 'installing')].sort(), Object.keys(variants('Phase')).sort())
  assert.deepEqual([...shown('plan', 'home')].sort(), Object.keys(variants('Plan')).sort())
  assert.deepEqual([...shown('newer', 'details')].sort(), Object.keys(variants('Newer')).sort())
  assert.deepEqual([...shown('said', 'details')].sort(), Object.keys(variants('Said')).sort())
  for (const screen of ['home', 'details'])
    assert.deepEqual([...shown('doing', screen)].map((doing) => doing?.kind).filter((kind, i, all) => kind && all.indexOf(kind) === i).sort(), Object.keys(variants('Busy')).sort(), screen)
  const events = [...shown('details', 'details')].flatMap((details) => details?.events ?? [])
  assert.deepEqual([...new Set(events.map(({ kind }) => kind))].sort(), Object.keys(variants('Happening')).sort())
  for (const [field, screen] of [['online', 'details'], ['old', 'details'], ['plan_signed_out', 'details'], ['plan_signed_out', 'home'], ['plan_signed_out', 'brain'], ['removal', 'failed']])
    assert.equal(shown(field, screen).size, 2, `${screen} ${field}`)
})

test('every button sends an action the program knows', () => {
  const actions = variants('Action')
  const plans = Object.keys(variants('Plan'))
  const types = { on: 'boolean', plan: 'string', text: 'string' }
  const sent = new Set()
  for (const { name, view } of everyView) {
    const html = draw(view, TEXTS.en)
    for (const [, json] of html.matchAll(/data-act="([^"]*)"/g)) {
      const { action, ...fields } = JSON.parse(json.replaceAll('&quot;', '"'))
      assert.ok(action in actions, `${name} sends ${action}`)
      assert.deepEqual(Object.keys(fields).sort(), actions[action], `${name} sends ${json}`)
      for (const [field, value] of Object.entries(fields)) assert.equal(typeof value, types[field])
      if (fields.plan) assert.ok(plans.includes(fields.plan))
      sent.add(action)
    }
  }
  // The pane sends its own two; nothing else may be out of the owner's reach.
  assert.deepEqual(Object.keys(actions).filter((action) => !sent.has(action)).sort(), ['pane_input', 'pane_size'])
  const pane = read('../pane.js')
  for (const action of ['pane_input', 'pane_size'])
    for (const field of actions[action]) assert.match(pane, new RegExp(`'${action}'[^}]*\\b${field}\\b`))
})

test('every sample is drawn whole in every language', () => {
  for (const lang of LANGS)
    for (const { name, view } of everyView) {
      const asked = new Set()
      const words = new Proxy(TEXTS[lang], { get: (texts, key) => (asked.add(key), texts[key]) })
      const html = draw(view, words, lang) + spoken(view, words)
      for (const key of asked) assert.ok(TEXTS[lang][key], `${lang}: ${name} asks for ${key}`)
      assert.doesNotMatch(html, /undefined|null|NaN|\[object|\{\w+\}|\*\*/, `${lang}: ${name}`)
      assert.equal(html.match(/<h2/g).length, 1, name)
      assert.ok((html.match(/class="main"/g) ?? []).length <= 1, `${name} has two main buttons`)
    }
})

test('the languages have the same texts with the same placeholders', () => {
  assert.deepEqual([...LANGS].sort(), ['de', 'en', 'es', 'fr', 'pt', 'ru', 'zh'])
  const holes = (text) => (text.match(/\{\w+\}|\*\*/g) ?? []).sort()
  for (const lang of LANGS) {
    assert.deepEqual(Object.keys(TEXTS[lang]), Object.keys(TEXTS.en), lang)
    for (const [key, text] of Object.entries(TEXTS[lang])) {
      assert.ok(text.trim(), `${lang}: ${key} is empty`)
      assert.deepEqual(holes(text), holes(TEXTS.en[key]), `${lang}: ${key}`)
      // The owner's own program has to be called by its name.
      if (key === 'permission.others') continue
      assert.doesNotMatch(text, /\b(docker|wsl|container|контейнер|contenedor|conteneur|contêiner)\b|容器/i, `${lang}: ${key}`)
    }
  }
})

test('no text is left over', () => {
  const asked = new Set()
  const words = new Proxy(TEXTS.en, { get: (texts, key) => (asked.add(key), texts[key]) })
  for (const { view } of everyView) draw(view, words)
  draw({ os: 'linux', screen: 'account', copied: true }, words)
  // Free space unknown to the program: it asks for room without a number.
  draw({ os: 'mac', screen: 'disk', need_bytes: 8e9, free_bytes: 9e9 }, words)
  const left = Object.keys(TEXTS.en).filter((key) => !asked.has(key) && !/^(tray|notify)\./.test(key))
  assert.deepEqual(left, [])
})

test('the tray and the notifications find their texts', () => {
  const tray = ['working', 'setting_up', 'stopped', 'attention', 'cloud', 'chat', 'start', 'stop', 'open', 'quit']
  const notify = ['installed', 'signed_out', 'plan_signed_out', 'blocked', 'failed', 'elsewhere', 'movefail', 'remove_failed']
  const keys = [...tray.map((key) => `tray.${key}`), ...notify.map((key) => `notify.${key}`)]
  assert.deepEqual(Object.keys(TEXTS.en).filter((key) => /^(tray|notify)\./.test(key)).sort(), keys.sort())
  // Shown as they are: nobody fills a gap there.
  for (const lang of LANGS)
    for (const key of [...keys, 'applications.title', 'updating.title']) assert.doesNotMatch(TEXTS[lang][key], /[{*]/, `${lang}: ${key}`)
})

/** The buttons of a screen in English: text -> action. */
function buttons(view) {
  const html = draw({ os: 'win', version: '1.0.0', ...view }, TEXTS.en)
  const found = [...html.matchAll(/<button[^>]*?data-act="([^"]*)"[^>]*>(.*?)<\/button>/g)]
  return Object.fromEntries(
    found.map(([, json, text]) => [text.replace(/<svg.*?<\/svg>/g, '').replace(/<[^>]*>/g, ' ').replace(/\s+/g, ' ').trim(), JSON.parse(json.replaceAll('&quot;', '"'))]),
  )
}

/** The lines of the history, oldest last, without its times. */
const past = (view, now) => [...draw({ os: 'mac', version: '1', ...view }, TEXTS.en, 'en-GB', now).matchAll(/<li[^>]*>(?:<time>[^<]*<\/time><span>)?(.*?)(?:<\/span>)?<\/li>/g)].map((line) => line[1])

test('the history has a heading for every day, and nothing it has no words for', () => {
  const at = (day, hour) => new Date(2026, 11, day, hour).toISOString()
  const events = [
    { at: at(25, 0), kind: 'started' },
    { at: at(24, 23), kind: 'stopped' },
    { at: at(24, 22), kind: 'dreamed', name: 'of a newer agent' },
    { at: 'yesterday', kind: 'started' },
    { at: at(3, 9), kind: 'chat', seconds: 26 },
    { at: at(3, 8), kind: 'messenger', channel: 'carrier pigeon' },
  ]
  const view = { ...SAMPLES.details, details: { ...SAMPLES.details.details, events } }
  assert.deepEqual(past(view, new Date(2026, 11, 25, 1).getTime()), ['Today', 'Started', 'Yesterday', 'Stopped', '3 December', 'Worked in the chat for 26\u00a0secs'])
  assert.deepEqual(past({ ...view, details: { ...view.details, events: events.slice(2, 4) } }), [])
  assert.match(draw({ ...view, details: { ...view.details, events: [] } }, TEXTS.en), /Nothing has happened yet/)
})

test('what is not known has no line', () => {
  const labels = (view) => [...draw(view, TEXTS.en).matchAll(/<dt>(.*?)<\/dt>/g)].map((found) => found[1])
  assert.deepEqual(labels(SAMPLES.details), ['SellerClaw', 'Paid with', '5-hour limit', 'Weekly limit', 'Next task', 'WhatsApp', 'Running', 'Agent version'])
  assert.deepEqual(labels(SAMPLES.details_opening), ['SellerClaw', 'Paid with'])
  const bare = { ...SAMPLES.details, details: { version: null, up_since: null, events: [], messengers: [{ channel: 'fax', connected: true }], plan: { state: 'ok', windows: [] }, next_task: { name: 'x', at: 'soon' } }, newer: 'unknown' }
  assert.deepEqual(labels(bare), ['SellerClaw', 'Paid with'])
})

test('a refused bot token is named, with the way out; any other loss is not', () => {
  const of = (...messengers) => draw({ ...SAMPLES.details, details: { ...SAMPLES.details.details, events: [], messengers } }, TEXTS.en)
  const refused = { channel: 'telegram', connected: false, reason: 'bot_token' }
  assert.match(of(refused), /<dt>Telegram<\/dt><dd class="warn"><span>bot token refused<\/span><button[^>]*open_messengers[^>]*>Fix<\/button><\/dd><dd class="seen help">Disconnect Telegram and connect/)
  for (const other of [{ ...refused, reason: null }, { ...refused, reason: 'something_new' }, { ...refused, channel: 'whatsapp' }]) {
    assert.match(of(other), /<dd class="warn"><span>unavailable<\/span><\/dd>/)
    assert.doesNotMatch(of(other), /open_messengers|bot token/)
  }
  assert.doesNotMatch(of({ ...refused, connected: true }), /open_messengers|bot token/)
  const told = (reason) => past({ ...SAMPLES.details, details: { ...SAMPLES.details.details, events: [{ at: new Date().toISOString(), kind: 'messenger_down', channel: 'telegram', reason }] } })[1]
  assert.deepEqual(['bot_token', null, undefined].map(told), ['Telegram does not accept the bot token', 'Telegram is unavailable', 'Telegram is unavailable'])
})

test('every limit has its own line: two of a plan, only the weekly one, or credits', () => {
  const now = new Date(2026, 11, 25, 14).getTime()
  const at = (day, hour, minute = 0) => new Date(2026, 11, day, hour, minute).toISOString()
  const said = (plan, about, more) =>
    [...draw({ ...SAMPLES.details, plan, details: { ...SAMPLES.details.details, plan: null, credits: null, ...about }, ...more }, TEXTS.en, 'en', now).matchAll(/<dt>(.*?)<\/dt><dd( class="warn")?><span>(.*?)<\/span>/g)]
      .filter(([, label]) => /limit|Credits/.test(label))
      .map(([, label, bad, value]) => `${label}: ${value}${bad ? ' !' : ''}`)
  const five = { window: '5h', used_percent: 40, reset_at: at(25, 17, 22) }
  const week = { window: 'week', used_percent: 12, reset_at: at(28, 9) }
  const plan = (windows, state = 'connected', resumes_at = null) => ({ plan: { state, windows, resumes_at } })
  const usual = said('chatgpt', plan([week, five]))
  assert.equal(usual.length, 2)
  assert.match(usual[0], /^5-hour limit: 40% used, resets at 05:22/)
  assert.match(usual[1], /^Weekly limit: 12% used, resets on Dec 28$/)
  assert.deepEqual(said('claude', plan([{ ...week, reset_at: null }])), ['Weekly limit: 12% used'])
  // Reset since the plan last told: nothing of it is used.
  assert.deepEqual(said('claude', plan([{ ...five, reset_at: at(25, 9) }])), ['5-hour limit: 0% used'])
  const out = said('claude', plan([{ ...five, used_percent: 100 }, week], 'limit_reached', five.reset_at))
  assert.match(out[0], /^5-hour limit: used up, resets at 05:22.* !$/)
  assert.match(out[1], /^Weekly limit: 12% used/)
  const seen = (view) => draw({ ...SAMPLES.details, ...view }, TEXTS.en, 'en', now).match(/<dd class="seen">(.*?)<\/dd>/)?.[1]
  const old = { ...plan([week]).plan, limits_observed_at: at(24, 18, 5) }
  assert.match(seen({ plan: 'claude', details: { plan: old } }), /^as of Dec 24, 06:05/)
  assert.equal(seen({ plan: 'claude', details: { plan: { ...old, windows: [] } } }), undefined)
  assert.equal(seen({ plan: 'claude', details: plan([week]) }), undefined)
  assert.match(seen({ plan: 'credits', details: { plan: old, credits: { left: 7, renews_at: null, observed_at: at(25, 13, 59) } } }), /^as of 01:59/)
  const stands = { doing: { kind: 'limit', until: five.reset_at } }
  assert.match(draw({ ...SAMPLES.details, ...stands }, TEXTS.en, 'en', now), /The ChatGPT limit is used up<.*goes on by itself at 05:22/s)
  assert.match(draw({ ...SAMPLES.home, plan: 'claude', ...stands }, TEXTS.en, 'en', now), /class="pill warn".*Limit used up/)
  assert.match(draw({ ...SAMPLES.home, plan: 'credits', ...stands }, TEXTS.en, 'en', now), /Free right now/)
  // It stands still, and none of the limits it told of is full.
  assert.deepEqual(said('claude', plan([], 'limit_reached')), ['Plan limit: used up !'])
  assert.deepEqual(said('claude', plan([], 'limit_reached', at(25, 9))), [])
  assert.deepEqual(said('claude', plan([week]), { plan_signed_out: true }), [])

  assert.deepEqual(said('credits', { credits: { left: 6562.69, renews_at: at(28, 9) } }), ['Credits left: 6,562, renews on Dec 28'])
  assert.deepEqual(said('credits', { credits: { left: 0.4, renews_at: null } }), ['Credits left: 0 !'])
  assert.deepEqual(said('credits', plan([week])), [])
  assert.deepEqual(said('chatgpt', { credits: { left: 5, renews_at: null } }), [])
})

test('a new version is offered only when it is here and has not been asked for', () => {
  const offered = (view) => 'Update' in buttons({ ...SAMPLES.details, ...view })
  assert.deepEqual(['unknown', 'checking', 'downloading', 'latest', 'ready', 'asked'].filter((newer) => offered({ newer })), ['ready'])
  assert.ok(!offered({ newer: 'ready', needs_bytes: 6e9 }))
})

test('a plan that is signed out asks for its sign-in and does not look like work', () => {
  const home = draw({ os: 'mac', version: '1', ...SAMPLES.home_signed_out }, TEXTS.en)
  assert.match(home, /signed out of ChatGPT/)
  assert.doesNotMatch(home, /Working|runs here/)
  assert.deepEqual(buttons(SAMPLES.home_signed_out)['Sign in again'], { action: 'choose_plan' })
  const chosen = Object.entries(buttons(SAMPLES.brain_signed_out)).find(([text]) => text.endsWith('Sign in again'))
  assert.deepEqual(chosen[1], { action: 'use_plan', plan: 'claude' })
})

test('the plan in use can be signed in to again, credits in use cannot be pressed', () => {
  const plans = (view) => Object.values(buttons(view)).filter(({ action }) => action === 'use_plan').map(({ plan }) => plan)
  assert.deepEqual(plans(SAMPLES.brain_plan), ['credits', 'chatgpt', 'claude'])
  assert.deepEqual(plans(SAMPLES.brain), ['chatgpt', 'claude'])
})

test('while Windows can still ask, nobody hears that the questions are over', () => {
  const text = (view) => draw({ os: 'win', ...view }, TEXTS.en)
  assert.match(text(SAMPLES.installing_permit), /press Yes/)
  assert.match(spoken({ os: 'win', ...SAMPLES.installing_permit }, TEXTS.en), /press Yes/)
  for (const view of [SAMPLES.installing_permit, SAMPLES.installing_prepare]) assert.doesNotMatch(text(view), /No more questions/)
  assert.match(text(SAMPLES.installing_prepare), /120\sMB of 386\sMB/)
  assert.match(text(SAMPLES.installing), /No more questions/)
})

test('a removal that failed is repeated or given up', () => {
  assert.doesNotMatch(draw({ os: 'mac', version: '1', ...SAMPLES.failed_removal }, TEXTS.en), /didn’t start/)
  assert.deepEqual(buttons(SAMPLES.failed_removal), {
    'Try again': { action: 'next' },
    'Keep the agent': { action: 'back' },
    'Send a report': { action: 'send_report' },
  })
})

test('the program out of its place can only be closed, and one being replaced only waited for', () => {
  assert.deepEqual(buttons(SAMPLES.applications), { 'Quit SellerClaw': { action: 'quit' } })
  assert.deepEqual(buttons(SAMPLES.updating), {})
})

test('a value never becomes markup', () => {
  const bad = '"><img src=x onerror=alert(1)>'
  const views = [
    { screen: 'signin', code: bad },
    { screen: 'chatgpt', code: bad },
    { screen: 'blocked', reason: bad },
    { screen: 'home', plan: bad, plan_signed_out: bad, autostart: bad, keep_awake: false, updating: false },
    { screen: 'installing', phase: bad, done_bytes: bad, total_bytes: bad, percent: bad },
    { screen: 'failed', removal: bad, report: bad },
    { ...SAMPLES.home, doing: { kind: bad, channel: bad, name: bad, since: bad } },
    {
      ...SAMPLES.details,
      doing: { kind: 'task', name: bad, since: SAMPLES.details.details.up_since },
      details: {
        version: bad,
        up_since: bad,
        events: ['task', 'updated', 'messenger', 'plan', bad].map((kind) => ({ at: SAMPLES.details.details.up_since, kind, name: bad, version: bad, channel: bad, provider: bad, seconds: bad })),
        messengers: [{ channel: bad, connected: bad }],
        plan: { state: bad, windows: [{ window: bad, used_percent: bad, reset_at: bad }], resumes_at: bad },
        next_task: { name: bad, at: SAMPLES.details.details.up_since },
      },
      newer: bad,
      said: 'saved',
      folder: bad,
    },
  ]
  for (const view of views) assert.doesNotMatch(draw({ os: 'mac', version: bad, ...view }, TEXTS.en), /<img/, view.screen)
})

test('an unknown screen of a newer program waits instead of an empty window', () => {
  for (const screen of ['tomorrow', 'constructor', undefined])
    assert.match(draw({ os: 'mac', version: '9', screen }, TEXTS.en), /One moment/)
})

test('unknown sizes are left out', () => {
  assert.doesNotMatch(draw({ screen: 'remove', freed_bytes: null }, TEXTS.en), /freed/)
  const waiting = { screen: 'installing', phase: 'download', done_bytes: 0, total_bytes: 0, percent: 8 }
  assert.doesNotMatch(draw(waiting, TEXTS.en), / of /)
})

test('sizes never promise more than there is', () => {
  const memory = draw({ screen: 'memory', need_bytes: 4e9, have_bytes: 3.98e9 }, TEXTS.en)
  assert.match(memory, /needs 4\sGB of memory, and this computer has 3\.9\sGB/)
  const disk = draw({ screen: 'disk', need_bytes: 8e9, free_bytes: 3.18e9 }, TEXTS.en)
  assert.match(disk, /Free up 4\.9\sGB/)
  assert.match(disk, /3\.1\sGB free/)
})
