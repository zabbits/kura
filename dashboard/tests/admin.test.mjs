import assert from 'node:assert/strict'
import { Buffer } from 'node:buffer'
import { execFileSync } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { mkdtemp, readFile, rename, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import process from 'node:process'
// eslint-disable-next-line test/no-import-node-test -- This standalone dashboard uses node --test.
import { it } from 'node:test'

import { chromium } from 'playwright'

import { launch, root } from './server.mjs'

const fixture = join(root, 'tests/fixtures/stripes.png')

async function dashboard(t, env = {}) {
  const dir = await mkdtemp(join(tmpdir(), 'kura-admin-'))
  const { origin, stop } = await launch(dir, env)
  const browser = await chromium.launch()
  t.after(async () => {
    await browser.close()
    await stop()
    await rm(dir, { recursive: true, force: true })
  })
  const context = await browser.newContext({ locale: 'en-US', reducedMotion: 'reduce' })
  context.setDefaultTimeout(8000)
  const page = await context.newPage()
  const token = (await readFile(join(dir, 'data/setup-token'), 'utf8')).trim()
  const admin = `${origin}/api/admin`
  const url = `${origin}/platform/`
  const response = await page.request.post(`${admin}/setup`, {
    data: { token, title: 'Kura', email: 'owner@example.org', password: randomUUID() },
  })
  assert.ok(response.ok())
  await page.goto(url)
  await page.locator('.studio').waitFor()
  return { browser, page, url, admin, dir }
}

function original(dir, id, ext) {
  return join(dir, 'photos', 'originals', id.slice(0, 2), `${id}.${ext}`)
}

async function addTags(form, tags) {
  const input = form.locator('input[name=tags]')
  for (const name of tags) {
    await input.fill(name)
    await input.press('Enter')
  }
}

async function upload(page, { files = fixture, tags = ['Test'] } = {}) {
  await page.locator('.top-actions .primary').click()
  await page.locator('input[type=file]').setInputFiles(files)
  assert.equal(await page.locator('.upload-dialog input[name=folder]').count(), 0)
  await addTags(page.locator('.upload-dialog'), tags)
  await page.locator('.upload-dialog .primary').click()
}

async function publish(page) {
  await upload(page)
  await page.waitForFunction(() => document.querySelector('.picture img')?.naturalWidth > 0)
}

it('keeps one set of actions in an empty library and shows search after the first upload', async (t) => {
  const { page } = await dashboard(t)
  await page.getByText('Add your first photo').waitFor()
  assert.equal(await page.getByRole('button', { name: 'Upload', exact: true }).count(), 1)
  assert.equal(await page.getByRole('button', { name: 'Sync storage', exact: true }).count(), 0)
  const search = page.getByRole('searchbox')
  assert.ok(await search.isHidden())
  await publish(page)
  await page.getByRole('button', { name: /Local storage .* · 1 photo$/ }).waitFor()
  await search.fill('no matching title')
  await page.getByText('No matching photos').waitFor()
  assert.ok(await search.isVisible())
  await page.getByRole('button', { name: 'Reset', exact: true }).click()
  await page.locator('.picture').waitFor()
})

it('retries a failed initial query without reloading the dashboard', async (t) => {
  const { page, admin, url } = await dashboard(t)
  for (const path of ['session', 'settings', 'summary']) {
    const endpoint = `${admin}/${path}`
    await page.route(endpoint, route => route.fulfill({ status: 503, json: { error: 'internal' } }))
    await page.goto(url)
    const retry = page.locator('.failure').getByRole('button', { name: 'Retry' })
    await retry.waitFor()
    await page.unroute(endpoint)
    await page.evaluate(() => { window.beforeRetry = true })
    const requests = []
    const record = r => requests.push(r.url())
    page.on('request', record)
    await retry.click()
    await page.locator('.studio').waitFor()
    page.off('request', record)
    assert.ok(await page.evaluate(() => window.beforeRetry))
    assert.ok(requests.includes(endpoint))
    if (path !== 'session') assert.ok(!requests.includes(`${admin}/session`))
  }
})

it('keeps active and waiting uploads across a summary outage and refreshes the cached count', async (t) => {
  const { page, admin } = await dashboard(t)
  await page.clock.install()
  const gate = Promise.withResolvers()
  let posts = 0
  let aborted = 0
  page.on('requestfailed', r => { if (r.url() === `${admin}/uploads`) aborted++ })
  await page.route(`${admin}/uploads`, async (route) => {
    if (++posts > 1) await gate.promise
    await route.continue()
  })
  const summary = `${admin}/summary`
  await page.route(summary, route => route.fulfill({ status: 503, json: { error: 'internal' } }))
  const buffer = await readFile(fixture)
  const files = Array.from({ length: 6 }, (_, i) => ({
    name: `keep-${i}.png`, mimeType: 'image/png', buffer: Buffer.concat([buffer, Buffer.from([i])]),
  }))
  try {
    await upload(page, { files })
    await page.locator('.notice.is-error').filter({ hasText: 'Couldn’t refresh' }).waitFor()
    assert.equal(posts, 4)
    assert.equal(await page.locator('.transfer-photo').count(), 6)
    assert.equal(await page.locator('.transfer-photo[data-state="waiting"]').count(), 2)
    assert.equal(await page.locator('.topbar .count').innerText(), '0')
    await page.unroute(summary)
    await page.clock.fastForward(10000)
    await page.getByRole('button', { name: /Local storage .* · 1 photo$/ }).waitFor()
  }
  finally {
    gate.resolve()
  }
  await page.locator('.picture').nth(5).waitFor()
  assert.equal(posts, 6)
  assert.equal(aborted, 0)
})

it('keeps the open draft on session and settings refresh errors and refetches on reconnect', async (t) => {
  const { page, admin } = await dashboard(t)
  await page.locator('.top-actions .primary').click()
  const input = page.locator('.upload-dialog input[name=tags]')
  await input.fill('Unsaved')
  const reconnect = () => page.evaluate(() => {
    window.dispatchEvent(new Event('offline'))
    window.dispatchEvent(new Event('online'))
  })
  const urls = ['session', 'settings'].map(path => `${admin}/${path}`)
  for (const url of urls) {
    await page.route(url, route => route.fulfill({ status: 503, json: { error: 'internal' } }))
  }
  await reconnect()
  await page.locator('.notice.is-error').filter({ hasText: 'Couldn’t refresh' }).waitFor()
  assert.equal(await input.inputValue(), 'Unsaved')
  for (const url of urls) await page.unroute(url)
  const healthy = urls.map(url => page.waitForResponse(r => r.url() === url && r.ok()))
  await reconnect()
  await Promise.all(healthy)
  assert.equal(await input.inputValue(), 'Unsaved')
})

it('allows more uploads while earlier batches transfer and keeps the next selection open', async (t) => {
  const { page, admin, dir } = await dashboard(t)
  await page.clock.install()
  const first = Promise.withResolvers()
  const second = Promise.withResolvers()
  const gates = [first, first, second]
  await page.route(`${admin}/uploads`, async (route) => {
    await gates.shift().promise
    await route.continue()
  })
  const panel = page.getByRole('region', { name: 'Uploads' })
  const dialog = page.locator('.upload-dialog')
  const files = [fixture, join(root, 'tests/fixtures/stripes.webp')]
  await upload(page, { files, tags: ['Travel'] })
  await panel.getByRole('progressbar', { name: 'stripes.png' }).waitFor()
  assert.ok(await panel.getByRole('progressbar', { name: 'stripes.webp' }).isVisible())
  assert.ok(await panel.getByText('0 / 2').isVisible())
  assert.equal(await page.locator('.scrim').count(), 0)
  await page.getByRole('button', { name: 'Activity' }).click()
  await upload(page, { files: join(root, 'tests/fixtures/animated.webp'), tags: ['Portrait'] })
  await panel.getByRole('progressbar', { name: 'animated.webp' }).waitFor()
  assert.equal(await panel.getByRole('progressbar').count(), 3)
  for (const [width, height] of [[1280, 720], [320, 568], [568, 320]]) {
    await page.setViewportSize({ width, height })
    const box = await panel.boundingBox()
    const right = width - box.x - box.width
    const bottom = height - box.y - box.height
    assert.ok(box.x > 0 && right > 0 && right < 40)
    assert.ok(box.y > height / 2 && bottom > 0 && bottom < 40)
  }
  const toggle = panel.getByRole('button', { name: /Uploads/ })
  await toggle.click()
  assert.equal(await toggle.getAttribute('aria-expanded'), 'false')
  second.resolve()
  await page.locator('.job').filter({ hasText: 'Process photos' }).locator('.state.done').waitFor()
  await panel.locator('.transfer-photo[data-state="done"]').waitFor({ state: 'attached' })
  // A finished batch must stay counted past the auto-hide delay while the other is sending.
  await page.clock.fastForward(3000)
  assert.ok(await panel.getByText('1 / 3').isVisible())
  await toggle.click()
  assert.equal(await panel.getByRole('progressbar').count(), 2)
  assert.ok(await panel.getByText('1 / 3').isVisible())
  assert.ok(await panel.getByText('stripes.png').isVisible())

  await page.evaluate(() => {
    const dataTransfer = new DataTransfer()
    dataTransfer.items.add(new File(['next'], 'next.png', { type: 'image/png' }))
    window.dispatchEvent(new DragEvent('drop', { dataTransfer }))
  })
  await dialog.locator('input[name=tags]').fill('third')
  first.resolve()
  await page.locator('.upload-tasks').waitFor({ state: 'detached' })
  assert.ok(await dialog.getByText('next.png').isVisible())
  assert.equal(await dialog.locator('input[name=tags]').inputValue(), 'third')
  await page.keyboard.press('Escape')
  await page.locator('.job .state.done').nth(3).waitFor()
  const { items } = await (await page.request.get(`${admin}/photos`)).json()
  assert.deepEqual(Object.fromEntries(items.map(p => [p.originalName, p.tags])), {
    'stripes.png': ['Travel'],
    'stripes.webp': ['Travel'],
    'animated.webp': ['Portrait'],
  })
  assert.deepEqual(await readFile(original(dir, items.find(p => p.originalName === 'stripes.png').id, 'png')), await readFile(fixture))
})

it('sends each photo separately, pairs a movie selected first and publishes independently', async (t) => {
  const { page, admin, dir } = await dashboard(t)
  const movie = Buffer.from('\x00\x00\x00\x20ftypisom\x00\x00\x02\x00isomiso2avc1mp41')
  const image = await readFile(fixture)
  const webp = await readFile(join(root, 'tests/fixtures/stripes.webp'))
  // Tiny fixtures normally transfer in one progress event. Control both
  // requests independently, then release the second one before the first.
  await page.evaluate(() => {
    const send = XMLHttpRequest.prototype.send
    window.transfers = []
    XMLHttpRequest.prototype.send = function (body) {
      window.transfers.push({
        batch: JSON.parse(body.get('batch')),
        files: body.getAll('files').map(f => f.name),
        tags: JSON.parse(body.get('tags')),
        progress: loaded => this.upload.dispatchEvent(new ProgressEvent('progress', {
          lengthComputable: true, loaded, total: 100,
        })),
        resume: () => send.call(this, body),
      })
    }
  })
  await upload(page, {
    files: [
      { name: '海.MOV', mimeType: 'video/quicktime', buffer: movie },
      { name: '海.png', mimeType: 'image/png', buffer: image },
      { name: 'sky.webp', mimeType: 'image/webp', buffer: webp },
    ],
    tags: ['日出'],
  })
  const panel = page.getByRole('region', { name: 'Uploads' })
  const live = panel.getByRole('group', { name: '海.png' })
  const sky = panel.getByRole('group', { name: 'sky.webp' })
  await live.waitFor()
  assert.equal(await panel.getByRole('group').count(), 2)
  const transfers = await page.evaluate(() => window.transfers.map(({ files, tags, batch }) => ({ files, tags, batch })))
  assert.deepEqual(transfers.map(v => v.files), [['海.png', '海.MOV'], ['sky.webp']])
  assert.deepEqual(transfers.map(v => v.tags), [['日出'], ['日出']])
  assert.equal(transfers[0].batch.id, transfers[1].batch.id)
  assert.deepEqual(transfers.map(v => v.batch.index), [0, 1])
  await page.evaluate(() => window.transfers[0].progress(50))
  await live.locator('progress[value="50"]').waitFor()
  assert.equal(await sky.getByRole('progressbar').getAttribute('value'), '0')
  assert.ok(await live.getByText('Uploading 50%', { exact: true }).isVisible())
  assert.ok(await panel.getByText('0 / 2').isVisible())
  const toggle = panel.getByRole('button', { name: /Uploads/ })
  await toggle.click()
  await page.evaluate(() => window.transfers[1].resume())
  await page.locator('.picture').waitFor()
  await panel.getByText('1 / 2').waitFor()
  await toggle.click()
  await sky.getByText('Published', { exact: true }).waitFor()
  assert.ok(await live.getByText('Uploading 50%').isVisible())
  const published = await (await page.request.get(`${admin}/photos`)).json()
  assert.deepEqual(published.items.map(p => p.originalName), ['sky.webp'])
  await page.evaluate(() => window.transfers[0].progress(100))
  await live.getByText('Awaiting confirmation', { exact: true }).waitFor()
  await panel.getByText('2 / 2').waitFor()
  await page.evaluate(() => window.transfers[0].resume())
  await panel.locator('.transfer-photo[data-state="done"]').nth(1).waitFor()
  const { items } = await (await page.request.get(`${admin}/photos`)).json()
  assert.deepEqual(await readFile(original(dir, items.find(p => p.video).id, 'mov')), movie)
  const jobs = await (await page.request.get(`${admin}/jobs`)).json()
  assert.equal(jobs.length, 2)
  assert.ok(jobs.every(job => job.batchId === transfers[0].batch.id && job.state === 'done' && job.total === 2))
  assert.ok(items.every(p => p.tags.length === 1 && p.tags[0] === '日出'))
})

it('shares three transfer slots across selections and can cancel one active or waiting photo', async (t) => {
  const { page, admin } = await dashboard(t)
  const gate = Promise.withResolvers()
  let posts = 0
  await page.route(`${admin}/uploads`, async (route) => {
    if (++posts <= 3) await gate.promise
    await route.continue()
  })
  await page.evaluate(() => {
    const send = XMLHttpRequest.prototype.send
    window.sentFiles = []
    XMLHttpRequest.prototype.send = function (body) {
      window.sentFiles.push(body.get('files').name)
      send.call(this, body)
    }
  })
  const buffer = await readFile(fixture)
  const files = Array.from({ length: 6 }, (_, i) => ({
    name: `part-${i}.png`,
    mimeType: 'image/png',
    buffer: Buffer.concat([buffer, Buffer.from([i])]),
  }))
  const panel = page.getByRole('region', { name: 'Uploads' })
  const row = index => panel.getByRole('group', { name: files[index].name })
  await upload(page, { files: files.slice(0, 5) })
  await row(3).getByText('Waiting').waitFor()
  await upload(page, { files: files[5] })
  await row(5).getByText('Waiting').waitFor()
  assert.deepEqual(await page.evaluate(() => window.sentFiles), files.slice(0, 3).map(f => f.name))
  assert.equal(posts, 3)
  await row(3).getByRole('button', { name: 'Stop upload' }).click()
  await row(3).waitFor({ state: 'detached' })
  assert.equal(posts, 3)
  const aborted = page.waitForEvent('requestfailed', r => r.url() === `${admin}/uploads`)
  await row(0).getByRole('button', { name: 'Stop upload' }).click()
  await aborted
  await row(0).waitFor({ state: 'detached' })
  await row(4).getByText('Published').waitFor()
  await row(5).getByText('Published').waitFor()
  assert.ok(await panel.getByText('2 / 4').isVisible())
  assert.deepEqual(await page.evaluate(() => window.sentFiles), [0, 1, 2, 4, 5].map(i => files[i].name))
  gate.resolve()
  await panel.locator('[data-state="done"]').nth(3).waitFor()
  const response = await (await page.request.get(`${admin}/photos`)).json()
  assert.deepEqual(response.items.map(p => p.originalName).sort(), [1, 2, 4, 5].map(i => files[i].name))
})

it('recovers a lost HTTP confirmation without resending the photo', async (t) => {
  const { page, admin } = await dashboard(t)
  let posts = 0
  page.on('request', (request) => {
    if (request.method() === 'POST' && request.url() === `${admin}/uploads`) posts++
  })
  // Keep the multipart body intact and lose just the first confirmation.
  await page.evaluate(() => {
    const send = XMLHttpRequest.prototype.send
    XMLHttpRequest.prototype.send = function (body) {
      XMLHttpRequest.prototype.send = send
      const receive = this.onload
      this.onload = event => this.status === 202 ? this.onerror(event) : receive.call(this, event)
      send.call(this, body)
    }
  })
  await upload(page, { files: [fixture, join(root, 'tests/fixtures/stripes.webp')] })
  const panel = page.getByRole('region', { name: 'Uploads' })
  await panel.locator('[data-state="done"]').nth(1).waitFor()
  assert.equal(posts, 2)
  const jobs = await (await page.request.get(`${admin}/jobs`)).json()
  assert.equal(jobs.length, 2)
  assert.ok(jobs.every(job => job.total === 2 && job.duplicates === 0 && job.state === 'done'))
})

it('releases stalled confirmations and retries only the unreceived photo in its original position', async (t) => {
  const { page, admin } = await dashboard(t)
  await page.clock.install()
  const gate = Promise.withResolvers()
  let posts = 0
  // Keep all three responses pending. Only two requests reach the server.
  await page.route(`${admin}/uploads`, async (route) => {
    if (route.request().resourceType() !== 'xhr' || ++posts > 3) return route.continue()
    await gate.promise
    await route.abort()
  })
  await page.evaluate(() => {
    const send = XMLHttpRequest.prototype.send
    window.transfers = []
    XMLHttpRequest.prototype.send = function (body) {
      window.transfers.push({ xhr: this, body, batch: JSON.parse(body.get('batch')) })
      send.call(this, body)
    }
  })
  const panel = page.getByRole('region', { name: 'Uploads' })
  const files = ['stripes.png', 'stripes.webp', 'animated.webp', 'stripes.tif'].map(f => join(root, 'tests/fixtures', f))
  try {
    await upload(page, { files })
    // Forward the actual FormData from the browser. Playwright's route.fetch
    // omits the file parts of an intercepted multipart request.
    const accepted = await page.evaluate(() => Promise.all(window.transfers.slice(0, 2).map(async ({ body }) =>
      (await fetch('/api/admin/uploads', { method: 'POST', body })).status)))
    assert.deepEqual(accepted, [202, 202])
    await page.locator('.picture').nth(1).waitFor()
    // The response timeout must not count time spent sending a large file.
    await page.clock.fastForward(60000)
    assert.equal(posts, 3)
    assert.equal(await panel.locator('[data-state="uploading"]').count(), 3)
    await page.evaluate(() => {
      for (const { xhr } of window.transfers) xhr.upload.dispatchEvent(new ProgressEvent('load'))
    })
    await panel.locator('[data-state="sent"]').nth(2).waitFor()
    await page.clock.fastForward(30000)
    const failed = panel.locator('[data-state="failed"]')
    await failed.getByText(/confirm the upload/).waitFor()
    await panel.locator('[data-state="done"]').nth(2).waitFor()
    assert.equal(posts, 4)
    const name = await failed.getAttribute('aria-label')
    await failed.getByRole('button', { name: 'Retry' }).click()
    await panel.locator('[data-state="done"]').nth(3).waitFor()
    const positions = await page.evaluate(() => window.transfers.map(t => t.batch))
    assert.equal(posts, 5)
    assert.deepEqual(positions[4], positions[files.findIndex(path => path.endsWith('/' + name))])
    const jobs = await (await page.request.get(`${admin}/jobs`)).json()
    assert.equal(jobs.length, 2)
    assert.ok(jobs.every(job => job.total === 4 && job.duplicates === 0))
  }
  finally {
    gate.resolve()
  }
})

it('uses one batch status for a large selection and keeps all outcomes on narrow screens', async (t) => {
  const { page, admin } = await dashboard(t)
  const buffer = await readFile(fixture)
  const files = Array.from({ length: 105 }, (_, i) => ({
    name: `selection-${i}-long-file-name-to-truncate.png`, mimeType: 'image/png', buffer,
  }))
  const statuses = []
  let uploads = 0
  page.on('request', (request) => {
    if (request.url().startsWith(`${admin}/uploads/`)) statuses.push(request.url())
    if (request.url() === `${admin}/uploads`) uploads++
  })
  await page.setViewportSize({ width: 320, height: 640 })
  await upload(page, { files })
  const panel = page.getByRole('region', { name: 'Uploads' })
  await panel.locator('[data-state="duplicate"]').nth(103).waitFor({ timeout: 20000 })
  assert.equal(uploads, 105)
  assert.equal(new Set(statuses).size, 1)
  assert.ok(statuses.length < uploads, `Made ${statuses.length} status requests`)
  assert.ok(await panel.getByText('105 / 105').isVisible())
  assert.equal(await panel.getByRole('group').count(), 105)
  assert.equal(await panel.locator('[data-state="done"]').count(), 1)
  assert.ok(await panel.locator('.transfer-list').evaluate(el => el.scrollWidth <= el.clientWidth))
  await page.getByRole('button', { name: 'Hide batch progress' }).click()
  const jobs = await (await page.request.get(`${admin}/jobs`)).json()
  assert.equal(jobs.length, 2)
  const group = jobs.find(job => job.kind === 'upload')
  assert.equal(group.total, 105)
  assert.equal(group.duplicates, 104)
  const details = await (await page.request.get(`${admin}/jobs/${group.id}/files`)).json()
  assert.deepEqual(details.map(item => item.name), files.map(file => file.name))
})

it('matches queued, processing, saving and completed photos by their original positions', async (t) => {
  const { page, admin } = await dashboard(t)
  // Saving to local disk is often faster than one refresh. Hold a snapshot of all stages.
  await page.route(`${admin}/uploads`, route => route.fulfill({ status: 202, json: { id: 'snapshot' } }))
  await page.route(`${admin}/jobs`, route => route.fulfill({
    json: [{ id: 'snapshot', kind: 'upload', state: 'running', done: 1, failed: 0, total: 8 }],
  }))
  await page.route(`${admin}/uploads/*`, route => route.fulfill({
    json: {
      state: 'running',
      discarded: [],
      results: { 0: { state: 'done' } },
      pending: {
        1: { state: 'saving', phase: 'process' },
        2: { state: 'processing', phase: 'process' },
        3: { state: 'queued', phase: 'upload' },
        4: { state: 'storing', phase: 'upload' },
        5: { state: 'stored', phase: 'upload' },
        6: { state: 'queued', phase: 'process' },
        7: { state: 'publishing', phase: 'process' },
      },
    },
  }))
  const buffer = await readFile(fixture)
  const stages = [
    'Published', 'Saving previews', 'Processing photo', 'Waiting for checks',
    'Checking and storing', 'Original saved', 'Queued for processing', 'Publishing',
  ]
  await upload(page, {
    files: stages.map((_, i) => ({ name: `photo-${i}.png`, mimeType: 'image/png', buffer })),
  })
  const panel = page.getByRole('region', { name: 'Uploads' })
  await panel.locator('.transfer-photo[data-state="saving"]').waitFor()
  assert.ok(await panel.getByText('8 / 8').isVisible())
  for (const [i, label] of stages.entries()) {
    const row = panel.getByRole('group', { name: `photo-${i}.png` })
    assert.ok(await row.getByText(label, { exact: true }).isVisible())
    assert.equal(await row.getAttribute('aria-description'), label)
    assert.ok(await row.locator('.transfer-stage svg').isVisible())
  }
  assert.equal(await panel.getByRole('progressbar').count(), 0)
})

it('retries an original storage outage without re-uploading the batch', async (t) => {
  const { page, admin, dir } = await dashboard(t)
  const conflict = join(dir, 'photos/originals')
  await writeFile(conflict, 'existing file')
  let posts = 0
  page.on('request', (request) => {
    if (request.method() === 'POST' && request.url() === `${admin}/uploads`) posts++
  })
  await upload(page, { files: [fixture, join(root, 'tests/fixtures/stripes.webp')] })
  const panel = page.getByRole('region', { name: 'Uploads' })
  const first = panel.getByRole('group', { name: 'stripes.png' })
  const second = panel.getByRole('group', { name: 'stripes.webp' })
  await second.getByText('Upload failed', { exact: true }).waitFor()
  await first.getByText('Upload failed', { exact: true }).waitFor()
  assert.ok(await second.getByText('Upload failed', { exact: true }).isVisible())
  assert.ok(await panel.getByText('2 / 2').isVisible())
  assert.ok(await panel.getByText('2 failed').isVisible())
  await rm(conflict)
  await first.getByRole('button', { name: 'Retry', exact: true }).click()
  await first.getByText('Published', { exact: true }).waitFor()
  assert.ok(await second.getByText('Upload failed', { exact: true }).isVisible())
  assert.ok(await panel.getByText('1 failed').isVisible())
  await second.getByRole('button', { name: 'Retry', exact: true }).click()
  await panel.locator('.transfer-photo[data-state="done"]').nth(1).waitFor()
  assert.ok(await panel.getByText('2 / 2').isVisible())
  assert.equal(await panel.getByText(/\d+ failed/).count(), 0)
  await page.locator('.picture').nth(1).waitFor()
  assert.equal(posts, 2)
})

it('continues retrying the other failed jobs if one retry request fails', async (t) => {
  const { page, admin, dir } = await dashboard(t)
  const conflict = join(dir, 'photos/originals')
  await writeFile(conflict, 'existing file')
  await upload(page, { files: [fixture, join(root, 'tests/fixtures/stripes.webp')] })
  const panel = page.getByRole('region', { name: 'Uploads' })
  const retry = panel.getByRole('button', { name: 'Retry failed tasks' })
  await retry.waitFor()
  await rm(conflict)
  const attempts = []
  await page.route(`${admin}/jobs/*/retry`, async (route) => {
    attempts.push(route.request().url())
    if (attempts.length === 1) return route.fulfill({ status: 503, json: { error: 'internal' } })
    await route.continue()
  })
  await retry.click()
  await panel.locator('[data-state="done"]').waitFor()
  assert.equal(new Set(attempts).size, 2)
  await panel.locator('[data-state="failed"]').getByRole('button', { name: 'Retry' }).click()
  await panel.locator('[data-state="done"]').nth(1).waitFor()
  assert.deepEqual(attempts, [attempts[0], attempts[1], attempts[0]])
})

it('retries both failed stages in the transfer panel without sending the batch again', async (t) => {
  const { page, admin, dir } = await dashboard(t)
  // Exhaust the first photo's tag limit and block preview writes for the
  // second. Both failures can be resolved without replacing uploaded bytes.
  await upload(page, { tags: Array.from({ length: 100 }, (_, i) => `T${i}`) })
  await page.locator('.picture').waitFor()
  await page.getByRole('button', { name: 'Hide batch progress' }).click()
  const existing = (await (await page.request.get(`${admin}/photos`)).json()).items[0]
  const previews = join(dir, 'photos/previews')
  const backup = join(dir, 'previous')
  await rename(previews, backup)
  await writeFile(previews, 'blocked')
  const posts = []
  page.on('request', request => {
    if (request.method() === 'POST') posts.push(request.url())
  })
  await upload(page, { files: [fixture, join(root, 'tests/fixtures/stripes.webp')] })
  const panel = page.getByRole('region', { name: 'Uploads' })
  await panel.getByText('Upload failed', { exact: true }).waitFor()
  await panel.getByText('Processing failed', { exact: true }).waitFor()
  await panel.getByRole('button', { name: 'Retry failed tasks' }).waitFor()
  const groups = (await (await page.request.get(`${admin}/jobs`)).json()).filter(job => job.state === 'failed')
  assert.deepEqual(groups.map(group => group.kind).sort(), ['process', 'upload'])
  // The batch representative can be a successful job. Only retry failed files.
  const retries = []
  for (const group of groups) {
    const files = await (await page.request.get(`${admin}/jobs/${group.id}/files`)).json()
    const failed = files.filter(file => file.state === 'failed')
    assert.deepEqual(failed.map(file => file.name), [group.kind === 'upload' ? 'stripes.png' : 'stripes.webp'])
    retries.push(`${admin}/jobs/${failed[0].jobId}/retry`)
  }
  await rm(previews)
  await rename(backup, previews)
  const edit = await page.request.patch(`${admin}/photos/${existing.id}`, {
    data: { title: 'Original', description: '', tags: [] },
  })
  assert.ok(edit.ok())
  await panel.getByRole('button', { name: 'Retry failed tasks' }).click()
  await panel.locator('.transfer-photo[data-state="done"]').waitFor()
  await panel.locator('.transfer-photo[data-state="duplicate"]').waitFor()
  await page.locator('.picture').nth(1).waitFor()
  assert.deepEqual(posts.sort(), [`${admin}/uploads`, `${admin}/uploads`, ...retries].sort())
  const jobs = await (await page.request.get(`${admin}/jobs`)).json()
  assert.equal(jobs.filter(job => job.kind === 'process').length, 2)
  assert.ok(jobs.every(job => job.state === 'done' && job.done === job.total))
  assert.ok(jobs.some(job => job.kind === 'upload' && job.total === 2 && job.duplicates === 1))
})

it('keeps stored originals after a processing failure and exposes per-photo history after reload', async (t) => {
  const { page, admin, dir } = await dashboard(t)
  const broken = Buffer.from('broken')
  const posts = []
  page.on('request', request => {
    if (request.method() === 'POST') posts.push(request.url())
  })
  await upload(page, {
    files: [
      { name: 'stripes.png', mimeType: 'image/png', buffer: await readFile(fixture) },
      { name: 'retry.png', mimeType: 'image/png', buffer: broken },
    ],
  })
  const panel = page.getByRole('region', { name: 'Uploads' })
  await panel.getByText('Processing failed', { exact: true }).waitFor()
  const jobs = await (await page.request.get(`${admin}/jobs`)).json()
  const group = jobs.find(job => job.kind === 'process')
  const files = await (await page.request.get(`${admin}/jobs/${group.id}/files`)).json()
  const processId = files[1].jobId
  const file = original(dir, files[1].photoId, 'png')
  assert.deepEqual(await readFile(file), broken)
  await page.getByRole('button', { name: 'Activity' }).click()
  const stored = page.locator('.job').filter({ hasText: 'Upload originals' })
  const processing = page.locator('.job').filter({ hasText: 'Process photos' })
  await stored.locator('.state.done').waitFor()
  await processing.locator('.state.failed').waitFor()
  await page.reload()
  for (const job of [stored, processing]) {
    await job.getByText('Photo details').click()
    await job.locator('.job-files li').nth(1).waitFor()
    await job.locator('.job-files li').filter({ hasText: 'stripes.png' }).getByText('Completed').waitFor()
  }
  await stored.locator('.job-files li').filter({ hasText: 'retry.png' }).getByText('Completed').waitFor()
  await processing.locator('.job-files li').filter({ hasText: 'retry.png' }).getByText('Image could not be decoded.').waitFor()
  await page.setViewportSize({ width: 320, height: 690 })
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth))
  // An unchanged broken original fails again. Do not accept a file that
  // was edited outside Kura as a substitute for the recorded original.
  await writeFile(file, await readFile(fixture))
  await processing.getByRole('button', { name: 'Retry' }).click()
  await processing.locator('.job-files li').filter({ hasText: 'retry.png' }).getByText(/original has changed/).waitFor()
  await processing.locator('.state.failed').waitFor()
  assert.deepEqual(posts, [`${admin}/uploads`, `${admin}/uploads`, `${admin}/jobs/${processId}/retry`])
})

