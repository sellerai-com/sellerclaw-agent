// The window without the program: every state it can show, for a look in a plain browser and for the
// tests. `index.html?screen=home&os=mac&look=dark&lang=ru&with={"plan":"claude"}`

const GB = 1e9

const AT = (daysAgo, time) => {
  const day = new Date()
  day.setDate(day.getDate() - daysAgo)
  day.setHours(...time.split(':'), 0, 0)
  return day.toISOString()
}
const AHEAD = (hours) => new Date(Date.now() + hours * 36e5).toISOString()
const EVENT = { name: null, channel: null, provider: null, seconds: null, until: null, version: null, reason: null }
const event = (at, kind, about) => ({ at, kind, ...EVENT, ...about })
/** A quiet morning of a working agent, and one of everything that can happen. */
const FIVE_HOURS = { window: '5h', used_percent: 40, reset_at: AHEAD(3) }
const WEEK = { window: 'week', used_percent: 12, reset_at: AT(-3, '9:00') }
const DETAILS = {
  version: '5.3.0',
  up_since: AT(0, '9:14'),
  events: [
    event(AT(0, '12:03'), 'chat', { seconds: 26 }),
    event(AT(0, '12:03'), 'messenger_up', { channel: 'whatsapp' }),
    event(AT(0, '12:02'), 'waiting', { channel: 'whatsapp' }),
    event(AT(0, '10:02'), 'task', { name: 'What needs you today', seconds: 134 }),
    event(AT(0, '9:14'), 'started'),
    event(AT(1, '23:55'), 'stopped'),
    event(AT(1, '21:40'), 'updated', { version: '5.3.0' }),
    event(AT(1, '18:20'), 'messenger', { channel: 'telegram', seconds: 48 }),
  ],
  messengers: [{ channel: 'whatsapp', connected: true }],
  plan: { state: 'connected', windows: [FIVE_HOURS, WEEK], resumes_at: null, limits_observed_at: AT(0, '12:31') },
  credits: null,
  next_task: { name: 'Evening report', at: AT(0, '18:00') },
}
const EVERYTHING = [
  event(AT(0, '12:30'), 'offline'),
  event(AT(0, '12:20'), 'online'),
  event(AT(0, '12:10'), 'failed'),
  event(AT(0, '12:05'), 'chat_failed'),
  event(AT(0, '12:04'), 'chat'),
  event(AT(0, '12:03'), 'chat', { seconds: 4000 }),
  event(AT(0, '12:01'), 'messenger', { channel: 'whatsapp' }),
  event(AT(0, '12:00'), 'messenger', { channel: 'telegram', seconds: 3600 }),
  event(AT(0, '11:50'), 'messenger_failed', { channel: 'telegram' }),
  event(AT(0, '11:40'), 'messenger_down', { channel: 'telegram' }),
  event(AT(0, '11:30'), 'messenger_unlinked', { channel: 'whatsapp' }),
  event(AT(0, '11:20'), 'waiting'),
  event(AT(0, '11:10'), 'task', { name: 'Prices of the competitors' }),
  event(AT(0, '11:00'), 'task'),
  event(AT(0, '10:50'), 'task_failed', { name: 'Prices of the competitors in every store of the owner, once a day' }),
  event(AT(0, '10:40'), 'task_failed'),
  event(AT(1, '10:30'), 'plan', { provider: 'chatgpt' }),
  event(AT(1, '10:20'), 'plan'),
  event(AT(2, '10:10'), 'limit', { provider: 'claude', until: AT(1, '9:00') }),
  event(AT(2, '10:00'), 'limit_over', { provider: 'claude' }),
  event(AT(2, '9:50'), 'plan_signed_out', { provider: 'claude' }),
  event(AT(2, '9:40'), 'unknown'),
]
const NOW = { name: null, channel: null, since: AT(0, '12:31'), until: null }
const LOOK = { screen: 'details', online: true, plan: 'chatgpt', plan_signed_out: false, doing: { ...NOW, kind: 'idle', since: null }, details: DETAILS, old: false, newer: 'latest', needs_bytes: null, said: 'nothing', folder: null }
const HOME = { screen: 'home', plan: 'credits', plan_signed_out: false, autostart: true, keep_awake: true, updating: false, needs_bytes: null, doing: { ...NOW, kind: 'idle', since: null } }

