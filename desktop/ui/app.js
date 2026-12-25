// The window: shows the views the program sends and sends back what is pressed. No decisions here.

import { draw, spoken } from './screens.js'

const LANGS = ['en', 'de', 'es', 'fr', 'pt', 'ru', 'zh']
/** These leave the screen as it is; after any other press the program is about to show a new one. */
const STAYS = ['open_page', 'chat', 'open_messengers', 'set_autostart', 'set_keep_awake', 'update_agent', 'save_log', 'tell']
/** The second half of a double click must not press what has just appeared under the pointer. */
const DEAF_MS = 400
/** A press can change nothing: Windows refused to restart, there is still no connection. Then the
 *  window takes the next one after this. */
const BUSY_MS = 4_000
/** Install, Remove and the change to credits: pressed twice by an impatient owner they would do more
 *  than was asked for. Theirs is a longer wait; the other buttons do not wait with them. */
const HOLD_MS = 30_000

const main = document.getElementById('screen')
const say = document.getElementById('say')

let view = null
/** What the program knows nothing about: the open form of a screen. */
let own = {}
/** The unsent words of the owner outlive a closed window. */
let draft = ''
let words = {}
/** The owner's language, and with their country: 9:30 in London is 9:30 AM in New York. */
let lang = 'en'
let locale = 'en'
let pane = null
let deafUntil = 0
let busyUntil = 0
let busy = 0

// ---- the program behind the window ----

function real({ core, event }) {
  const call = (command, args) => core.invoke(command, args).catch(() => {})
  let last = Promise.resolve()
  return {
    view: () => core.invoke('view'),
    onView: (show) => event.listen('view', ({ payload }) => show(payload)),
    onPane: (write) => event.listen('pane', ({ payload }) => write(payload)),
    // One after another: keys typed into Claude Code must arrive in their order.
    act: (action) => (last = last.then(() => call('act', { action }))),
    copy: (text) => call('copy', { text }),
    openLink: (url) => call('open_link', { url }),
  }
}

// ---- drawing ----

/** Turns the shown nodes into the new ones and touches only what differs, so the focus, a running
 *  spinner and the meter's motion survive a change of numbers. */
function morph(old, fresh) {
  if (old.nodeName !== fresh.nodeName) return old.replaceWith(fresh)
  if (old.nodeType === Node.TEXT_NODE) {
    if (old.data !== fresh.data) old.data = fresh.data
    return
  }
  if (old.hasAttribute('data-own')) return
  for (const { name } of [...old.attributes]) if (!fresh.hasAttribute(name)) old.removeAttribute(name)
  for (const { name, value } of fresh.attributes) if (old.getAttribute(name) !== value) old.setAttribute(name, value)
  morphChildren(old, fresh)
}

function morphChildren(old, fresh) {
  const shown = [...old.childNodes]
  const next = [...fresh.childNodes]
  next.forEach((node, i) => (shown[i] ? morph(shown[i], node) : old.append(node)))
  shown.slice(next.length).forEach((node) => node.remove())
}

function show(next) {
  const same = view?.screen === next.screen
  if (!same) own = {}
  // It has arrived.
  if (own.telling && view.said !== 'sent' && next.said === 'sent') {
    own = {}
    draft = ''
  }
  const html = document.createElement('template')
  html.innerHTML = draw({ ...next, ...own }, words, locale)
  const before = view && spoken(view, words)
  view = next
  free()
  if (same) {
    const focused = main.contains(document.activeElement)
    morphChildren(main, html.content)
    if (focused && !main.contains(document.activeElement)) focusTitle()
    const now = spoken(next, words)
    if (now !== before) say.textContent = now
    return
  }
  pane?.close()
  pane = null
  main.replaceChildren(html.content)
  main.scrollTop = 0
  say.textContent = ''
  deafUntil = performance.now() + DEAF_MS
  // The title, not the button: an Enter held down must not answer the next question.
  focusTitle()
  if (next.screen === 'claude') openPane()
}

const focusTitle = () => main.querySelector('h2')?.focus({ preventScroll: true })

function free() {
  clearTimeout(busy)
  busyUntil = 0
  main.querySelector('[aria-busy]')?.removeAttribute('aria-busy')
}

// ---- pressing ----

main.addEventListener('click', (event) => {
  const button = event.target.closest('button')
  if (!button || button.getAttribute('aria-disabled') === 'true' || button.hasAttribute('aria-busy')) return
  if (event.detail > 1 || performance.now() < Math.max(deafUntil, busyUntil)) return
  if (button.dataset.copy) copy(button.dataset.copy)
  if (button.dataset.ownAct) form(button.dataset.ownAct === 'tell')
  if (!button.dataset.act) return
  const action = JSON.parse(button.dataset.act)
  if (action.action === 'tell') action.text = draft
  if (!STAYS.includes(action.action)) {
    free()
    button.setAttribute('aria-busy', 'true')
    busyUntil = performance.now() + BUSY_MS
    busy = setTimeout(free, 'hold' in button.dataset ? HOLD_MS : BUSY_MS)
  }
  bridge.act(action)
})

/** Opens and closes the form for a word to the support. */
function form(telling) {
  own = { telling }
  show(view)
  const field = main.querySelector('textarea')
  if (field) field.value = draft
  ;(field ?? main.querySelector('[data-own-act=tell]')).focus()
}

main.addEventListener('input', ({ target }) => {
  if (target.id === 'what') draft = target.value
})

// The browser's own menu offers to reload the page; only paste and copy are of use here.
main.addEventListener('contextmenu', (event) => {
  if (!event.target.closest('.pane, .code, textarea')) event.preventDefault()
})

function copy(text) {
  bridge.copy(text)
  if (view.screen !== 'account') return
  show({ ...view, copied: true })
  setTimeout(() => view.screen === 'account' && show({ ...view, copied: false }), 2500)
}

// ---- Claude Code's window ----

/** Bytes that came before the pane was ready. */
let early = []

function toPane(base64) {
  if (pane) pane.write(base64)
  else early.push(base64)
}

async function openPane() {
  const box = main.querySelector('.pane')
  const { open, style } = await import('./pane.js')
  await style()
  if (!box.isConnected) return
  pane = open(box, bridge)
  early.splice(0).forEach(pane.write)
}

// ---- start ----

async function texts() {
  const speaks = (tag) => LANGS.includes(tag.slice(0, 2).toLowerCase())
  locale = bridge.lang ?? (navigator.languages ?? [navigator.language]).find(speaks) ?? 'en'
  lang = locale.slice(0, 2).toLowerCase()
  const read = async (name) => (await fetch(`i18n/${name}.json`)).json()
  const [english, own] = await Promise.all([read('en'), lang === 'en' ? {} : read(lang)])
  words = { ...english, ...own }
  document.documentElement.lang = lang
}

/** WebKit runs this file without waiting for the style sheet. */
async function styled() {
  const link = document.querySelector('link[rel=stylesheet]')
  if (!link.sheet) await new Promise((done) => (link.onload = link.onerror = done))
}

const bridge = window.__TAURI__ ? real(window.__TAURI__) : (await import('./samples.js')).player(location.search)
await Promise.all([texts(), styled()])
// Listen first: a view that comes while the first one is asked for is the newer one.
let heard = false
await bridge.onView((next) => {
  heard = true
  show(next)
})
await bridge.onPane(toPane)
const first = await bridge.view().catch(() => ({ screen: 'looking' }))
if (!heard) show(first)
