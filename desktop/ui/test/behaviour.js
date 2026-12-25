// What the window does, in a real browser: presses, focus, changes that must not disturb, and the
// Claude Code box. Run like `layout.js`.

import assert from 'node:assert/strict'

import { SAMPLES } from '../samples.js'
import { openBrowser } from './browser.js'

const browser = await openBrowser(process.argv[2] ?? 'chromium')
const errors = []
const options = { viewport: { width: 440, height: 640 }, colorScheme: 'dark' }
const open = (query) => browser.page({ lang: 'en', ...query }, options, errors)
const sent = (page) => page.evaluate(() => window.played.calls.splice(0))
const show = (page, view) => page.evaluate((next) => window.played.show(next), view)
/** Longer than the moment in which a new screen takes no presses. */
const settle = (page) => page.waitForTimeout(450)
const button = (page, name) => page.getByRole('button', { name })

const checks = {
  async 'the program is asked, heard and answered by the names it knows'() {
    const page = await browser.page({}, options, errors, () => {
      const calls = (window.calls = [])
      const heard = (window.heard = {})
      const answer = { os: 'win', version: '2.1.0', screen: 'signin', code: null }
      window.__TAURI__ = {
        event: { listen: async (name, handler) => (heard[name] = (payload) => handler({ payload })) },
        core: {
          invoke: async (command, args) => {
            calls.push([command, args])
            if (command !== 'view') return
            // A newer view overtakes the answer.
            heard.view({ ...answer, code: 'AAAA-BBBB' })
            await new Promise((done) => setTimeout(done, 50))
            return answer
          },
        },
      }
    })
    await settle(page)
    assert.equal(await page.locator('.code').textContent(), 'AAAA-BBBB')
    assert.equal(await page.evaluate(() => 'played' in window), false)
    await button(page, 'Open the page again').click()
    await page.evaluate(() => window.heard.view({ os: 'win', version: '2.1.0', screen: 'claude' }))
    await page.waitForSelector('.xterm-screen')
    await page.evaluate(() => window.heard.pane(btoa('\x1b[1mhello\x1b[0m')))
    await page.waitForFunction(() => document.querySelector('.xterm-rows').textContent.includes('hello'))
    await page.keyboard.type('xyz')
    const calls = await page.evaluate(() => window.calls)
    assert.deepEqual(calls.slice(0, 2), [['view', undefined], ['act', { action: { action: 'open_page' } }]])
    assert.deepEqual(calls.slice(-3).map((call) => call[1].action), [...'xyz'].map((text) => ({ action: 'pane_input', text })))
    return page
  },

  async 'a press is sent once, waits with a spinner and is free again with the next screen'() {
    const page = await open({ screen: 'permission' })
    await settle(page)
    await button(page, 'Continue').dblclick()
    await button(page, 'Continue').click()
    assert.deepEqual(await sent(page), [['act', { action: 'next' }]])
    assert.equal(await page.locator('[aria-busy]').count(), 1)
    await show(page, { screen: 'denied' })
    await button(page, 'Try again').click()
    assert.deepEqual(await sent(page), [], 'a new screen takes no press at once')
    await settle(page)
    await button(page, 'Try again').click()
    assert.deepEqual(await sent(page), [['act', { action: 'next' }]])
    return page
  },

  async 'a press that changes nothing locks the window for a moment only'() {
    const page = await open({ screen: 'restart' })
    await settle(page)
    const restart = button(page, 'Restart now')
    await restart.click()
    await page.waitForTimeout(2000)
    await restart.click()
    assert.deepEqual(await sent(page), [['act', { action: 'restart' }]])
    await page.waitForTimeout(2500)
    assert.equal(await page.locator('[aria-busy]').count(), 0)
    await restart.click()
    assert.deepEqual(await sent(page), [['act', { action: 'restart' }]])
    return page
  },

  async 'pages and the chat open without locking anything'() {
    const page = await open({ screen: 'blocked_no_credits' })
    await settle(page)
    await button(page, 'Add credits').click()
    assert.equal(await page.locator('[aria-busy]').count(), 0)
    await button(page, 'Remove from this computer').click()
    assert.deepEqual((await sent(page)).map((call) => call[1].action), ['open_page', 'ask_remove'])
    await show(page, { screen: 'home', plan: 'credits', plan_signed_out: false, autostart: true, keep_awake: true, updating: false })
    await settle(page)
    await button(page, 'Chat with your agent').click()
    await button(page, 'Stop agent').click()
    assert.deepEqual((await sent(page)).map((call) => call[1].action), ['chat', 'stop'])
    return page
  },

  async 'Remove is sent once however long the answer takes, and Cancel comes back'() {
    const page = await open({ screen: 'remove' })
    await settle(page)
    const remove = button(page, 'Remove')
    await remove.click()
    await page.waitForTimeout(4500)
    await remove.click()
    assert.deepEqual(await sent(page), [['act', { action: 'remove' }]])
    assert.equal(await remove.getAttribute('aria-busy'), 'true')
    await button(page, 'Cancel').click()
    assert.deepEqual(await sent(page), [['act', { action: 'back' }]])
    return page
  },

  async 'Install is sent once however long the answer takes'() {
    const page = await open({ screen: 'welcome' })
    await settle(page)
    await button(page, 'Install').click()
    await page.waitForTimeout(4500)
    await button(page, 'Install').click()
    assert.deepEqual(await sent(page), [['act', { action: 'next' }]])
    return page
  },

  async 'a new screen gives the focus to its title, and Enter there presses nothing'() {
    const page = await open({ screen: 'welcome' })
    await settle(page)
    await page.keyboard.press('Tab')
    await page.keyboard.press('Enter')
    assert.deepEqual(await sent(page), [['act', { action: 'next' }]])
    await show(page, { screen: 'restart' })
    assert.equal(await page.evaluate(() => document.activeElement.textContent), 'Restart to finish the setup')
    await settle(page)
    await page.keyboard.press('Enter')
    assert.deepEqual(await sent(page), [])
    return page
  },

  async 'progress changes only the numbers and says only the steps'() {
    const page = await open({ screen: 'installing' })
    const view = { screen: 'installing', phase: 'download', done_bytes: 7e8, total_bytes: 1.16e9, percent: 45 }
    await page.evaluate(() => {
      window.spinner = document.querySelector('.spin')
      window.said = []
      new MutationObserver(() => window.said.push(document.getElementById('say').textContent)).observe(document.getElementById('say'), { childList: true })
    })
    await show(page, view)
    await show(page, { ...view, done_bytes: 9e8, percent: 56 })
    assert.match(await page.locator('.steps span').textContent(), /^900\sMB of 1\.2\sGB$/)
    assert.equal(await page.getByRole('progressbar').getAttribute('aria-valuenow'), '56')
    assert.ok(await page.evaluate(() => window.spinner.isConnected), 'the spinner was drawn anew')
    await show(page, { ...view, phase: 'start', percent: 92 })
    assert.deepEqual(await page.evaluate(() => window.said), ['Start your agent'])
    return page
  },

  async 'a switch keeps the focus and turns with the answer'() {
    const page = await open({ screen: 'home' })
    await settle(page)
    const toggle = page.getByRole('switch', { name: 'Keep this computer awake' })
    await toggle.focus()
    await page.keyboard.press('Space')
    assert.deepEqual(await sent(page), [['act', { action: 'set_keep_awake', on: false }]])
    assert.equal(await toggle.getAttribute('aria-checked'), 'true', 'the program has not answered yet')
    await show(page, { screen: 'home', plan: 'credits', plan_signed_out: false, autostart: true, keep_awake: false, updating: false })
    assert.equal(await toggle.getAttribute('aria-checked'), 'false')
    assert.ok(await toggle.evaluate((node) => node === document.activeElement))
    await show(page, { screen: 'home', plan: 'credits', plan_signed_out: false, autostart: true, keep_awake: false, updating: true })
    await button(page, 'Stop agent').click({ force: true })
    assert.deepEqual(await sent(page), [], 'nothing is pressed during an update')
    return page
  },

  async 'a word to the support is typed in peace and stays until it has arrived'() {
    const page = await open({ screen: 'home' })
    await settle(page)
    await button(page, 'Details').click()
    assert.deepEqual(await sent(page), [['act', { action: 'details' }]])
    const { details } = SAMPLES
    await show(page, details)
    await settle(page)
    await button(page, 'Report a problem').click()
    assert.deepEqual(await sent(page), [], 'the program has not been told anything yet')
    const field = page.getByLabel('What happened?')
    assert.ok(await field.evaluate((node) => node === document.activeElement))
    await page.keyboard.type('No answer ')
    // The agent begins to work, and a line is added to the history.
    await show(page, SAMPLES.details_chat)
    await page.keyboard.type('since noon')
    assert.equal(await field.inputValue(), 'No answer since noon')

    // Looked away, and back.
    await button(page, 'Cancel').click()
    assert.ok(await button(page, 'Report a problem').evaluate((node) => node === document.activeElement))
    await show(page, SAMPLES.home)
    await show(page, details)
    await settle(page)
    await button(page, 'Report a problem').click()
    assert.equal(await field.inputValue(), 'No answer since noon')

    await button(page, 'Send').click()
    assert.deepEqual(await sent(page), [['act', { action: 'tell', text: 'No answer since noon' }]])
    await show(page, { ...details, said: 'sending' })
    await button(page, 'Send').click({ force: true })
    assert.deepEqual(await sent(page), [])
    await show(page, { ...details, said: 'not_sent' })
    assert.equal(await field.inputValue(), 'No answer since noon')
    assert.match(await page.locator('.under').textContent(), /not sent/)
    await button(page, 'Send').click()
    await show(page, { ...details, said: 'sent' })
    assert.equal(await field.count(), 0)
    assert.match(await page.locator('.under').textContent(), /Thank you/)
    await button(page, 'Report a problem').click()
    assert.equal(await field.inputValue(), '')
    return page
  },

  async 'the details change under the eyes and the buttons answer'() {
    const page = await open({ screen: 'details_signed_out' })
    await settle(page)
    const feed = page.getByRole('list', { name: 'What the agent has done' })
    await feed.evaluate((node) => (node.scrollTop = 120))
    const view = SAMPLES.details_signed_out
    const line = { ...view.details.events[0], kind: 'started' }
    await show(page, { ...view, newer: 'ready', details: { ...view.details, events: [line, ...view.details.events] } })
    assert.equal(await feed.evaluate((node) => node.scrollTop), 120)
    await button(page, 'Save the log').click()
    await button(page, 'Update').click()
    assert.equal(await page.locator('[aria-busy]').count(), 0, 'nothing is locked')
    await button(page, 'Back').click()
    assert.deepEqual((await sent(page)).map((call) => call[1].action), ['save_log', 'update_agent', 'back'])
    return page
  },

  async 'a refused bot token leads to the settings and locks nothing'() {
    const page = await open({ screen: 'details_token' })
    await settle(page)
    await button(page, 'Fix').click()
    assert.equal(await page.locator('[aria-busy]').count(), 0, 'nothing is locked')
    assert.deepEqual((await sent(page)).map((call) => call[1].action), ['open_messengers'])
    return page
  },

  async 'the code is copied and the page opened by one press'() {
    const page = await open({ screen: 'chatgpt' })
    await settle(page)
    await button(page, 'Copy the code').click()
    assert.deepEqual(await sent(page), [['copy', 'GR7K-Q2MX'], ['act', { action: 'open_page' }]])
    await show(page, { screen: 'account', os: 'linux' })
    await settle(page)
    await button(page, 'Copy the note').click()
    assert.match((await sent(page))[0][1], /subuid/)
    assert.equal(await button(page, 'Copied').count(), 1)
    return page
  },

  async 'Claude Code: bytes in and out, paste, copy, links'() {
    const page = await open({ screen: 'claude', os: 'linux', silent: '1' })
    await page.waitForSelector('.xterm-screen')
    assert.equal(await page.locator('.pane .wait').isVisible(), true)
    await sent(page)
    await page.evaluate(() =>
      window.played.pane('Visit \x1b]8;;https://claude.com/cai/oauth?a=1\x07a link\x1b]8;;\x07\r\nhttps://evil.example/x\r\n\x1b]8;;https://evil.example/\x07https://claude.ai/fake\x1b]8;;\x07\r\n> '),
    )
    await page.waitForTimeout(600)
    assert.equal(await page.locator('.pane .wait').count(), 0)
    const size = (await sent(page)).at(-1)
    assert.equal(size[1].action, 'pane_size')
    assert.ok(size[1].cols >= 40 && size[1].rows >= 10, JSON.stringify(size))
    assert.match(await page.locator('.xterm-rows').textContent(), /Visit\sa\slink/)

    await page.keyboard.type('a')
    await page.keyboard.press('Enter')
    assert.deepEqual((await sent(page)).map((call) => call[1].text), ['a', '\r'])

    await page.evaluate(() => {
      const source = document.body.appendChild(document.createElement('textarea'))
      source.value = 'CODE#STATE'
      source.select()
      document.execCommand('copy')
      source.remove()
    })
    const box = await page.locator('.pane').boundingBox()
    const at = (row) => [box.x + 70, box.y + 16 + row * 17]
    await page.mouse.click(...at(8))
    await page.keyboard.press('Control+KeyV')
    await page.waitForTimeout(200)
    assert.deepEqual((await sent(page)).map((call) => call[1].text), ['CODE#STATE'])

    const click = async (row) => {
      await page.mouse.move(...at(row))
      await page.waitForTimeout(300)
      await page.mouse.click(...at(row))
      return sent(page)
    }
    assert.deepEqual(await click(0), [['open_link', 'https://claude.com/cai/oauth?a=1']])
    assert.deepEqual(await click(1), [], 'another site in the open')
    assert.deepEqual(await click(2), [], 'another site under a good name')

    await page.keyboard.press('Control+KeyC')
    assert.deepEqual(await sent(page), [['act', { action: 'pane_input', text: '\x03' }]])
    await page.mouse.move(box.x + 11, at(0)[1])
    await page.mouse.down()
    await page.mouse.move(box.x + 180, at(0)[1], { steps: 4 })
    await page.mouse.up()
    await page.keyboard.press('Control+KeyC')
    const copied = await sent(page)
    assert.equal(copied.length, 1)
    assert.equal(copied[0][0], 'copy')

    await page.keyboard.press('Tab')
    assert.equal(await page.evaluate(() => document.activeElement.textContent), 'Cancel, change nothing')
    await show(page, { screen: 'brain', plan: 'credits', plan_signed_out: false })
    assert.equal(await page.locator('.xterm').count(), 0)
    return page
  },
}

let failed = 0
for (const [name, check] of Object.entries(checks)) {
  try {
    const page = await check()
    await page.close()
    console.log(`ok  ${name}`)
  } catch (error) {
    failed++
    console.log(`BAD ${name}\n${error.stack}`)
  }
}
await browser.close()
if (errors.length) console.log(errors.join('\n'))
process.exitCode = failed || errors.length ? 1 : 0