it('stops tracking an upload discarded in Activity', async (t) => {
  const { page, admin } = await dashboard(t)
  const errors = []
  page.on('response', (response) => {
    if (response.url().startsWith(`${admin}/uploads/`) && !response.ok()) errors.push(response.status())
  })
  await upload(page, { files: { name: 'broken.png', mimeType: 'image/png', buffer: Buffer.from('broken') } })
  const panel = page.getByRole('region', { name: 'Uploads' })
  await panel.getByText('Image could not be decoded.').waitFor()
  await page.getByRole('button', { name: 'Activity' }).click()
  await page.getByRole('button', { name: 'Discard task' }).click()
  await page.getByRole('dialog').getByRole('button', { name: 'Dismiss' }).click()
  await page.locator('.upload-tasks').waitFor({ state: 'detached' })
  assert.deepEqual(errors, [])
})

it('can stop one upload and correct a failed batch without reselecting its files', async (t) => {
  const { page, admin } = await dashboard(t)
  const gate = Promise.withResolvers()
  await page.route(`${admin}/uploads`, async (route) => {
    await gate.promise
    await route.abort()
  }, { times: 1 })
  await upload(page, { files: join(root, 'tests/fixtures/stripes.webp') })
  const long = 'T'.repeat(256)
  await upload(page, { tags: ['Travel，Test', long] })
  const panel = page.getByRole('region', { name: 'Uploads' })
  await panel.getByRole('alert').filter({ hasText: /100 non-empty tags/ }).waitFor()
  const stopped = page.waitForEvent('requestfailed', request => request.url() === `${admin}/uploads`)
  await panel.getByRole('button', { name: 'Stop upload' }).click()
  await stopped
  gate.resolve()
  await panel.getByText('stripes.webp').waitFor({ state: 'detached' })
  const retry = panel.getByRole('button', { name: 'Retry' })
  await retry.click()
  await page.keyboard.press('Escape')
  await retry.click()
  const dialog = page.locator('.upload-dialog')
  assert.ok(await dialog.getByText('stripes.png').isVisible())
  assert.deepEqual(await dialog.locator('.tag-chips bdi').allTextContents(), ['Travel，Test', long])
  await page.setViewportSize({ width: 320, height: 640 })
  assert.ok(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth))
  await dialog.getByRole('button', { name: `Remove tag “${long}”` }).click()
  await dialog.locator('input[name=tags]').fill('Film, 35mm')
  await dialog.locator('.primary').click()
  await page.locator('.picture').waitFor()
  await panel.locator('.transfer-photo[data-state="done"]').waitFor()
  await panel.getByRole('button', { name: 'Hide batch progress' }).click()
  assert.equal(await panel.count(), 0)
  const { items } = await (await page.request.get(`${admin}/photos`)).json()
  assert.equal(items[0].originalName, 'stripes.png')
  assert.deepEqual(items[0].tags, ['Travel，Test', 'Film, 35mm'])
})

