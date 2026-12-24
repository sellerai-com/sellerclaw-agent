// A real browser with the window's page in it, served under the program's own policy. Playwright is
// not a dependency of the window: PLAYWRIGHT names where it is, WEBKIT a WebKit to start.

import { createServer } from 'node:http'
import { readFile } from 'node:fs/promises'
import { extname } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('..', import.meta.url))
const TYPES = { '.html': 'text/html', '.js': 'text/javascript', '.mjs': 'text/javascript', '.css': 'text/css', '.json': 'application/json', '.woff2': 'font/woff2' }

const { app } = JSON.parse(await readFile(`${root}../src-tauri/tauri.conf.json`, 'utf8'))
const policy = Object.entries(app.security.csp).map((rule) => rule.join(' ')).join('; ')

export async function openBrowser(engine) {
  const playwright = await import(process.env.PLAYWRIGHT ?? 'playwright')
  const server = createServer(async (request, response) => {
    const path = new URL(request.url, 'http://x').pathname
    const body = await readFile(root + (path === '/' ? 'index.html' : path.slice(1))).catch(() => null)
    response.writeHead(body ? 200 : 404, { 'content-type': TYPES[extname(path)] ?? 'text/html', 'content-security-policy': policy })
    response.end(body)
  }).listen(0, '127.0.0.1')
  await new Promise((ready) => server.once('listening', ready))
  const browser = await playwright[engine].launch(engine === 'chromium' ? { channel: 'chrome' } : { executablePath: process.env.WEBKIT })
  return {
    /** A page on one screen; what goes wrong in it is added to `errors`. `program` runs before the
     *  page and stands in for Tauri. */
    async page(query, options, errors, program) {
      const page = await browser.newPage(options)
      page.on('pageerror', (error) => errors.push(error.message))
      page.on('console', (line) => line.type() === 'error' && errors.push(line.text()))
      if (program) await page.addInitScript(program)
      await page.goto(`http://127.0.0.1:${server.address().port}/?${new URLSearchParams(query)}`)
      await page.waitForSelector('h2')
      return page
    },
    async close() {
      await browser.close()
      server.close()
    },
  }
}
