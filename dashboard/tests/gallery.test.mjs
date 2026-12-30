import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { copyFile, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
// eslint-disable-next-line test/no-import-node-test -- This standalone dashboard uses node --test.
import { it } from 'node:test'
import { setTimeout as delay } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'

import { chromium } from 'playwright'

const root = fileURLToPath(new URL('../../', import.meta.url))

async function launch(dir) {
  const socket = createServer().listen(0, '127.0.0.1')
  await once(socket, 'listening')
  const address = `127.0.0.1:${socket.address().port}`
  await new Promise(resolve => socket.close(resolve))
  const origin = `http://${address}`
  const processEnv = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('KURA_')))
  const server = spawn(join(root, 'target/debug/kura'), [], {
    cwd: root,
    env: {
      ...processEnv,
      KURA_DATA: join(dir, 'data'),
      KURA_PHOTOS: join(dir, 'photos'),
      KURA_BIND: address,
      KURA_ORIGIN: origin,
    },
    stdio: ['ignore', 'inherit', 'inherit'],
  })
  const exited = once(server, 'exit')
  const stop = async () => {
    server.kill()
    await exited
  }
  for (let attempt = 0; attempt < 150 && server.exitCode === null; attempt++) {
    const up = await fetch(`${origin}/healthz`).catch(() => null)
    if (up?.ok) {
      return { origin, stop }
    }
    await delay(100)
  }
  await stop()
  throw new Error('Kura did not start')
}