it('limits thumbnail decodes, skips removed rows and uploads the original file', async (t) => {
  const { page, dir, admin } = await dashboard(t)
  await page.setViewportSize({ width: 390, height: 844 })
  await page.evaluate(() => {
    const decode = window.createImageBitmap
    const gate = Promise.withResolvers()
    window.resume = gate.resolve
    const started = []
    const closed = []
    window.previews = { started, closed }
    window.createImageBitmap = async (file) => {
      started.push(file.name)
      await gate.promise
      const bitmap = await decode(file)
      const close = bitmap.close.bind(bitmap)
      bitmap.close = () => {
        close()
        closed.push(file.name)
      }
      return bitmap
    }
  })
  const buffer = await readFile(fixture)
  const files = Array.from({ length: 12 }, (_, i) => ({ name: `${i}.png`, mimeType: 'image/png', buffer }))
  files[2].buffer = Buffer.from('unreadable image')
  await page.locator('.top-actions .primary').click()
  await page.locator('input[type=file]').setInputFiles(files)
  const first = await page.waitForFunction(() => window.previews.started[0])
  const removed = (await first.jsonValue()) === '1.png' ? 0 : 1
  await page.locator('.file-row').nth(removed).locator('button').click()
  assert.equal(await page.evaluate(() => window.previews.started.length), 1)
  await page.evaluate(() => window.resume())
  await page.waitForFunction(() => window.previews.closed.length >= 3)
  const { started, closed } = await page.evaluate(() => window.previews)
  assert.ok(!started.includes(`${removed}.png`) && !started.includes('11.png'))
  assert.ok(started.includes('2.png') && closed.includes('3.png'))
  assert.ok(await page.locator('.file-row').nth(1).locator('canvas').isHidden())
  await page.locator('.file-row').last().scrollIntoViewIfNeeded()
  await page.locator('.file-row').last().locator('canvas').waitFor()
  await page.keyboard.press('Escape')
  await publish(page)
  const { items } = await (await page.request.get(`${admin}/photos`)).json()
  assert.deepEqual(await readFile(original(dir, items[0].id, 'png')), buffer)
})