/** At least one view for every `view.rs::Screen`; the names are for the address and the tests. */
export const SAMPLES = {
  looking: { screen: 'looking' },
  welcome: { screen: 'welcome', download_bytes: 1.16 * GB, disk_bytes: 8 * GB },
  found: { screen: 'found' },
  permission: { screen: 'permission', stops_others: false },
  permission_others: { screen: 'permission', stops_others: true },
  denied: { screen: 'denied' },
  restart: { screen: 'restart' },
  signin: { screen: 'signin', code: 'KTRW-93PX', cancel: false },
  signin_report: { screen: 'signin', code: 'KTRW-93PX', cancel: true },
  signin_asking: { screen: 'signin', code: null, cancel: false },
  expired: { screen: 'expired', cancel: false },
  expired_report: { screen: 'expired', cancel: true },
  cloud: { screen: 'cloud' },
  no_internet: { screen: 'no_internet', cancel: false },
  no_internet_report: { screen: 'no_internet', cancel: true },
  installing: { screen: 'installing', phase: 'download', done_bytes: 0.64 * GB, total_bytes: 1.16 * GB, percent: 42 },
  installing_prepare: { screen: 'installing', phase: 'prepare', done_bytes: 0.12 * GB, total_bytes: 0.386 * GB, percent: 28 },
  installing_permit: { screen: 'installing', phase: 'permit', done_bytes: 0, total_bytes: 0, percent: 90 },
  installing_unpack: { screen: 'installing', phase: 'unpack', done_bytes: 40, total_bytes: 87, percent: 80 },
  installing_start: { screen: 'installing', phase: 'start', done_bytes: 0, total_bytes: 0, percent: 92 },
  moving: { screen: 'moving' },
  home: HOME,
  home_plan: { ...HOME, plan: 'claude', keep_awake: false, doing: { ...NOW, kind: 'chat' } },
  home_signed_out: { ...HOME, plan: 'chatgpt', plan_signed_out: true },
  home_updating: { ...HOME, plan: 'chatgpt', updating: true },
  home_no_space: { ...HOME, needs_bytes: 6 * GB },
  home_old: { ...HOME, doing: null },
  home_task: { ...HOME, doing: { ...NOW, kind: 'task', name: 'Evening report' } },
  home_whatsapp: { ...HOME, doing: { ...NOW, kind: 'whatsapp' } },
  home_telegram: { ...HOME, doing: { ...NOW, kind: 'telegram' } },
  home_work: { ...HOME, doing: { ...NOW, kind: 'work' } },
  home_waiting: { ...HOME, doing: { ...NOW, kind: 'waiting', channel: 'whatsapp' } },
  home_waiting_other: { ...HOME, doing: { ...NOW, kind: 'waiting' } },
  home_limit: { ...HOME, plan: 'claude', doing: { ...NOW, kind: 'limit', since: null, until: AT(-3, '9:00') } },
  offline: { screen: 'offline' },
  details: LOOK,
  details_opening: { ...LOOK, details: null, newer: 'unknown' },
  details_old: { ...LOOK, doing: null, details: null, old: true, newer: 'checking' },
  details_chat: { ...LOOK, doing: { ...NOW, kind: 'chat' }, newer: 'ready' },
  details_whatsapp: { ...LOOK, doing: { ...NOW, kind: 'whatsapp' }, newer: 'asked', said: 'saving' },
  details_telegram: { ...LOOK, doing: { ...NOW, kind: 'telegram' }, details: { ...DETAILS, messengers: [{ channel: 'whatsapp', connected: true }, { channel: 'telegram', connected: true }] }, newer: 'ready', said: 'saved', folder: 'Downloads' },
  details_task: { ...LOOK, plan: 'credits', doing: { ...NOW, kind: 'task', name: 'Prices of the competitors in every store' }, details: { ...DETAILS, plan: null, credits: { left: 6562.69, renews_at: AT(-11, '17:43'), observed_at: AT(0, '12:31') } }, newer: 'downloading', said: 'not_saved' },
  details_work: { ...LOOK, plan: 'claude', doing: { ...NOW, kind: 'work' }, said: 'sending' },
  details_week: { ...LOOK, plan: 'claude', details: { ...DETAILS, plan: { state: 'connected', windows: [WEEK], resumes_at: null, limits_observed_at: AT(1, '18:20') } } },
  details_week_out: { ...LOOK, plan: 'claude', doing: { ...NOW, kind: 'limit', since: null, until: WEEK.reset_at }, details: { ...DETAILS, plan: { state: 'limit_reached', windows: [{ ...WEEK, used_percent: 100 }], resumes_at: WEEK.reset_at } } },
  details_five_hours_out: { ...LOOK, doing: { ...NOW, kind: 'limit', since: null, until: FIVE_HOURS.reset_at }, details: { ...DETAILS, plan: { state: 'limit_reached', windows: [{ ...FIVE_HOURS, used_percent: 100 }, WEEK], resumes_at: FIVE_HOURS.reset_at, limits_observed_at: AT(0, '12:31') } } },
  details_credits_out: { ...LOOK, plan: 'credits', details: { ...DETAILS, plan: null, credits: { left: 0, renews_at: null } } },
  details_limit: { ...LOOK, plan: 'claude', doing: { ...NOW, kind: 'limit', since: null }, details: { ...DETAILS, events: [], plan: { state: 'limit_reached', windows: [], resumes_at: null } }, said: 'sent' },
  details_waiting: { ...LOOK, doing: { ...NOW, kind: 'waiting', channel: 'whatsapp' }, details: { ...DETAILS, messengers: [{ channel: 'whatsapp', connected: false }], plan: { state: 'connected', windows: [{ window: '5h', used_percent: 9, reset_at: null }], resumes_at: null }, next_task: null }, said: 'not_sent' },
  details_token: { ...LOOK, details: { ...DETAILS, events: [event(AT(0, '12:05'), 'messenger_down', { channel: 'telegram', reason: 'bot_token' }), ...DETAILS.events], messengers: [{ channel: 'whatsapp', connected: true, reason: null }, { channel: 'telegram', connected: false, reason: 'bot_token' }] } },
  details_waiting_other: { ...LOOK, doing: { ...NOW, kind: 'waiting' }, newer: 'unknown', needs_bytes: 6 * GB },
  details_signed_out: { ...LOOK, plan_signed_out: true, details: { ...DETAILS, events: EVERYTHING } },
  details_offline: { ...LOOK, online: false, details: { ...DETAILS, events: EVERYTHING, messengers: [] } },
  details_offline_lately: { ...LOOK, online: false, details: { ...DETAILS, next_task: { name: 'Evening report', at: AT(-2, '18:00') } } },
  starting: { screen: 'starting' },
  stopping: { screen: 'stopping' },
  stopped: { screen: 'stopped' },
  standby: { screen: 'standby' },
  elsewhere: { screen: 'elsewhere' },
  signed_out: { screen: 'signed_out' },
  blocked_no_plan: { screen: 'blocked', reason: 'no_plan' },
  blocked_own_assistant: { screen: 'blocked', reason: 'own_assistant' },
  blocked_plan_paused: { screen: 'blocked', reason: 'plan_paused' },
  blocked_no_credits: { screen: 'blocked', reason: 'no_credits' },
  blocked_stopped: { screen: 'blocked', reason: 'stopped' },
  blocked_other: { screen: 'blocked', reason: 'other' },
  brain: { screen: 'brain', plan: 'credits', plan_signed_out: false },
  brain_plan: { screen: 'brain', plan: 'chatgpt', plan_signed_out: false },
  brain_signed_out: { screen: 'brain', plan: 'claude', plan_signed_out: true },
  chatgpt: { screen: 'chatgpt', code: 'GR7K-Q2MX' },
  chatgpt_asking: { screen: 'chatgpt', code: null },
  claude: { screen: 'claude' },
  plan_failed: { screen: 'plan_failed', plan: 'chatgpt' },
  plan_failed_credits: { screen: 'plan_failed', plan: 'credits' },
  virt: { screen: 'virt' },
  disk: { screen: 'disk', need_bytes: 8 * GB, free_bytes: 3.1 * GB },
  memory: { screen: 'memory', need_bytes: 4 * GB, have_bytes: 2.07 * GB },
  old: { screen: 'old' },
  processor: { screen: 'processor' },
  account: { screen: 'account' },
  download: { screen: 'download' },
  applications: { screen: 'applications' },
  failed: { screen: 'failed', removal: false, report: 'none' },
  failed_sending: { screen: 'failed', removal: false, report: 'sending' },
  failed_sent: { screen: 'failed', removal: false, report: 'sent' },
  failed_not_sent: { screen: 'failed', removal: false, report: 'not_sent' },
  failed_removal: { screen: 'failed', removal: true, report: 'none' },
  failed_removal_not_sent: { screen: 'failed', removal: true, report: 'not_sent' },
  movefail: { screen: 'movefail' },
  web: { screen: 'web' },
  remove: { screen: 'remove', freed_bytes: 6.4 * GB },
  remove_unknown: { screen: 'remove', freed_bytes: null },
  removing: { screen: 'removing' },
  removed: { screen: 'removed' },
  updating: { screen: 'updating' },
}