it('publish, view, unpublish and restore without rebuilding the gallery', { timeout: 90000 }, async (t) => {
  const dir = await mkdtemp(join(tmpdir(), 'kura-browser-'))
  const { origin, stop } = await launch(dir)
  let browser
  t.after(async () => {
    await browser?.close()
    await stop()
    await rm(dir, { force: true, recursive: true })
  })
  browser = await chromium.launch()
  const errors = []
  const open = async () => {
    const page = await browser.newPage({ locale: 'en-US', viewport: { width: 1440, height: 900 } })
    page.setDefaultTimeout(15000)
    page.on('pageerror', e => errors.push(String(e)))
    page.on('response', (r) => {
      if (r.status() >= 400) {
        errors.push(`${r.status()} ${r.url()}`)
      }
    })
    // Only local assets are part of this test. No OAuth or third-party map requests.
    await page.route('**/*', route =>
      new URL(route.request().url()).origin === origin ? route.continue() : route.abort())
    return page
  }
  const page = await open()
  await page.goto(`${origin}/platform/`)
  assert.equal(await page.title(), 'Kura')
  assert.equal(await page.locator('input[name=title]').inputValue(), 'Kura')
  assert.equal((await page.request.get(`${origin}/platform/kura.svg`)).headers()['content-type'], 'image/svg+xml')
  const token = (await readFile(join(dir, 'data/setup-token'), 'utf8')).trim()
  await page.locator('input[name=token]').fill(token)
  await page.locator('input[name=title]').fill('Morning light')
  await page.locator('input[name=email]').fill('owner@example.org')
  await page.locator('input[name=password]').fill(randomUUID())
  await page.getByRole('button', { name: 'Create gallery' }).click()
  await page.locator('.nav-link').filter({ hasText: 'Settings' }).click()
  await page.locator('.advanced summary').click()
  await page.getByLabel('ICP registration number').fill('Kura ICP 123')
  await page.getByLabel('Region label placement').selectOption('floating')
  const saved = page.waitForResponse(
    response =>
      response.url() === `${origin}/api/admin/settings` && response.request().method() === 'PUT' && response.ok(),
  )
  await page.locator('.preferences .primary').click()
  await saved
  await page.locator('.nav-link').filter({ hasText: 'All photos' }).click()
  await page.locator('.top-actions .primary').click()
  const file = join(dir, 'shore.jpg')
  const jpeg = await page.evaluate(() => {
    const canvas = document.createElement('canvas')
    canvas.width = 300
    canvas.height = 180
    return canvas.toDataURL('image/jpeg').split(',')[1]
  })
  await writeFile(file, jpeg, 'base64')
  await page.locator('input[type=file]').setInputFiles(file)
  await page.locator('input[name=folder]').fill('沿海/冬')
  await page.locator('.upload-dialog input[name=tags]').fill('Ocean, Film')
  await page.locator('.upload-dialog .primary').click()
  await page.locator('.picture').click()
  const title = 'First light & sea'
  await page.locator('.editor-form input[name=title]').fill(title)
  const cancelled = once(page, 'dialog').then(([dialog]) => dialog.dismiss())
  await page.locator('.nav-link').filter({ hasText: 'Settings' }).click()
  await cancelled
  assert.equal(await page.locator('.editor-form input[name=title]').inputValue(), title)
  await page.locator('.editor-form .primary').click()
  await page.getByRole('button', { name: title, exact: true }).waitFor()

  const visitor = await open()
  await visitor.goto(`${origin}/`, { waitUntil: 'domcontentloaded' })
  const manifest = await visitor.evaluate(() => window.__MANIFEST__)
  const upstream = JSON.parse(await readFile(join(root, 'gallery/upstream.json'), 'utf8'))
  assert.equal(manifest.version, upstream.manifestVersion)
  assert.equal(manifest.data.length, 1)
  const photo = manifest.data[0]
  assert.equal(photo.title, title)
  assert.deepEqual(photo.tags.sort(), ['Ocean', 'Film', '沿海', '冬'].sort())
  await visitor.waitForFunction(() => Array.from(document.images).some(img => img.naturalWidth === 300))
  assert.equal(await visitor.evaluate(() => window.__SITE_CONFIG__.viewer.regions.labelPlacement), 'floating')
  await visitor.getByText('Kura ICP 123').waitFor()
  const loaded = visitor.waitForResponse(response => response.url() === origin + photo.originalUrl && response.ok())
  await visitor.goto(`${origin}/photos/${photo.id}`, { waitUntil: 'domcontentloaded' })
  await (await loaded).finished()
  await visitor.waitForFunction(() => !document.getElementById('splash-screen'))
  assert.equal((await visitor.request.get(origin + photo.originalUrl)).status(), 200)
  await page.getByRole('button', { name: 'Unpublish', exact: true }).click()
  await page.getByRole('dialog').getByRole('button', { name: 'Unpublish', exact: true }).click()
  await page.locator('.picture').waitFor({ state: 'detached' })
  assert.equal((await visitor.request.get(origin + photo.originalUrl)).status(), 404)

  await page.locator('.nav-link').filter({ hasText: 'Unpublished' }).click()
  await page.setViewportSize({ width: 390, height: 844 })
  await page.locator('.picture').click()
  await page.locator('.mobile-editor').getByRole('button', { name: 'Restore', exact: true }).click()
  await page.locator('.picture').waitFor({ state: 'detached' })
  assert.equal((await visitor.request.get(origin + photo.originalUrl)).status(), 200)
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 390)

  // Switch to an existing directory, scan its contents, and return to the
  // original library. The edited title and public URL must survive both swaps.
  await page.setViewportSize({ width: 1440, height: 900 })
  const directory = join(dir, 'photos', 'mountains')
  await mkdir(directory)
  await copyFile(file, join(directory, 'snow.jpg'))
  const selectLibrary = async (prefix) => {
    await page.locator('.nav-link').filter({ hasText: 'Settings' }).click()
    await page.locator('.panel-tabs').getByText('Storage').click()
    await page.getByLabel('Subfolder or prefix').fill(prefix)
    await page.getByRole('button', { name: 'Test connection' }).click()
    await page.getByText('Listing succeeded').waitFor()
    await page.locator('.preferences .primary').click()
    await page.getByRole('dialog').getByRole('button', { name: 'Save changes' }).click()
    await page.getByRole('dialog').waitFor({ state: 'detached' })
    await page.locator('.nav-link').filter({ hasText: 'All photos' }).click()
  }
  await selectLibrary('mountains')
  await page.getByText('Add your first photo').waitFor()
  assert.equal((await visitor.request.get(origin + photo.originalUrl)).status(), 404)
  await page.locator('.sync-action').click()
  await page.getByRole('dialog').getByRole('button', { name: 'Start sync' }).click()
  await page.getByRole('button', { name: 'snow', exact: true }).waitFor()
  await selectLibrary('')
  await page.getByRole('button', { name: title, exact: true }).waitFor()
  assert.equal((await visitor.request.get(origin + photo.originalUrl)).status(), 200)
  assert.deepEqual(errors, [])
})
