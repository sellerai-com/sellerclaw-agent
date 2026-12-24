// The window without the program: every state it can show, for a look in a plain browser and for the
// tests. `index.html?screen=home&os=mac&look=dark&lang=ru&with={"plan":"claude"}`

const GB = 1e9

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
  home: { screen: 'home', plan: 'credits', plan_signed_out: false, autostart: true, keep_awake: true, updating: false, needs_bytes: null },
  home_plan: { screen: 'home', plan: 'claude', plan_signed_out: false, autostart: true, keep_awake: false, updating: false, needs_bytes: null },
  home_signed_out: { screen: 'home', plan: 'chatgpt', plan_signed_out: true, autostart: true, keep_awake: true, updating: false, needs_bytes: null },
  home_updating: { screen: 'home', plan: 'chatgpt', plan_signed_out: false, autostart: true, keep_awake: true, updating: true, needs_bytes: null },
  home_no_space: { screen: 'home', plan: 'credits', plan_signed_out: false, autostart: true, keep_awake: true, updating: false, needs_bytes: 6 * GB },
  offline: { screen: 'offline' },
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
    view: async () => played.whole({ ...(SAMPLES[name] ?? { screen: name }), ...JSON.parse(asked.get('with') ?? '{}') }),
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
