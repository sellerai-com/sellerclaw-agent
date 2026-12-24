// The box on the `claude` screen: Claude Code's own terminal, shown as it is. The bytes pass through
// untouched and unread; nothing here is kept or logged.

import { FitAddon } from './vendor/addon-fit.mjs'
import { WebLinksAddon } from './vendor/addon-web-links.mjs'
import { Terminal } from './vendor/xterm.mjs'

const HOSTS = ['claude.ai', 'claude.com']
const ENDS = ['.claude.com', '.anthropic.com']

/** Only the pages Claude Code signs in at. The program checks the same once more. */
export function mayOpen(link) {
  if (!URL.canParse(link)) return false
  const { protocol, hostname, username, port } = new URL(link)
  if (protocol !== 'https:' || username || port) return false
  return HOSTS.includes(hostname) || ENDS.some((end) => hostname.endsWith(end))
}

/** Without its style sheet the terminal draws everything twice. */
export function style() {
  if (document.querySelector('link[href="vendor/xterm.css"]')) return
  const link = document.createElement('link')
  link.rel = 'stylesheet'
  link.href = 'vendor/xterm.css'
  return new Promise((loaded) => {
    link.onload = link.onerror = loaded
    document.head.append(link)
  })
}

export function open(box, bridge) {
  const link = { activate: (_event, url) => mayOpen(url) && bridge.openLink(url) }
  const terminal = new Terminal({
    cols: 56,
    rows: 12,
    fontSize: 12,
    lineHeight: 1.25,
    fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, "DejaVu Sans Mono", "Liberation Mono", monospace',
    theme: { background: '#060708', foreground: '#cdcecf', cursor: '#c5e756', cursorAccent: '#060708', selectionBackground: '#4a5a20' },
    scrollback: 500,
    screenReaderMode: true,
    linkHandler: link,
  })
  const fit = new FitAddon()
  terminal.loadAddon(fit)
  terminal.loadAddon(new WebLinksAddon(link.activate))
  terminal.attachCustomKeyEventHandler((event) => {
    const command = event.ctrlKey || event.metaKey
    // The place of the key too: on a Russian keyboard the same key says `м`.
    const letter = (name) => command && (event.key.toLowerCase() === name || event.code === `Key${name.toUpperCase()}`)
    // Left to the browser: paste comes back as text, Tab leaves the box.
    if (letter('v') || event.key === 'Tab') return false
    // Copies a selection; without one Ctrl+C means what it always means to Claude Code.
    if (letter('c') && terminal.hasSelection()) {
      if (event.type === 'keydown') {
        bridge.copy(terminal.getSelection())
        terminal.clearSelection()
      }
      event.preventDefault()
      return false
    }
    return true
  })
  terminal.open(box)
  terminal.onData((text) => bridge.act({ action: 'pane_input', text }))

  const resize = () => {
    fit.fit()
    bridge.act({ action: 'pane_size', cols: terminal.cols, rows: terminal.rows })
  }
  const watch = new ResizeObserver(resize)
  watch.observe(box)
  document.fonts.ready.then(() => terminal.focus())

  let silent = true
  return {
    write(base64) {
      if (silent) {
        // The program can only size the box once Claude Code runs in it.
        silent = false
        box.querySelector('.wait')?.remove()
        resize()
      }
      terminal.write(Uint8Array.from(atob(base64), (byte) => byte.charCodeAt(0)))
    },
    close() {
      watch.disconnect()
      terminal.dispose()
    },
  }
}