it('shows the admin thumbnail while the public original is unavailable', async (t) => {
  const { page, admin } = await dashboard(t)
  await publish(page)
  const { items } = await (await page.request.get(`${admin}/photos`)).json()
  const src = await page.locator('.picture img').getAttribute('src')
  assert.equal(src, `/api/admin/photos/${items[0].id}/thumb${new URL(items[0].thumbnailUrl, admin).search}`)
  await page.route(new URL(items[0].originalUrl, admin).href, route => route.fulfill({ status: 404 }))
  await page.locator('.picture').click()
  await page.locator('.preview').click()
  await page.getByText(/Showing the thumbnail/).waitFor()
  await page.waitForFunction(() => document.querySelector('.lightbox img')?.naturalWidth > 0)
  assert.equal(await page.locator('.lightbox img').getAttribute('src'), src)
})

it('defers large PNG and TIFF previews until requested and keeps upload available on decode failure', async (t) => {
  const { page } = await dashboard(t)
  // Only the PNG header is needed to check the dimensions before decoding.
  const header = (await readFile(fixture)).subarray(0, 24)
  header.writeUInt32BE(6000, 16)
  header.writeUInt32BE(4000, 20)
  await page.evaluate(() => {
    window.decoded = []
    window.createImageBitmap = async (file) => {
      window.decoded.push(file.name)
      throw new Error('Unsupported image')
    }
  })
  await page.locator('.top-actions .primary').click()
  await page.locator('input[type=file]').setInputFiles([
    { name: 'wide.PNG', mimeType: 'image/png', buffer: header },
    { name: 'print.tif', mimeType: 'image/tiff', buffer: await readFile(join(root, 'tests/fixtures/stripes.tif')) },
  ])
  const preview = page.getByRole('button', { name: 'Preview wide.PNG' })
  await preview.waitFor()
  await page.getByRole('button', { name: 'Preview print.tif' }).waitFor()
  assert.deepEqual(await page.evaluate(() => window.decoded), [])
  await preview.click()
  await page.getByText(/couldn't preview/).waitFor()
  assert.deepEqual(await page.evaluate(() => window.decoded), ['wide.PNG'])
  assert.ok(await page.locator('.upload-dialog .primary').isEnabled())
})

it('keeps the selection behind the drawer and leaves a full row visible on short screens', async (t) => {
  const { page } = await dashboard(t)
  await publish(page)
  await page.setViewportSize({ width: 390, height: 844 })
  const menu = page.getByRole('button', { name: 'Menu', exact: true })
  const pick = page.getByRole('button', { name: 'Select loaded' })
  await pick.click()
  await menu.focus()
  await page.keyboard.press('Enter')
  const drawer = page.getByRole('dialog', { name: 'Menu' })
  await drawer.locator(':focus').waitFor()
  for (const key of ['Shift+Tab', 'Tab', 'Tab']) {
    await page.keyboard.press(key)
    assert.ok(await drawer.locator(':focus').isVisible())
  }
  await page.keyboard.press('Escape')
  await menu.and(page.locator(':focus')).waitFor()
  await page.locator('.selection').waitFor()
  await menu.click()
  await page.setViewportSize({ width: 1200, height: 720 })
  await page.locator('.studio > .sidebar').waitFor()
  await page.setViewportSize({ width: 568, height: 320 })
  await menu.waitFor()
  assert.equal(await drawer.count(), 0)
  const filters = page.getByRole('button', { name: 'Filters' })
  await filters.click()
  await page.getByRole('combobox', { name: 'Tag', exact: true }).selectOption('Test')
  await page.getByRole('button', { name: 'Done' }).click()
  await filters.and(page.locator(':focus')).waitFor()
  assert.equal(await filters.locator('b').textContent(), '1')
  await pick.click()
  for (const [width, height] of [[568, 320], [640, 360], [844, 390]]) {
    await page.setViewportSize({ width, height })
    await page.waitForFunction(() =>
      document.querySelector('.grid-scroll').clientHeight >= document.querySelector('.tile.picked')?.clientHeight)
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width)
  }
  await filters.click()
  await page.getByRole('button', { name: 'Reset' }).click()
  await page.keyboard.press('Escape')
  await page.locator('.filters').waitFor({ state: 'detached' })
  await filters.and(page.locator(':focus')).waitFor()
  assert.equal(await filters.locator('b').count(), 0)
})