/** What the window adds to a view by itself. */
export const OWN = {
  details_telling: { ...LOOK, telling: true },
  details_telling_sending: { ...LOOK, telling: true, said: 'sending' },
  details_telling_not_sent: { ...LOOK, telling: true, said: 'not_sent' },
}

/** Screens one system alone can meet. */
export const ONLY_ON = {
  permission: 'win',
  permission_others: 'win',
  denied: 'win',
  restart: 'win',
  installing_permit: 'win',
  virt: 'win',
  processor: 'win',
  applications: 'mac',
  account: 'linux',
}

const LINK = `https://claude.com/cai/oauth/authorize?code=true&client_id=00000000-0000-0000-0000-000000000000&response_type=code&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&scope=user%3Aprofile+user%3Ainference&code_challenge=${'A'.repeat(43)}&code_challenge_method=S256&state=${'B'.repeat(43)}`
/** What `claude auth login` prints, with an invented link. */
const PANE = `Opening browser to sign in…\r\nIf the browser didn't open, visit: \x1b]8;;${LINK}\x07${LINK}\x1b]8;;\x07\r\nPaste code here if prompted > `

const base64 = (text) => btoa(String.fromCharCode(...new TextEncoder().encode(text)))

/** Stands in for the program. `window.played` lets a test see the presses and send more views. */
export function player(search) {
  const asked = new URLSearchParams(search)
  const name = asked.get('screen') ?? 'welcome'
  const look = asked.get('look')
  if (look) forceLook(look)
  const os = asked.get('os') ?? ONLY_ON[name] ?? 'mac'
  const played = { calls: [], show: () => {}, pane: () => {}, whole: (view) => ({ os, version: '1.0.0', ...view }) }
  window.played = played
  const note = (command) => (value) => {
    played.calls.push([command, value])
    console.info(command, value)
  }
  return {
    lang: asked.get('lang'),
    view: async () => played.whole({ ...(SAMPLES[name] ?? OWN[name] ?? { screen: name }), ...JSON.parse(asked.get('with') ?? '{}') }),
    onView: (show) => (played.show = (view) => show(played.whole(view))),
    onPane: (write) => {
      played.pane = (text) => write(base64(text))
      if (name === 'claude' && !asked.has('silent')) setTimeout(() => played.pane(PANE), 300)
    },
    act: note('act'),
    copy: note('copy'),
    openLink: note('open_link'),
  }
}

/** Dark or light whatever the system says. */
function forceLook(look) {
  for (const sheet of document.styleSheets)
    for (const rule of sheet.cssRules)
      if (rule.media?.mediaText.includes('prefers-color-scheme')) rule.media.mediaText = look === 'light' ? 'all' : 'not all'
}
