// Every state in every language, both looks and every system: nothing sticks out sideways, nothing is
// cut, the main button is in the window, and a smaller window scrolls to its end.
//   PLAYWRIGHT=/path/to/node_modules/playwright/index.mjs node test/layout.js [chromium|webkit]

import { readdir } from 'node:fs/promises'

import { ONLY_ON, OWN, SAMPLES } from '../samples.js'
import { openBrowser } from './browser.js'

const SIZE = { width: 440, height: 640 }
/** A low screen: the system makes the window smaller than it asks for. */
const LOW = { width: 440, height: 460 }

const engine = process.argv[2] ?? 'chromium'
const browser = await openBrowser(engine)
const langs = (await readdir(new URL('../i18n', import.meta.url))).map((file) => file.replace('.json', ''))
const problems = new Set()
let seen = 0

/** Runs in the page. */
function measure() {
  const main = document.querySelector('main')
  const box = main.getBoundingClientRect()
  const wrong = []
  if (document.documentElement.scrollWidth > innerWidth || main.scrollWidth > main.clientWidth) wrong.push('wider than the window')
  for (const node of main.querySelectorAll('h2,p,button,small,b,li,span,em,dt,dd,time,label,textarea,.pill,.row,.code')) {
    // The terminal keeps its own measures.
    if (node.closest('.xterm')) continue
    const at = node.getBoundingClientRect()
    if (at.width === 0 && at.height === 0) continue
    const name = `${node.tagName}.${node.className} "${node.textContent.slice(0, 30)}"`
    if (at.left < box.left - 0.5 || at.right > box.left + main.clientWidth + 0.5) wrong.push(`sticks out: ${name}`)
    if (node.scrollWidth > node.clientWidth + 1 && getComputedStyle(node).display !== 'inline') wrong.push(`cut: ${name}`)
  }
  const first = main.querySelector('h2').getBoundingClientRect()
  if (first.top < 0) wrong.push('the top cannot be reached')
  const scroll = main.scrollHeight - main.clientHeight
  main.scrollTop = scroll
  if (Math.max(...[...main.querySelectorAll('button')].map((button) => button.getBoundingClientRect().bottom)) > innerHeight + 0.5) wrong.push('the end cannot be reached')
  main.scrollTop = 0
  return { wrong, scroll }
}

await Promise.all(
  langs.flatMap((lang) =>
    ['dark', 'light'].map(async (colorScheme) => {
      const errors = []
      const page = await browser.page({ lang, screen: 'looking' }, { viewport: SIZE, colorScheme }, errors)
      for (const size of [SIZE, LOW]) {
        await page.setViewportSize(size)
        for (const [name, view] of Object.entries({ ...SAMPLES, ...OWN }))
          for (const os of ONLY_ON[name] ? [ONLY_ON[name]] : ['linux', 'mac', 'win']) {
            await page.evaluate((next) => window.played.show(next), { ...view, os })
            await page.evaluate(() => document.fonts.ready)
            const { wrong, scroll } = await page.evaluate(measure)
            if (size === SIZE && scroll > 1) wrong.push(`${scroll} px do not fit`)
            wrong.forEach((what) => problems.add(`${name} ${os} ${lang} ${colorScheme} ${size.height}: ${what}`))
            seen++
          }
      }
      errors.forEach((error) => problems.add(`${lang} ${colorScheme}: ${error}`))
      await page.close()
    }),
  ),
)

await browser.close()
console.log(`${engine}: ${seen} pictures, ${problems.size} problems`)
if (problems.size) console.log([...problems].join('\n'))
process.exitCode = problems.size ? 1 : 0