it('keeps a draft on dialog dismissal and discards it only after explicit confirmation', async (t) => {
  const { page, url } = await dashboard(t)
  const native = []
  page.on('dialog', async (dialog) => {
    native.push(dialog.type())
    await dialog.dismiss()
  })
  await page.goto(`${url}#settings`)
  const title = page.getByLabel('Gallery name')
  const processing = page.locator('.panel-tabs').getByText('Processing')
  const prompt = page.getByRole('dialog', { name: 'Unsaved changes' })
  await title.fill('Unpublished draft')
  for (const dismiss of [
    () => prompt.getByRole('button', { name: 'Keep editing' }).click(),
    () => page.keyboard.press('Enter'),
    () => page.keyboard.press('Escape'),
    () => prompt.getByRole('button', { name: 'Close' }).click(),
    () => page.locator('.scrim').click({ position: { x: 8, y: 8 } }),
  ]) {
    await processing.click()
    await prompt.waitFor()
    assert.equal(page.url(), `${url}#settings`)
    await dismiss()
    await prompt.waitFor({ state: 'detached' })
    assert.equal(await title.inputValue(), 'Unpublished draft')
  }
  await page.setViewportSize({ width: 390, height: 844 })
  await processing.click()
  await prompt.getByRole('button', { name: 'Discard changes' }).click()
  await page.waitForURL(`${url}#settings/processing`)
  await page.locator('.panel-tabs').getByText('Gallery').click()
  assert.equal(await title.inputValue(), 'Kura')
  await title.fill('Another draft')
  await page.goBack()
  await prompt.getByRole('button', { name: 'Keep editing' }).click()
  await page.waitForURL(`${url}#settings`)
  assert.equal(await title.inputValue(), 'Another draft')
  await page.goBack()
  await prompt.getByRole('button', { name: 'Discard changes' }).click()
  await page.waitForURL(`${url}#settings/processing`)
  await page.locator('input[name=size]').waitFor()
  await page.goForward()
  assert.equal(await title.inputValue(), 'Kura')
  assert.deepEqual(native, [])
})

