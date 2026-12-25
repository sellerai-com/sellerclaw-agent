// What the window shows for each state of the program. Pure: a view and the texts in, HTML out.
// The view is `core/src/view.rs`; every value and every text is escaped before it becomes HTML.

const MARKS = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }
const esc = (value) => String(value).replace(/[&<>"']/g, (mark) => MARKS[mark])

// ---- pictures ----

const icon = (path, width = 2) =>
  `<svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="${width}" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${path}</svg>`
const TICK = icon('<path d="m4.5 10.5 3.6 3.6 7.4-8"/>')
const RING = icon('<circle cx="10" cy="10" r="6.5"/>', 1.6)
const BANG = icon('<path d="M10 4v7.5M10 15.6v.1"/>')
const PAUSE = icon('<path d="M7 5v10M13 5v10"/>', 2.4)
const GO = icon('<path d="m8 5 5 5-5 5"/>')
const SPIN = '<i class="spin" aria-hidden="true"></i>'

const logo = (top, bottom, middle) =>
  `<path d="M33.27 19.82a13.7 13.7 0 0 1 0 27.4H0l.03-.11 21.5-27.29h11.74Z" fill="${bottom}"/>
  <path d="M16.23 31.57a13.7 13.7 0 0 1 0-27.4H49.5l-.03.11-21.5 27.29H16.23Z" fill="${top}"/>
  <path d="M33.25 19.82c1.22 0 2.42.17 3.58.48l-8.88 11.27H16.2c-1.22 0-2.42-.17-3.57-.48l8.88-11.27h11.74Z" fill="${middle}"/>`

/** The one drawing: the owner's computer. Its screen fills as the agent moves in. */
function art(level, { size = '', cloud = false, lit = false, warn = false } = {}) {
  const height = 114 * level
  const top = 121 - height
  const sky = !cloud
    ? ''
    : `<path d="M99 38a13 13 0 0 1 2-25.8A21 21 0 0 1 141 15a12 12 0 0 1 3 23.7A12 12 0 0 1 142 38H99Z" fill="${lit ? 'var(--accent)' : 'var(--metal2)'}"/>
  ${lit ? '' : '<path d="M124 44v16m0 0-6-6m6 6 6-6" stroke="var(--accent)" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"/>'}`
  return `<svg class="art ${cloud ? 'sky' : size}" viewBox="0 ${cloud ? -10 : 0} 248 ${cloud ? 222 : 148}" fill="none" aria-hidden="true">
  <g transform="translate(0 ${cloud ? 66 : 0})">
  <rect x="34" y="2" width="180" height="124" rx="10" fill="var(--metal)"/><rect x="40" y="8" width="168" height="112" rx="5" fill="var(--screen)"/>
  <clipPath id="screen"><rect x="39.5" y="7.5" width="169" height="113" rx="5.5"/></clipPath>
  <clipPath id="above"><rect x="40" y="0" width="168" height="${top}"/></clipPath>
  <clipPath id="below"><rect x="40" y="${top}" width="168" height="${height + 4}"/></clipPath>
  <g clip-path="url(#screen)"><rect x="39" y="${top}" width="170" height="${height}" fill="${warn ? '#ffd147' : '#c5e756'}"/>
  <g clip-path="url(#above)"><g transform="translate(99 38)">${logo('#c5e756', '#fff', '#555848')}</g></g>
  <g clip-path="url(#below)"><g transform="translate(99 38)">${logo('#fff', '#12160a', '#59603f')}</g></g></g>
  <path d="M8 126h232v5a13 13 0 0 1-13 13H21a13 13 0 0 1-13-13v-5Z" fill="var(--metal2)"/><path d="M100 126h48a7 7 0 0 1-7 7h-34a7 7 0 0 1-7-7Z" fill="var(--metal)"/></g>${sky}</svg>`
}

// ---- parts ----

/** `action` as `view.rs::Action` reads it; `copy` is a text for the clipboard. */
const press = (action, copy) =>
  (action ? ` data-act="${esc(JSON.stringify(typeof action === 'string' ? { action } : action))}"` : '') +
  (copy ? ` data-copy="${esc(copy)}"` : '')
/** Takes no second press before the program answers: see `HOLD_MS` in `app.js`. */
const HOLD = ' data-hold'
const btn = (label, action, kind = '', { copy, off, hold } = {}) =>
  `<button type="button" class="${kind}"${press(action, copy)}${off ? ' aria-disabled="true"' : ''}${hold ? HOLD : ''}>${label}</button>`
const h2 = (text) => `<h2 tabindex="-1">${text}</h2>`
const p = (text) => `<p>${text}</p>`
const note = (text) => `<p class="note">${text}</p>`
const wait = (text) => `<p class="wait">${SPIN}${text}</p>`
const pill = (kind, mark, text) => `<span class="pill ${kind}">${mark}${text}</span>`
const code = (text) => `<div class="code">${text === null || text === undefined ? SPIN : esc(text)}</div>`
const list = (kind, items) => `<ol class="${kind}">${items.map((item) => `<li>${item}</li>`).join('')}</ol>`
// A drawing goes with centred text; a list or a form is set left.
/** Only a sign-in for a report can be left: without the other one there is nothing to go on with. */
const cancel = (view, t) => (view.cancel ? btn(t('btn.cancel'), 'back', 'bare') : '')
const pic = (...parts) => `<div class="grow mid">${parts.join('')}</div>`
const form = (...parts) => `<div class="grow">${parts.join('')}</div>`
const end = (...parts) => `<div class="end">${parts.join('')}</div>`
/** The quiet last line: the version, and what should not compete with the buttons. */
const fine = (t, view, ...buttons) => `<div class="fine"><span>${t('version', { version: view.version })}</span>${buttons.join('')}</div>`
const row = (title, text, control) => `<div class="row"><div><b>${title}</b><small>${text}</small></div>${control}</div>`
const toggle = (label, action, on, off) =>
  `<button type="button" class="sw" role="switch" aria-checked="${on === true}" aria-label="${label}"${press({ action, on: !on })}${off ? ' aria-disabled="true"' : ''}></button>`
const cloudWay = (t, kind = '') => btn(t('btn.use_cloud'), 'use_cloud', kind) + note(t('cloud_note'))

const PLANS = { chatgpt: 'ChatGPT', claude: 'Claude' }
const CHATS = { whatsapp: 'WhatsApp', telegram: 'Telegram' }
const STEPS = ['prepare', 'download', 'start']
const stepOf = (phase) => (phase === 'unpack' ? 1 : Math.max(0, STEPS.indexOf(phase)))
const removeHere = (t) => btn(t('btn.remove_here'), 'ask_remove', 'bare')
/** The agent is changing to a new version, waits for the owner's plan or works. */
const homeState = (view) => (view.updating ? 'updating_' : view.plan_signed_out && PLANS[view.plan] ? 'waiting_' : '')
/** A tray menu can be missing on Linux, so the window has the tray's way out. */
const leave = (t, view) => (view.os === 'linux' ? [btn(t('btn.quit'), 'quit', 'link')] : [])

// ---- the agent, looked at closely ----

/** What the agent is busy with, for the texts: which one, and what they have to name. */
function busy({ doing, plan }) {
  if (!doing) return null
  if (doing.kind === 'limit') return PLANS[plan] ? { state: 'limit', plan: PLANS[plan] } : { state: 'idle' }
  const channel = CHATS[doing.channel ?? doing.kind]
  if (doing.kind === 'waiting') return { state: channel ? 'waiting' : 'waiting_other', channel }
  if (channel) return { state: 'messenger', channel }
  return { state: ['idle', 'chat', 'task'].includes(doing.kind) ? doing.kind : 'work' }
}

/** How the agent is, in the place of a pill, and the way to know more. */
function live(view, t) {
  const now = busy(view)
  const [kind, mark, text] =
    view.screen === 'offline'
      ? ['warn', BANG, t('pill.no_connection')]
      : homeState(view) === 'waiting_'
        ? ['warn', BANG, t('pill.not_working')]
        : now?.state === 'limit'
          ? ['warn', BANG, t('doing.limit')]
          : now
            ? ['ok', now.state === 'idle' ? TICK : SPIN, t(`doing.${now.state}`, now)]
            : ['ok', TICK, t('pill.working')]
  return `<button type="button" class="pill ${kind}"${press('details')}>${mark}<span>${text}</span><b>${t('btn.details')}</b>${GO}</button>`
}

/** Telegram does not accept the bot's token: waiting does not help, a new one does. */
const refused = ({ channel, connected, reason }) => channel === 'telegram' && !connected && reason === 'bot_token'

const failure = (kind) => kind === 'failed' || kind.endsWith('_failed')
/** A line of the history, or nothing for what only a newer agent can tell. */
function happened(event, t, clock) {
  const { kind, name, version } = event
  const channel = CHATS[event.channel]
  const plan = PLANS[event.provider]
  const duration = clock.lasted(event.seconds)
  const about = { name, version, channel, plan, duration }
  const took = duration ? '_took' : ''
  const key = {
    started: '', stopped: '', failed: '', offline: '', online: '', chat_failed: '', updated: version ? '' : null,
    chat: took, messenger: channel ? took : null,
    messenger_failed: channel ? '' : null, messenger_down: channel ? (refused(event) ? '_token' : '') : null, messenger_up: channel ? '' : null, messenger_unlinked: channel ? '' : null,
    task: name ? took : '_unnamed', task_failed: name ? '' : '_unnamed',
    waiting: channel ? '' : '_other',
    plan: plan ? '' : '_credits', limit: plan ? '' : null, limit_over: plan ? '' : null, plan_signed_out: plan ? '' : null,
  }[kind]
  return key === undefined || key === null ? '' : t(`event.${kind}${key}`, about)
}

/** Newest first, a heading for every day. */
function history(details, t, clock) {
  let day = null
  const lines = (details.events ?? []).flatMap((event) => {
    const what = happened(event, t, clock)
    if (!what || !clock.known(event.at)) return []
    const its = clock.day(event.at)
    const heading = its === day ? [] : [`<li class="day">${esc(its)}</li>`]
    day = its
    return [...heading, `<li${failure(event.kind) ? ' class="warn"' : ''}><time>${esc(clock.time(event.at))}</time><span>${what}</span></li>`]
  })
  return lines.length ? `<ul class="feed" tabindex="0" aria-label="${t('details.feed')}">${lines.join('')}</ul>` : ''
}

const NEWER = ['checking', 'downloading', 'latest', 'ready', 'asked']

const WINDOWS = ['5h', 'week']
/** What can stop the agent: the credits, or the limits of the owner's plan. Some plans have a limit
    of five hours and one of a week, some only the weekly one, and each has its own line. */
function limits(view, t, clock) {
  const { plan: usage, credits } = view.details ?? {}
  if (!PLANS[view.plan]) {
    if (typeof credits?.left !== 'number') return []
    const left = Math.floor(credits.left)
    const number = clock.number(left)
    const value = clock.ahead(credits.renews_at) ? t('details.credits_renew', { left: number, day: clock.date(credits.renews_at) }) : esc(number)
    return [{ label: t('details.credits'), value, bad: left <= 0 }]
  }
  if (!usage || view.plan_signed_out) return []
  const line = (label, used, reset) => {
    const bad = used >= 100
    const about = { percent: clock.percent(used), when: clock.reset(reset, t) }
    return { label: t(label), value: t(`details.limit_${bad ? 'out' : 'used'}${about.when ? '_reset' : ''}`, about), bad }
  }
  const lines = WINDOWS.flatMap((name) => {
    const its = (usage.windows ?? []).find(({ window }) => window === name)
    // Claude tells only while the agent works: a limit that has been reset since is untouched.
    return its ? [line(`details.limit_${name}`, clock.known(its.reset_at) && !clock.ahead(its.reset_at) ? 0 : its.used_percent, its.reset_at)] : []
  })
  const stopped = usage.state === 'limit_reached' && (!clock.known(usage.resumes_at) || clock.ahead(usage.resumes_at))
  return stopped && !lines.some(({ bad }) => bad) ? [line('details.limit', 100, usage.resumes_at), ...lines] : lines
}

/** One line per thing that is known, and none for what is not. */
function facts(view, t, size, clock) {
  const { online, details } = view
  const lines = []
  const add = (label, value, { bad, button = '' } = {}) => lines.push(`<dt>${label}</dt><dd${bad ? ' class="warn"' : ''}><span>${value}</span>${button}</dd>`)
  const events = details?.events ?? []
  const last = events.find(({ kind }) => kind === 'offline' || kind === 'online')
  const lost = !online && last?.kind === 'offline' && clock.known(last.at)
  const off = lost ? t('details.cloud_off_since', { moment: clock.moment(last.at) }) : t('details.cloud_off')
  add(t('details.cloud'), online ? t('details.cloud_on') : off, { bad: !online })
  add(t('details.paid'), t(`brain.${PLANS[view.plan] ? view.plan : 'credits'}`))
  const limited = limits(view, t, clock)
  for (const { label, value, bad } of limited) add(label, value, { bad })
  const seen = PLANS[view.plan] ? details?.plan?.limits_observed_at : details?.credits?.observed_at
  if (limited.length && clock.known(seen)) lines.push(`<dd class="seen">${t('details.seen', { moment: clock.moment(seen) })}</dd>`)
  if (details?.next_task && clock.known(details.next_task.at)) add(t('details.next'), t('details.next_value', { when: clock.when(details.next_task.at, t), name: details.next_task.name }))
  for (const its of details?.messengers ?? []) {
    if (!CHATS[its.channel]) continue
    const state = its.connected ? 'connected' : refused(its) ? 'token_refused' : 'unavailable'
    add(CHATS[its.channel], t(`details.${state}`), { bad: !its.connected, button: refused(its) ? btn(t('btn.fix'), 'open_messengers', 'small') : '' })
    if (refused(its)) lines.push(`<dd class="seen help">${t('details.token_help')}</dd>`)
  }
  if (clock.known(details?.up_since)) add(t('details.up'), t('details.since', { moment: clock.moment(details.up_since) }))
  const newer = view.needs_bytes ? t('newer.no_space', { size: size(view.needs_bytes, 'ceil') }) : NEWER.includes(view.newer) ? t(`newer.${view.newer}`) : ''
  const version = [details?.version ? esc(details.version) : '', newer].filter(Boolean).join(', ')
  const button = view.newer === 'ready' && !view.needs_bytes ? btn(t('btn.update'), 'update_agent', 'small') : ''
  if (version) add(t('details.version'), version, { button })
  return `<dl class="facts">${lines.join('')}</dl>`
}

/** `telling` is the window's own: the program hears of the form when it is sent. */
function tellForm(view, t) {
  const off = view.said === 'sending'
  return `<div class="tell"><label for="what">${t('tell.what')}</label>
    <textarea id="what" data-own rows="4" maxlength="1500" placeholder="${t('tell.example')}"></textarea>
    <div class="foot"><button type="button" data-own-act="untell">${t('btn.cancel')}</button>${btn(t('btn.send'), { action: 'tell', text: '' }, 'main', { off })}</div>
    <p class="under">${view.said === 'not_sent' ? t('details.not_sent') : off ? t('details.sending') : t('tell.note')}</p></div>`
}

function said(view, t) {
  if (view.said === 'saved') return view.folder ? t('details.saved', { folder: view.folder }) : ''
  return ['saving', 'not_saved', 'sending', 'sent', 'not_sent'].includes(view.said) ? t(`details.${view.said}`) : t('details.log_note')
}

// ---- screens ----

const S = {
  looking: (view, t) => pic(art(0), h2(t('looking.title')), wait(t('looking.wait'))),
  welcome: (view, t, size) =>
    pic(art(0), h2(t('welcome.title')), p(t('welcome.text'))) +
    end(
      btn(t('btn.install'), 'next', 'main', { hold: true }),
      note(t('welcome.note', { download: size(view.download_bytes), space: size(view.disk_bytes) })),
    ) +
    fine(t, view),
  found: (view, t) =>
    pic(art(1), pill('ok', TICK, t('pill.working')), h2(t('found.title')), p(t('found.text'))) +
    end(btn(t('btn.continue'), 'next', 'main')),

  permission: (view, t) =>
    pic(art(0.06), h2(t('permission.title')), p(t('permission.text')), view.stops_others ? note(t('permission.others')) : '') + end(btn(t('btn.continue'), 'next', 'main')),
  denied: (view, t) =>
    pic(art(0.06, { warn: true }), h2(t('denied.title')), p(t('denied.text'))) +
    end(btn(t('btn.try_again'), 'next', 'main'), cloudWay(t)),
  restart: (view, t) =>
    pic(art(0.12), h2(t('restart.title')), p(t('restart.text'))) +
    end(btn(t('btn.restart'), 'restart', 'main'), note(t('restart.note'))),
  signin: (view, t) =>
    pic(
      art(0.12, { size: 'small' }),
      h2(t('signin.title')),
      view.cancel ? p(t('signin.report')) : '',
      p(t(view.code ? 'signin.text' : 'signin.asking_text')),
      code(view.code),
      wait(t(view.code ? 'signin.wait' : 'signin.asking')),
    ) + end(btn(t('btn.open_page'), 'open_page', '', { off: !view.code }), cancel(view, t)),
  expired: (view, t) =>
    pic(art(0.12, { warn: true }), h2(t('expired.title')), p(t('expired.text'))) +
    end(btn(t('btn.new_code'), 'next', 'main'), cancel(view, t)),
  cloud: (view, t) =>
    pic(art(0.12, { cloud: true }), h2(t('cloud.title')), p(t('cloud.text')), p(t('cloud.keeps'))) +
    end(btn(t('btn.move_here'), 'move_here', 'main'), btn(t('btn.stay_in_cloud'), 'stay_in_cloud', 'bare')),
  no_internet: (view, t) =>
    pic(
      art(0.12, { warn: true }),
      pill('warn', BANG, t('pill.no_connection')),
      h2(t('offline.title')),
      p(t('no_internet.text')),
    ) + end(btn(t('btn.try_again'), 'next'), cancel(view, t)),

  // "No more questions" is not true yet while Windows gets ready: its own question can still come.
  installing: (view, t, size) => {
    const at = stepOf(view.phase)
    const now =
      view.phase === 'unpack'
        ? t('installing.unpacking')
        : ['prepare', 'download'].includes(view.phase) && view.total_bytes > 0
          ? t('installing.bytes', { done: size(view.done_bytes), total: size(view.total_bytes) })
          : ''
    const steps = STEPS.map((step, i) => {
      const [kind, mark] = i < at ? ['done', TICK] : i === at ? ['now', SPIN] : ['', RING]
      return `<li class="${kind}"${i === at ? ' aria-current="step"' : ''}>${mark}${t(`installing.${step}`)}${i === at && now ? `<span>${now}</span>` : ''}</li>`
    })
    const percent = Math.min(100, Math.max(0, Number(view.percent) || 0))
    const asks = { permit: 'permit_', prepare: view.os === 'win' ? 'prepare_' : '' }[view.phase] ?? ''
    return form(
      art(0.12 + percent * 0.008),
      h2(t('installing.title')),
      p(t(`installing.${asks}text`)),
      `<div class="meter" role="progressbar" aria-label="${t('installing.title')}" aria-valuenow="${percent}" aria-valuemin="0" aria-valuemax="100"><svg preserveAspectRatio="none" viewBox="0 0 100 1"><rect width="${percent}" height="1"/></svg></div>`,
      `<ul class="steps">${steps.join('')}</ul>`,
    )
  },
  moving: (view, t) =>
    pic(art(0.95, { cloud: true }), h2(t('moving.title')), p(t('moving.text')), wait(t('moving.wait'))),

  home: (view, t, size) => {
    const changing = view.updating
    const plan = PLANS[view.plan]
    const state = homeState(view)
    const waits = state === 'waiting_'
    const choose = (label, kind = '') => btn(label, 'choose_plan', kind, { off: changing })
    const thinking = plan
      ? row(
          t('home.plan', { plan }),
          t('home.plan_text'),
          waits ? choose(t('btn.sign_in_again'), 'main') : choose(t('home.plan_button')),
        )
      : row(t('home.credits'), t('home.credits_text'), choose(t('home.credits_button')))
    return (
      pic(
        art(1, { size: 'small', warn: waits }),
        changing ? pill('off', SPIN, t('pill.updating')) : live(view, t),
        h2(t(`home.${state}title`)),
        p(
          view.needs_bytes && !state
            ? t('home.no_space', { size: size(view.needs_bytes) })
            : t(`home.${state}text`, { plan }),
        ),
      ) +
      `<div class="rows">${thinking}` +
      row(t('home.autostart'), t('home.autostart_text'), toggle(t('home.autostart'), 'set_autostart', view.autostart, changing)) +
      row(t('home.awake'), t('home.awake_text'), toggle(t('home.awake'), 'set_keep_awake', view.keep_awake, changing)) +
      '</div>' +
      `<div class="foot">${btn(t('btn.chat'), 'chat', waits ? '' : 'main', { off: changing })}${btn(t('btn.stop'), 'stop', '', { off: changing })}</div>` +
      fine(t, view, btn(t('btn.remove_here'), 'ask_remove', 'link', { off: changing }))
    )
  },
  offline: (view, t) =>
    pic(
      art(1, { warn: true }),
      live(view, t),
      h2(t('offline.title')),
      p(t('offline.text')),
    ) + end(btn(t('btn.stop'), 'stop')),
  details: (view, t, size, clock) => {
    const { online, details } = view
    const now = busy(view)
    const full = now?.state === 'limit'
    const until = full ? clock.when(view.doing.until, t) : ''
    const waits = online && view.plan_signed_out && PLANS[view.plan]
    const when = clock.when(view.doing?.since, t)
    const [title, text] = !online
      ? [t('offline.title'), t('offline.text')]
      : waits
        ? [t('home.waiting_title'), t('home.waiting_text', { plan: waits })]
        : !now
          ? [t('home.title'), t('home.text')]
          : full
            ? [t('event.limit', now), t(until ? 'details.full_until' : 'details.full', { when: until })]
            : now.state === 'idle'
              ? [t('details.idle_title'), t('details.idle_text')]
              : now.channel && now.state === 'waiting'
                ? [t('details.waiting_title', now), t('details.waiting_text')]
                : now.state === 'waiting_other'
                  ? [t('details.waiting_other_title'), t('details.waiting_text')]
                  : [
                      t(`details.${now.state}_title`, now),
                      !when ? '' : now.state === 'task' && view.doing.name ? t('details.task_text', { name: view.doing.name, when }) : t('details.began', { when }),
                    ]
    const mark = !online ? pill('warn', BANG, t('pill.no_connection')) : waits || full ? pill('warn', BANG, t('pill.not_working')) : pill('ok', TICK, t('pill.working'))
    const held = view.said === 'saving' || view.said === 'sending'
    const past = details ? history(details, t, clock) || note(t('details.empty')) : view.old ? note(t('details.old')) : SPIN
    return (
      `<div class="top"><button type="button" class="link"${press('back')}>${GO}${t('btn.back')}</button>${mark}</div>` +
      h2(title) +
      (text ? p(text) : '') +
      (view.telling ? tellForm(view, t) : facts(view, t, size, clock)) +
      `<div class="past">${past}</div>` +
      (view.telling
        ? ''
        : `<div class="foot">${btn(t('details.save'), 'save_log', '', { off: held })}<button type="button" data-own-act="tell"${held ? ' aria-disabled="true"' : ''}>${t('details.tell')}</button></div>` +
          `<p class="under${['saved', 'sent'].includes(view.said) ? ' ok' : ''}">${said(view, t)}</p>`)
    )
  },
  starting: (view, t) => pic(art(0.5), h2(t('starting.title')), wait(t('starting.wait'))),
  stopping: (view, t) => pic(art(0.5), h2(t('stopping.title')), wait(t('stopping.wait'))),
  stopped: (view, t) =>
    pic(art(0), pill('off', PAUSE, t('pill.stopped')), h2(t('stopped.title')), p(t('stopped.text'))) +
    end(btn(t('btn.start'), 'start', 'main'), removeHere(t)) +
    fine(t, view, ...leave(t, view)),
  standby: (view, t) =>
    pic(
      art(0, { cloud: true, lit: true }),
      pill('off', '', t('pill.in_cloud')),
      h2(t('standby.title')),
      p(t('standby.text')),
    ) +
    end(btn(t('btn.move_here'), 'move_here', 'main'), btn(t('standby.remove'), 'ask_remove', 'bare')) +
    fine(t, view, ...leave(t, view)),
  elsewhere: (view, t) =>
    pic(art(0), pill('off', '', t('pill.elsewhere')), h2(t('elsewhere.title')), p(t('elsewhere.text'))) +
    end(btn(t('btn.chat'), 'chat', 'main'), removeHere(t)),
  signed_out: (view, t) =>
    pic(
      art(1, { warn: true }),
      pill('warn', BANG, t('pill.signed_out')),
      h2(t('signed_out.title')),
      p(t('signed_out.text')),
    ) + end(btn(t('btn.sign_in'), 'next', 'main'), removeHere(t)),
  blocked: (view, t) => {
    const reason = BLOCKS.includes(view.reason) ? view.reason : 'other'
    const off = reason === 'stopped'
    return (
      pic(
        art(off ? 0 : 1, { warn: true }),
        off ? pill('off', PAUSE, t('pill.stopped')) : pill('warn', BANG, t('pill.not_working')),
        h2(t(`blocked.${reason}.title`)),
        p(t(`blocked.${reason}.text`)),
      ) + end(btn(t(`blocked.${reason}.button`), 'open_page', 'main'), removeHere(t))
    )
  },

  brain: (view, t) => {
    const pick = (plan) => {
      const used = view.plan === plan
      const credits = plan === 'credits'
      const out = used && !credits && view.plan_signed_out
      const does = out ? 'btn.sign_in_again' : `brain.${used ? 'in_use' : credits ? 'use' : 'connect'}`
      const about = out ? 'signed_out' : used && !credits ? 'again' : plan
      const inside = `<span><b>${t(`brain.${plan}`)}</b><small>${t(`brain.${about}_text`)}</small></span><em${out ? ' class="out"' : ''}>${t(does)}</em>`
      return used && credits
        ? `<div class="pick" aria-current="true">${inside}</div>`
        : `<button type="button" class="pick"${used ? ' aria-current="true"' : ''}${press({ action: 'use_plan', plan })}${credits ? HOLD : ''}>${inside}${GO}</button>`
    }
    return (
      form(
        h2(t('brain.title')),
        p(t('brain.text')),
        pick('credits'),
        pick('chatgpt'),
        pick('claude'),
        note(t('brain.note')),
      ) + end(btn(t('btn.back'), 'back'))
    )
  },
  chatgpt: (view, t) =>
    form(
      h2(t('chatgpt.title')),
      p(t('chatgpt.text')),
      code(view.code),
      wait(t(view.code ? 'chatgpt.wait' : 'chatgpt.asking')),
    ) +
    end(
      btn(t('chatgpt.button'), 'open_page', 'main', { copy: view.code, off: !view.code }),
      btn(t('btn.cancel_plan'), 'back', 'bare'),
    ),
  // The owner signs in inside Claude Code itself, shown as it is: the code never passes through a
  // field of ours. `pane.js` fills the box.
  claude: (view, t) =>
    form(
      h2(t('claude.title')),
      list('how', [
        t('claude.step1'),
        t('claude.step2'),
        t('claude.step3', { paste: t(view.os === 'mac' ? 'claude.paste.mac' : 'claude.paste.other') }),
      ]),
      `<div class="pane" data-own role="group" aria-label="${t('claude.box')}"><p class="wait">${SPIN}${t('claude.loading')}</p></div>`,
      note(t('claude.note')),
    ) + end(btn(t('btn.cancel_plan'), 'back', 'bare')),
  plan_failed: (view, t) => {
    const plan = PLANS[view.plan]
    return (
      pic(
        art(1, { warn: true }),
        h2(plan ? t('plan_failed.title', { plan }) : t('plan_failed.credits_title')),
        p(t('plan_failed.text')),
      ) + end(btn(t('btn.try_again'), 'next', 'main'), btn(t('btn.back'), 'back', 'bare'))
    )
  },

  virt: (view, t) =>
    form(
      pill('warn', BANG, t('pill.setting_off')),
      h2(t('virt.title')),
      p(t('virt.text')),
      list('how', [t('virt.step1'), t('virt.step2'), t('virt.step3')]),
    ) + end(btn(t('virt.button'), 'restart', 'main'), cloudWay(t)),
  disk: (view, t, size) => {
    const missing = view.need_bytes - view.free_bytes
    return (
      pic(
        art(0.98, { warn: true, size: 'medium' }),
        pill('warn', BANG, t('pill.no_space')),
        h2(missing > 0 ? t('disk.title', { size: size(missing, 'ceil') }) : t('disk.title_plain')),
        p(t('disk.text', { need: size(view.need_bytes), free: size(view.free_bytes, 'floor') })),
      ) + end(btn(t('btn.check_again'), 'next', 'main'), cloudWay(t))
    )
  },
  memory: (view, t, size) =>
    pic(
      art(0.98, { warn: true, size: 'medium' }),
      pill('warn', BANG, t('pill.no_memory')),
      h2(t('memory.title')),
      p(t('memory.text', { need: size(view.need_bytes), have: size(view.have_bytes, 'floor') })),
    ) + end(cloudWay(t, 'main')),
  old: (view, t) =>
    pic(
      art(0, { size: 'medium' }),
      pill('warn', BANG, t('pill.update_needed')),
      h2(t(`old.${view.os}.title`)),
      p(t(`old.${view.os}.text`)),
    ) + end(btn(t(`old.${view.os}.button`), 'open_page', 'main'), cloudWay(t)),
  processor: (view, t) =>
    pic(art(0, { size: 'medium' }), h2(t('processor.title')), p(t('processor.text'))) + end(cloudWay(t, 'main')),
  account: (view, t) =>
    pic(art(0.12, { warn: true, size: 'medium' }), h2(t('account.title')), p(t('account.text'))) +
    end(
      btn(t(view.copied ? 'account.copied' : 'account.button'), '', 'main', { copy: t.raw('account.note') }),
      btn(t('btn.check_again'), 'next'),
      cloudWay(t, 'bare'),
    ),
  applications: (view, t) =>
    form(
      art(0, { size: 'medium' }),
      h2(t('applications.title')),
      p(t('applications.text')),
      list('how', [t('applications.step1'), t('applications.step2'), t('applications.step3')]),
    ) + end(btn(t('btn.quit'), 'quit', 'main')),
  download: (view, t) =>
    pic(art(0.42, { warn: true }), h2(t('download.title')), p(t('download.text'))) +
    end(btn(t('btn.continue'), 'next', 'main')),
  failed: (view, t) => {
    const report = {
      sending: wait(t('failed.sending')),
      sent: `<p class="wait ok">${TICK}${t('failed.sent')}</p>`,
      not_sent: note(t('failed.not_sent')) + btn(t('failed.send'), 'send_report', 'bare'),
    }
    const what = view.removal ? 'removal_' : ''
    return (
      pic(art(0.92, { warn: true }), h2(t(`failed.${what}title`)), p(t(`failed.${what}text`))) +
      end(
        btn(t('btn.try_again'), 'next', 'main'),
        view.removal ? btn(t('btn.keep_agent'), 'back') : '',
        report[view.report] ?? btn(t('failed.send'), 'send_report', 'bare'),
      ) +
      fine(t, view, ...(view.removal ? [] : [btn(t('btn.remove_here'), 'ask_remove', 'link')]))
    )
  },
  movefail: (view, t) =>
    pic(
      art(0.95, { cloud: true, warn: true }),
      h2(t('movefail.title')),
      p(t('movefail.text')),
    ) + end(btn(t('btn.keep_waiting'), 'next', 'main'), btn(t('btn.stay_in_cloud'), 'stay_in_cloud', 'bare')),

  web: (view, t) =>
    pic(art(0, { cloud: true, lit: true }), h2(t('web.title')), p(t('web.text'))) +
    end(btn(t('btn.open_page'), 'open_page'), btn(t('btn.back'), 'back', 'bare')),
  remove: (view, t, size) =>
    form(
      h2(t('remove.title')),
      `<ul class="what"><li class="w">${BANG}<span>${t('remove.stops')}</span></li><li>${TICK}<span>${t('remove.keeps')}</span></li>` +
        (view.freed_bytes > 0 ? `<li>${TICK}<span>${t('remove.frees', { size: size(view.freed_bytes) })}</span></li>` : '') +
        '</ul>',
    ) + end(btn(t('btn.remove'), 'remove', 'danger', { hold: true }), btn(t('btn.cancel'), 'back')),
  removing: (view, t) => pic(art(0.5), h2(t('removing.title')), wait(t('removing.wait'))),
  removed: (view, t) =>
    pic(art(0), h2(t('removed.title')), p(t('removed.text'))) +
    end(btn(t('removed.button'), 'use_cloud', 'main'), btn(t('btn.close'), 'quit', 'bare')),
  updating: (view, t) => pic(art(0.5), h2(t('updating.title')), p(t('updating.text')), wait(t('updating.wait'))),
}

const BLOCKS = ['no_plan', 'own_assistant', 'plan_paused', 'no_credits', 'stopped', 'other']

export const SCREENS = Object.keys(S)

/** The texts as a function: `t(key, values)` is safe HTML, `t.raw` the text itself. */
function speaker(words) {
  const raw = (key, values = {}) =>
    (words[key] ?? '').replace(/\{(\w+)\}/g, (all, name) => (name in values ? values[name] : all))
  const t = (key, values) => esc(raw(key, values)).replace(/\*\*(.+?)\*\*/g, '<b>$1</b>')
  t.raw = raw
  return t
}

/** Bytes for a person: `640 MB`, `1.2 GB`, in the words of the language. */
function sizes(lang) {
  const format = (unit, digits, rounding) =>
    new Intl.NumberFormat(lang, { style: 'unit', unit, unitDisplay: 'short', maximumFractionDigits: digits, roundingMode: rounding })
  return (bytes, rounding) => {
    const mode = { ceil: 'ceil', floor: 'floor' }[rounding] ?? 'halfExpand'
    const value = Math.max(0, Number(bytes) || 0)
    const text = value < 999.5e6 ? format('megabyte', 0, mode).format(value / 1e6) : format('gigabyte', 1, mode).format(value / 1e9)
    return text.replace(/\s/g, '\u00a0')
  }
}

/** Times, days and durations as the language writes them; `now` is there for the tests. */
function clocks(lang, now) {
  const form = (options) => new Intl.DateTimeFormat(lang, options)
  const known = (at) => typeof at === 'string' && !Number.isNaN(Date.parse(at))
  const time = (at) => form({ hour: '2-digit', minute: '2-digit' }).format(new Date(at))
  const date = (at, month) => form({ day: 'numeric', month }).format(new Date(at))
  /** Midnights between the two; a day of 23 hours is a day too. */
  const daysAgo = (at) => {
    const [then, today] = [new Date(at), new Date(now)].map((day) => new Date(day.getFullYear(), day.getMonth(), day.getDate()))
    return Math.round((today - then) / 864e5)
  }
  const amount = (value, unit) => new Intl.NumberFormat(lang, { style: 'unit', unit, unitDisplay: 'short', maximumFractionDigits: 0 }).format(value).replace(/\s/g, '\u00a0')
  return {
    known,
    time,
    number: (value) => new Intl.NumberFormat(lang).format(value).replace(/\s/g, '\u00a0'),
    /** `5 Jan`. */
    date: (at) => date(at, 'short'),
    ahead: (at) => known(at) && Date.parse(at) > now,
    /** `Today`, `Yesterday`, `23 December`. */
    day(at) {
      const ago = daysAgo(at)
      const name = ago === 0 || ago === 1 ? new Intl.RelativeTimeFormat(lang, { numeric: 'auto' }).format(-ago, 'day') : date(at, 'long')
      return name.charAt(0).toLocaleUpperCase(lang) + name.slice(1)
    },
    /** `17:22`, or with the day when that is not today. */
    moment: (at) => (daysAgo(at) === 0 ? time(at) : form({ day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' }).format(new Date(at))),
    /** The same inside a sentence: `at 17:22`. Empty when it is not known. */
    when: (at, t) => (!known(at) ? '' : daysAgo(at) === 0 ? t.raw('time.today', { time: time(at) }) : t.raw('time.other', { day: date(at, 'short'), time: time(at) })),
    /** Of a limit: days ahead only the day matters. */
    reset(at, t) {
      if (!known(at) || Date.parse(at) <= now) return ''
      return Date.parse(at) - now < 864e5 ? this.when(at, t) : t.raw('time.day', { day: date(at, 'short') })
    },
    percent: (value) => new Intl.NumberFormat(lang, { style: 'percent' }).format(Math.min(100, Math.max(0, Number(value) || 0)) / 100),
    lasted(seconds) {
      if (!(seconds > 0)) return ''
      const minutes = Math.round(seconds / 60)
      if (seconds < 60) return amount(Math.max(1, seconds), 'second')
      if (minutes < 60) return amount(minutes, 'minute')
      return [amount(Math.floor(minutes / 60), 'hour'), minutes % 60 ? amount(minutes % 60, 'minute') : ''].filter(Boolean).join('\u00a0')
    },
  }
}

/** The window's HTML. A screen this file does not know comes from a newer program: it waits. */
export function draw(view, words, lang = 'en', now = Date.now()) {
  const screen = Object.hasOwn(S, view.screen) ? S[view.screen] : S.looking
  return screen(view, speaker(words), sizes(lang), clocks(lang, now))
}

/** What a screen reader says when the screen stays and something on it has changed. */
export function spoken(view, words) {
  const raw = speaker(words).raw
  if (view.screen === 'installing') return raw(view.phase === 'permit' ? 'installing.permit_text' : `installing.${STEPS[stepOf(view.phase)]}`)
  if (view.screen === 'signin' || view.screen === 'chatgpt') return view.code ?? ''
  if (view.screen === 'home') return raw(`home.${homeState(view)}title`)
  if (view.screen === 'failed') return ['sending', 'sent', 'not_sent'].includes(view.report) ? raw(`failed.${view.report}`) : ''
  if (view.screen === 'details') return view.said === 'saved' ? raw('details.saved', { folder: view.folder ?? '' }) : ['not_saved', 'sent', 'not_sent'].includes(view.said) ? raw(`details.${view.said}`) : ''
  if (view.screen === 'account' && view.copied) return raw('account.copied')
  return ''
}