it('dismisses only the confirmation when a mobile photo editor has unsaved changes', async (t) => {
  const { page } = await dashboard(t)
  await page.setViewportSize({ width: 390, height: 844 })
  await publish(page)
  await page.locator('.picture').click()
  const editor = page.locator('.mobile-editor')
  const title = editor.locator('input[name=title]')
  await title.fill('New title')
  const prompt = page.getByRole('dialog', { name: 'Unsaved changes' })
  await page.keyboard.press('Escape')
  await prompt.waitFor()
  await page.keyboard.press('Escape')
  await prompt.waitFor({ state: 'detached' })
  assert.equal(await title.inputValue(), 'New title')
  await editor.getByRole('button', { name: 'Close', exact: true }).click()
  await prompt.getByRole('button', { name: 'Discard changes' }).click()
  await editor.waitFor({ state: 'detached' })
  await page.locator('.picture').click()
  const saved = await title.inputValue()
  assert.notEqual(saved, 'New title')
  await title.fill('Another edit')
  await editor.getByRole('button', { name: 'Reprocess' }).click()
  await prompt.getByRole('button', { name: 'Discard changes' }).click()
  const rebuild = page.getByRole('dialog', { name: 'Reprocess these photos?' })
  await rebuild.getByRole('button', { name: 'Cancel' }).click()
  assert.equal(await title.inputValue(), saved)
  assert.ok(await editor.getByRole('button', { name: 'Save changes' }).isDisabled())
})

it('pairs thumbnail sliders with exact values without an external scan setting', async (t) => {
  const { page, url, admin } = await dashboard(t)
  await page.goto(`${url}#settings/processing`)
  const size = page.locator('input[name=size]')
  const quality = page.locator('input[name=quality]')
  const sync = page.getByRole('switch', { name: /Automatic sync/ })
  const interval = page.locator('input[name=scan]')
  await size.fill('1280')
  assert.equal(await page.getByRole('slider', { name: 'Long edge' }).inputValue(), '1280')
  const slider = page.getByRole('slider', { name: 'JPEG quality' })
  await slider.press('End')
  assert.equal(await quality.inputValue(), '100')
  await quality.fill('88')
  assert.equal(await slider.inputValue(), '88')
  assert.equal(await sync.count(), 0)
  assert.equal(await interval.count(), 0)
  for (const width of [320, 390, 561, 921, 1366]) {
    await page.setViewportSize({ width, height: 720 })
    assert.ok(await page.locator('.page-scroll').evaluate(el => el.scrollWidth <= el.clientWidth))
  }
  await save(page)
  const readSite = async () => (await (await page.request.get(`${admin}/settings`)).json()).site
  const site = await readSite()
  assert.equal(site.thumbSize, 1280)
  assert.equal(site.quality, 88)
  assert.ok(!Object.hasOwn(site, 'scanMinutes'))
  await page.reload()
  await size.waitFor()
  assert.equal(await size.inputValue(), '1280')
  await page.getByRole('button', { name: 'Reprocess all' }).click()
  const rebuild = page.getByRole('dialog', { name: 'Reprocess all published and missing photos?' })
  await rebuild.getByRole('button', { name: 'Cancel' }).click()
  await page.locator('.panel-tabs').getByText('Gallery').click()
  await page.waitForURL(`${url}#settings`)
})

it('tracks settings history and preserves the account draft through cancellation and failed saves', async (t) => {
  const { page, url, admin } = await dashboard(t)
  const selected = page.locator('.panel-tabs [aria-pressed=true]')
  await page.goto(`${url}#settings`)
  await selected.filter({ hasText: 'Gallery' }).waitFor()
  await page.goto(`${url}#settings/account`)
  await selected.filter({ hasText: 'Account' }).waitFor()
  await page.locator('.nav-link').filter({ hasText: 'Settings' }).click()
  await selected.filter({ hasText: 'Gallery' }).waitFor()
  await page.locator('.panel-tabs').getByText('Processing').click()
  await page.waitForURL(`${url}#settings/processing`)
  await page.goBack()
  await selected.filter({ hasText: 'Gallery' }).waitFor()
  await page.goForward()
  await selected.filter({ hasText: 'Processing' }).waitFor()
  await page.locator('.panel-tabs').getByText('Account').click()
  await page.reload()
  await page.getByRole('button', { name: 'Configure OIDC' }).click()
  const name = page.locator('input[name=name]')
  await name.fill('Photo ID')
  await page.goBack()
  const unsaved = page.getByRole('dialog', { name: 'Unsaved changes' })
  await unsaved.getByRole('button', { name: 'Keep editing' }).click()
  await page.waitForURL(`${url}#settings/account`)
  assert.equal(await name.inputValue(), 'Photo ID')

  await page.locator('input[name=issuer]').fill('http://localhost:8099')
  await page.locator('input[name=clientId]').fill('example')
  await page.locator('input[name=clientSecret]').fill('example')
  const gate = Promise.withResolvers()
  await page.route(`${admin}/settings/oidc`, async (route) => {
    await gate.promise
    await route.fulfill({ status: 400, json: { error: 'invalid_form' } })
  })
  const sending = page.waitForRequest(`${admin}/settings/oidc`)
  await page.getByRole('button', { name: 'Save changes' }).click()
  const request = await sending
  assert.equal(request.postDataJSON().name, 'Photo ID')
  assert.ok(await name.isDisabled())
  assert.ok(await page.getByRole('button', { name: 'Cancel' }).isDisabled())
  gate.resolve()
  await page.getByRole('alert').waitFor()
  assert.ok(await name.isEnabled())
  assert.equal(await name.inputValue(), 'Photo ID')
})

it('opens the gallery from the signature in the sidebar and mobile drawer', async (t) => {
  const { page, url } = await dashboard(t)
  const gallery = page.getByRole('link', { name: 'Open gallery', exact: true })
  const signature = gallery.getByRole('img', { name: 'Kura', exact: true })
  await signature.evaluate(img => img.decode())
  assert.equal(await signature.getAttribute('src'), '/platform/kura-signature.svg')
  assert.equal(await page.locator('.side-top').textContent(), '')
  assert.equal(await page.locator('.topbar a').count(), 0)
  const opened = page.waitForEvent('popup')
  await signature.click()
  const tab = await opened
  assert.equal(tab.url(), new URL('/', url).href)
  await tab.close()
  assert.equal(page.url(), url)
  const language = page.getByRole('button', { name: '中文' })
  assert.equal(await language.textContent(), '')
  await page.setViewportSize({ width: 320, height: 568 })
  await page.getByRole('button', { name: 'Menu', exact: true }).click()
  await signature.waitFor()
  assert.equal(await gallery.getAttribute('href'), '/')
  await language.click()
  await page.getByRole('heading', { name: '全部照片' }).waitFor()
  await page.getByRole('button', { name: '菜单', exact: true }).click()
  await page.getByRole('link', { name: '查看画廊' }).waitFor()
  await page.getByRole('button', { name: /本地存储 · 0 B · 0 张照片/ }).click()
  await page.waitForURL(`${url}#settings/storage`)
  await page.getByRole('heading', { name: '存储类型' }).waitFor()
})

it('shows the signature and switches languages from an icon on the login screen', async (t) => {
  const { browser, url } = await dashboard(t)
  const login = await browser.newPage({ locale: 'zh-CN' })
  await login.goto(url)
  const signature = login.getByRole('img', { name: 'Kura' })
  await signature.waitFor()
  assert.equal(await signature.getAttribute('src'), '/platform/kura-signature.svg')
  await signature.evaluate(img => img.decode())

  const language = login.getByRole('button', { name: 'English' })
  assert.equal(await language.textContent(), '')
  assert.ok(await language.locator('svg').isVisible())
  await language.click()
  await login.getByRole('button', { name: 'Sign in', exact: true }).waitFor()
  assert.equal(await login.getByRole('heading').count(), 0)
  assert.equal(await login.getByRole('link', { name: 'Open gallery' }).count(), 0)
  await login.setViewportSize({ width: 375, height: 812 })
  assert.ok(await signature.isVisible())
  await login.getByRole('button', { name: '中文' }).click()
  await login.getByRole('button', { name: '登录', exact: true }).waitFor()
})

it('wraps long provider names on the account and login screens', async (t) => {
  const provider = 'Photography'.padEnd(64, 'W')
  const { browser, page, url } = await dashboard(t, {
    KURA_OIDC_NAME: provider,
    KURA_OIDC_ISSUER: 'http://localhost:8099',
    KURA_OIDC_CLIENT_ID: 'demo',
    KURA_OIDC_SUBJECT: 'owner-1',
  })
  await page.goto(`${url}#settings/account`)
  const login = await browser.newPage({ locale: 'zh-CN' })
  await login.goto(url)
  for (const screen of [page, login]) {
    const button = screen.getByRole('button', { name: new RegExp(provider) })
    await button.waitFor()
    for (const width of [320, 360, 390]) {
      await screen.setViewportSize({ width, height: 720 })
      assert.equal(await screen.evaluate(() => (document.querySelector('.page-scroll') ?? document.documentElement).scrollWidth), width)
      assert.ok(await button.evaluate(e => e.scrollHeight <= e.clientHeight && e.scrollWidth <= e.clientWidth))
    }
  }
  assert.deepEqual(await login.locator('.login-form > button').allTextContents(), ['登录', `使用 ${provider} 登录`])
})

async function save(page) {
  await page.getByRole('button', { name: 'Save changes' }).click()
  await page.locator('form[aria-busy=false]').waitFor()
}

it('merges edits from two tabs and asks before overwriting the same field', async (t) => {
  const { page, url, admin } = await dashboard(t)
  await publish(page)
  const other = await page.context().newPage()
  await page.goto(`${url}#settings`)
  await other.goto(`${url}#settings/processing`)
  await page.getByLabel('Gallery name').fill('North')
  await other.locator('input[name=size]').fill('1920')
  await save(other)
  await save(page)
  const { site } = await (await page.request.get(`${admin}/settings`)).json()
  assert.equal(site.thumbSize, 1920)
  assert.equal(site.title, 'North')

  for (const tab of [page, other]) {
    await tab.goto(`${url}#visible`)
    await tab.locator('.picture').click()
  }
  const title = page.locator('.editor-form input[name=title]')
  const description = page.locator('.editor-form textarea')
  await description.fill('Sunrise')
  await other.locator('.editor-form input[name=title]').fill('Harbour')
  await save(other)
  await page.waitForFunction(() => document.querySelector('.editor-form input[name=title]').value === 'Harbour')
  assert.equal(await description.inputValue(), 'Sunrise')
  const gate = Promise.withResolvers()
  await page.route(`${admin}/photos/*`, async (route) => {
    await gate.promise
    await route.continue()
  }, { times: 1 })
  await page.locator('.editor-form .primary').click()
  await page.locator('.editor-form[aria-busy=true]').waitFor()
  assert.ok(await title.isDisabled() && await description.isDisabled())
  gate.resolve()
  await page.locator('.editor-form[aria-busy=false]').waitFor()
  const photo = async () => (await (await page.request.get(`${admin}/photos`)).json()).items[0]
  assert.equal((await photo()).title, 'Harbour')
  assert.equal((await photo()).description, 'Sunrise')

  await title.fill('Local title')
  await other.locator('.editor-form input[name=title]').fill('New title')
  await save(other)
  await page.locator('.picture[aria-label="New title"]').waitFor()
  const conflict = page.getByRole('dialog', { name: 'Changes detected' })
  await page.locator('.editor-form .primary').click()
  await conflict.getByRole('button', { name: 'Keep editing' }).click()
  await page.locator('.editor-form[aria-busy=false]').waitFor()
  assert.equal((await photo()).title, 'New title')
  assert.equal(await title.inputValue(), 'Local title')
  assert.ok(await page.locator('.editor-form .primary').isEnabled())
  await page.locator('.editor-form .primary').click()
  await conflict.getByRole('button', { name: 'Overwrite' }).click()
  await page.locator('.editor-form[aria-busy=false]').waitFor()
  assert.equal((await photo()).title, 'Local title')

  // These two selections would be identical if joined by a comma and a space.
  await addTags(page.locator('.editor-form'), ['Film, 35mm'])
  await addTags(other.locator('.editor-form'), ['Film', '35mm'])
  await other.locator('.editor-form textarea').fill('After sunset')
  await save(other)
  await page.waitForFunction(() => document.querySelector('.editor-form textarea').value === 'After sunset')
  await page.locator('.editor-form .primary').click()
  await conflict.getByRole('button', { name: 'Overwrite' }).click()
  await page.locator('.editor-form[aria-busy=false]').waitFor()
  assert.deepEqual((await photo()).tags, ['Test', 'Film, 35mm'])
})

it('resolves duplicate-only and mixed batches by selection position even with identical names', async (t) => {
  const { page, admin } = await dashboard(t)
  const buffer = await readFile(fixture)
  const file = { name: 'sea.png', mimeType: 'image/png', buffer }
  const second = { ...file, buffer: Buffer.concat([buffer, Buffer.from('a second image')]) }
  await upload(page, { files: [file, file, second], tags: ['Sea', 'Summer', ' Sea '] })
  const panel = page.getByRole('region', { name: 'Uploads' })
  await panel.locator('[data-state="duplicate"]').waitFor()
  await panel.locator('[data-state="done"]').nth(1).waitFor()
  assert.equal(await panel.getByRole('group', { name: 'sea.png' }).count(), 3)
  await page.locator('.picture').nth(1).waitFor()
  await panel.getByRole('button', { name: 'Hide batch progress' }).click()
  const photos = async () => (await (await page.request.get(`${admin}/photos`)).json()).items
  const before = await photos()
  assert.equal(before.length, 2)
  for (const p of before) {
    assert.equal(p.originalName, file.name)
    assert.deepEqual(p.tags, ['Sea', 'Summer'])
  }
  await upload(page, { files: [{ ...file, name: 'renamed.png' }, second], tags: ['Summer', 'Coast'] })
  await panel.locator('[data-state="duplicate"]').nth(1).waitFor()
  await panel.getByText('Duplicates skipped · 2 · Tags added · 2', { exact: true }).waitFor()
  assert.equal(await panel.getByRole('button', { name: 'Retry' }).count(), 0)
  const after = await photos()
  assert.deepEqual(after.map(p => p.thumbnailUrl), before.map(p => p.thumbnailUrl))
  for (const p of after) {
    assert.equal(p.originalName, file.name)
    assert.deepEqual(p.tags, ['Sea', 'Summer', 'Coast'])
  }
  assert.ok(!JSON.stringify(after).includes('originals/'))
  const jobs = await (await page.request.get(`${admin}/jobs`)).json()
  assert.equal(jobs.filter(j => j.kind === 'process').length, 1)
  await page.getByRole('button', { name: 'Activity' }).click()
  const row = page.locator('.job').filter({ hasText: 'Duplicates skipped · 2' })
  await row.getByText('Photo details').click()
  await row.getByText('renamed.png').waitFor()
  assert.equal(await row.locator('.job-files li').count(), 2)
  assert.ok(!(await row.innerText()).includes('originals/'))
})

it('preserves XMP tags containing commas across editing, suggestions and batch changes', async (t) => {
  const { page, admin, dir } = await dashboard(t)
  const place = 'Washington, DC'
  const season = '秋天，傍晚'
  const image = join(dir, 'city.png')
  await writeFile(image, await readFile(fixture))
  execFileSync(process.env.EXIFTOOL_PATH || 'exiftool', ['-overwrite_original', `-XMP-dc:Subject=${place}`, image])
  await upload(page, { files: image, tags: [] })
  const photos = async () => (await (await page.request.get(`${admin}/photos`)).json()).items
  const tiles = page.locator('.picture')
  await tiles.first().click()
  const editor = page.locator('.editor-form')
  const input = editor.locator('input[name=tags]')
  assert.deepEqual(await editor.locator('.tag-chips bdi').allTextContents(), [place])
  await addTags(editor, [place, 'Temporary'])
  await input.press('Backspace')
  assert.ok(await editor.locator('.primary').isDisabled())
  await input.fill(season)
  await save(page)
  assert.deepEqual((await photos())[0].tags, [place, season])
  await page.locator('.detail').getByRole('button', { name: 'Close' }).click()

  await page.locator('.top-actions .primary').click()
  const modal = page.locator('.upload-dialog')
  await modal.locator('input[type=file]').setInputFiles(fixture)
  const existing = modal.locator('datalist option[value="Washington, DC"]')
  await addTags(modal, [await existing.getAttribute('value'), season])
  assert.equal(await existing.count(), 0)
  await modal.locator('.primary').click()
  await tiles.nth(1).waitFor()
  for (const photo of await photos()) assert.deepEqual(photo.tags, [place, season])

  for (const action of ['removeTags', 'addTags']) {
    await page.getByRole('button', { name: 'Select loaded' }).click()
    await page.getByRole('button', { name: 'Edit tags' }).click()
    const batch = page.locator('.tag-modal')
    await batch.locator('select').selectOption(action)
    assert.ok(await batch.locator('.primary').isDisabled())
    await addTags(batch, [place, season])
    await batch.locator('.primary').click()
    await batch.waitFor({ state: 'detached' })
    const rows = await photos()
    assert.equal(rows.length, 2)
    for (const photo of rows) assert.deepEqual(photo.tags, action === 'addTags' ? [place, season] : [])
  }
})

it('creates, filters, renames, merges and deletes tags without losing photos', async (t) => {
  const { page, admin } = await dashboard(t)
  await upload(page, { tags: ['Trip', 'Blue'] })
  await page.locator('.picture').waitFor()
  await page.getByRole('button', { name: 'Hide batch progress' }).click()
  const manager = page.getByRole('button', { name: 'Tags', exact: true })
  await manager.click()
  const rows = page.locator('.tag-list li')
  const row = name => rows.filter({ has: page.getByText(name, { exact: true }) })
  const modal = page.getByRole('dialog')
  await row('Trip').getByText('Published · 1').click()
  await page.locator('.picture').waitFor()
  assert.equal(await page.getByRole('button', { name: 'Filters' }).locator('b').textContent(), '1')
  await page.goBack()
  await row('Trip').waitFor()
  const create = page.getByRole('button', { name: 'Create tag' })
  await create.click()
  await modal.getByLabel('Tag name').fill('Winter, 2026')
  await modal.getByRole('button', { name: 'Create tag' }).click()
  await row('Winter, 2026').getByText('Unused').waitFor()
  const query = page.getByRole('searchbox', { name: 'Search tags' })
  await query.fill('tri')
  assert.equal(await rows.count(), 1)
  await row('Trip').getByRole('button', { name: 'Rename tag' }).click()
  await modal.getByLabel('Tag name').fill('Travel，旅行')
  await modal.getByRole('button', { name: 'Save changes' }).click()
  await page.getByText('No matching tags').waitFor()
  await query.clear()
  await row('Travel，旅行').getByRole('button', { name: 'Merge tags' }).click()
  const merge = modal.getByRole('button', { name: 'Merge tags' })
  assert.ok(await merge.isDisabled())
  await modal.getByLabel('Merge into').selectOption({ label: 'Blue' })
  await merge.click()
  await row('Travel，旅行').waitFor({ state: 'detached' })
  assert.equal(await rows.count(), 2)
  await row('Blue').getByText('Published · 1').waitFor()
  for (const width of [320, 390, 768, 1280]) {
    await page.setViewportSize({ width, height: 720 })
    assert.ok(await page.locator('.page-scroll').evaluate(el => el.scrollWidth <= el.clientWidth))
  }
  await row('Blue').getByRole('button', { name: 'Delete tag' }).click()
  await modal.getByRole('button', { name: 'Delete tag' }).click()
  await row('Blue').waitFor({ state: 'detached' })
  const { items } = await (await page.request.get(`${admin}/photos`)).json()
  assert.equal(items.length, 1)
  assert.deepEqual(items[0].tags, [])
  await page.getByRole('button', { name: /All photos/ }).click()
  await page.locator('.picture').click()
  const editor = page.locator('.editor-form')
  await addTags(editor, ['Test'])
  const option = editor.locator('datalist option[value="Winter, 2026"]')
  await editor.locator('input[name=tags]').fill(await option.getAttribute('value'))
  await editor.getByRole('button', { name: 'Add tag' }).click()
  assert.equal(await option.count(), 0)
  await save(page)
  const updated = await (await page.request.get(`${admin}/photos`)).json()
  assert.deepEqual(updated.items[0].tags, ['Test', 'Winter, 2026'])
})
