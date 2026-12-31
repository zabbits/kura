import assert from 'node:assert/strict'
import { Buffer } from 'node:buffer'
import { randomUUID } from 'node:crypto'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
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

async function upload(page, { files = fixture, folder = '', tags = 'Test' } = {}) {
  await page.locator('.top-actions .primary').click()
  await page.locator('input[type=file]').setInputFiles(files)
  if (folder) {
    await page.locator('.upload-dialog input[name=folder]').fill(folder)
  }
  await page.locator('.upload-dialog input[name=tags]').fill(tags)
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
  assert.equal(await page.getByRole('button', { name: 'Sync storage', exact: true }).count(), 1)
  const search = page.getByRole('searchbox')
  assert.ok(await search.isHidden())
  await publish(page)
  await page.getByRole('button', { name: /Local folder .* · 1 photo$/ }).waitFor()
  await search.fill('no matching title')
  await page.getByText('No matching photos').waitFor()
  assert.ok(await search.isVisible())
  await page.getByRole('button', { name: 'Reset', exact: true }).click()
  await page.locator('.picture').waitFor()
})

it('allows more uploads while earlier batches transfer and keeps the next selection open', async (t) => {
  const { page, admin, dir } = await dashboard(t)
  await page.clock.install()
  const first = Promise.withResolvers()
  const second = Promise.withResolvers()
  const gates = [first, second]
  await page.route(`${admin}/uploads`, async (route) => {
    await gates.shift().promise
    await route.continue()
  })
  const panel = page.getByRole('region', { name: 'Uploads' })
  const dialog = page.locator('.upload-dialog')
  const files = [fixture, join(root, 'tests/fixtures/stripes.webp')]
  await upload(page, { files, folder: '/first/', tags: 'Travel' })
  await panel.getByRole('progressbar', { name: 'first/stripes.png' }).waitFor()
  assert.ok(await panel.getByRole('progressbar', { name: 'first/stripes.webp' }).isVisible())
  assert.ok(await panel.getByText('0 / 2').isVisible())
  assert.equal(await page.locator('.scrim').count(), 0)
  await page.getByRole('button', { name: 'Activity' }).click()
  await upload(page, { folder: 'second', tags: 'Portrait' })
  await panel.getByRole('progressbar', { name: 'second/stripes.png' }).waitFor()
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
  assert.ok(await panel.getByText('first/stripes.png').isVisible())

  await page.evaluate(() => {
    const dataTransfer = new DataTransfer()
    dataTransfer.items.add(new File(['next'], 'next.png', { type: 'image/png' }))
    window.dispatchEvent(new DragEvent('drop', { dataTransfer }))
  })
  await dialog.locator('input[name=folder]').fill('third')
  first.resolve()
  await page.locator('.upload-tasks').waitFor({ state: 'detached' })
  assert.ok(await dialog.getByText('next.png').isVisible())
  assert.equal(await dialog.locator('input[name=folder]').inputValue(), 'third')
  await page.keyboard.press('Escape')
  await page.locator('.job .state.done').nth(3).waitFor()
  const { items } = await (await page.request.get(`${admin}/photos`)).json()
  assert.deepEqual(Object.fromEntries(items.map(p => [p.s3Key, p.tags])), {
    'first/stripes.png': ['first', 'Travel'],
    'first/stripes.webp': ['first', 'Travel'],
    'second/stripes.png': ['second', 'Portrait'],
  })
  assert.deepEqual(await readFile(join(dir, 'photos/first/stripes.png')), await readFile(fixture))
})

it('measures each photo in a single multipart request and counts the paired video only once', async (t) => {
  const { page, admin, dir } = await dashboard(t)
  const movie = Buffer.from('\x00\x00\x00\x20ftypisom\x00\x00\x02\x00isomiso2avc1mp41')
  const image = await readFile(fixture)
  const webp = await readFile(join(root, 'tests/fixtures/stripes.webp'))
  // Pause just before sending so the browser cannot skip intermediate events for the tiny fixtures.
  await page.evaluate(() => {
    const send = XMLHttpRequest.prototype.send
    XMLHttpRequest.prototype.send = function (body) {
      XMLHttpRequest.prototype.send = send
      window.bodyBytes = body.arrayBuffer().then(bytes => Array.from(new Uint8Array(bytes)))
      window.progress = loaded => this.upload.dispatchEvent(new ProgressEvent('progress', {
        lengthComputable: true, loaded, total: body.size,
      }))
      window.resume = () => send.call(this, body)
    }
  })
  await upload(page, {
    files: [
      { name: '海.MOV', mimeType: 'video/quicktime', buffer: movie },
      { name: '海.png', mimeType: 'image/png', buffer: image },
      { name: 'sky.webp', mimeType: 'image/webp', buffer: webp },
    ],
    folder: '旅行',
    tags: '日出',
  })
  const panel = page.getByRole('region', { name: 'Uploads' })
  const live = panel.getByRole('group', { name: '旅行/海.png' })
  const sky = panel.getByRole('group', { name: '旅行/sky.webp' })
  assert.equal(await panel.getByRole('group').count(), 2)
  const body = Buffer.from(await page.evaluate(() => window.bodyBytes))
  const middle = (movie.length + image.length) / 2
  await page.evaluate(n => window.progress(n), body.indexOf(image) + middle - movie.length)
  await live.locator('progress[value="50"]').waitFor()
  assert.equal(await sky.getByRole('progressbar').getAttribute('value'), '0')
  assert.ok(await live.getByText('Uploading 50%', { exact: true }).isVisible())
  assert.ok(await sky.getByText('Waiting', { exact: true }).isVisible())
  assert.ok(await panel.getByText('0 / 2').isVisible())
  const toggle = panel.getByRole('button', { name: /Uploads/ })
  await toggle.click()
  await page.evaluate(n => window.progress(n), body.indexOf(image) + image.length)
  await panel.getByText('1 / 2').waitFor()
  await page.evaluate(n => window.progress(n), body.indexOf(webp) + webp.length / 2)
  await toggle.click()
  await sky.locator('progress[value="50"]').waitFor()
  assert.ok(await panel.getByText('1 / 2').isVisible())
  assert.equal(await live.getByRole('progressbar').getAttribute('value'), '100')
  assert.ok(await live.getByText('Sent', { exact: true }).isVisible())
  assert.ok(await sky.getByText('Uploading 50%', { exact: true }).isVisible())
  await page.evaluate(n => window.progress(n), body.indexOf(webp) + webp.length)
  await panel.getByText('2 / 2').waitFor()
  await page.evaluate(() => window.resume())
  await panel.locator('.transfer-photo[data-state="done"]').nth(1).waitFor()
  assert.ok(await panel.getByText('2 / 2').isVisible())
  assert.deepEqual(await readFile(join(dir, 'photos/旅行/海.MOV')), movie)
  const jobs = await (await page.request.get(`${admin}/jobs`)).json()
  assert.equal(jobs.length, 2)
  const uploadJob = jobs.find(job => job.kind === 'upload')
  const processJob = jobs.find(job => job.kind === 'process')
  assert.equal(processJob.uploadId, uploadJob.id)
  assert.ok(jobs.every(job => job.state === 'done' && job.total === 2))
})

it('matches queued, processing, saving and completed photos by their original positions', async (t) => {
  const { page, admin } = await dashboard(t)
  // Saving to local disk is often faster than one refresh. Hold a snapshot of all stages.
  await page.route(`${admin}/uploads`, route => route.fulfill({ status: 202, json: { id: 'snapshot' } }))
  await page.route(`${admin}/jobs`, route => route.fulfill({
    json: [{ id: 'snapshot', kind: 'upload', state: 'running', done: 1, failed: 0, total: 4 }],
  }))
  await page.route(`${admin}/uploads/snapshot`, route => route.fulfill({
    json: {
      state: 'running',
      pending: { 1: { state: 'saving' }, 2: { state: 'processing' }, 3: { state: 'queued' } },
    },
  }))
  const buffer = await readFile(fixture)
  const stages = ['Completed', 'Saving', 'Processing', 'Queued']
  await upload(page, {
    files: stages.map((_, i) => ({ name: `photo-${i}.png`, mimeType: 'image/png', buffer })),
  })
  const panel = page.getByRole('region', { name: 'Uploads' })
  await panel.locator('.transfer-photo[data-state="saving"]').waitFor()
  assert.ok(await panel.getByText('4 / 4').isVisible())
  for (const [i, label] of stages.entries()) {
    const row = panel.getByRole('group', { name: `photo-${i}.png` })
    assert.ok(await row.getByText(label, { exact: true }).isVisible())
    assert.equal(await row.getAttribute('aria-description'), label)
    assert.ok(await row.locator('.transfer-stage svg').isVisible())
  }
  assert.equal(await panel.getByRole('progressbar').count(), 0)
})

it('retries an original storage conflict without re-uploading the batch', async (t) => {
  const { page, admin, dir } = await dashboard(t)
  const conflict = join(dir, 'photos/stripes.webp')
  await writeFile(conflict, 'existing file')
  let posts = 0
  page.on('request', (request) => {
    if (request.method() === 'POST' && request.url() === `${admin}/uploads`) posts++
  })
  await upload(page, { files: [fixture, join(root, 'tests/fixtures/stripes.webp')] })
  const panel = page.getByRole('region', { name: 'Uploads' })
  const first = panel.getByRole('group', { name: 'stripes.png' })
  const second = panel.getByRole('group', { name: 'stripes.webp' })
  await second.getByText('A different file already exists at this path.').waitFor()
  await first.getByText('Completed', { exact: true }).waitFor()
  assert.ok(await second.getByText('Upload failed', { exact: true }).isVisible())
  assert.ok(await panel.getByText('2 / 2').isVisible())
  assert.ok(await panel.getByText('1 failed').isVisible())
  await rm(conflict)
  await panel.getByRole('button', { name: 'Retry' }).click()
  await panel.locator('.transfer-photo[data-state="done"]').nth(1).waitFor()
  assert.ok(await panel.getByText('2 / 2').isVisible())
  assert.equal(await panel.getByText('1 failed').count(), 0)
  await page.locator('.picture').nth(1).waitFor()
  assert.equal(posts, 1)
})

it('retries both failed stages in the transfer panel without sending the batch again', async (t) => {
  const { page, admin, dir } = await dashboard(t)
  const png = await readFile(fixture)
  const conflict = join(dir, 'photos/conflict.png')
  await writeFile(conflict, 'different')
  const posts = []
  page.on('request', request => {
    if (request.method() === 'POST') posts.push(request.url())
  })
  await upload(page, {
    files: [
      { name: 'conflict.png', mimeType: 'image/png', buffer: png },
      { name: 'retry.png', mimeType: 'image/png', buffer: Buffer.from('broken') },
    ],
  })
  const panel = page.getByRole('region', { name: 'Uploads' })
  await panel.getByText('Upload failed', { exact: true }).waitFor()
  await panel.getByText('Processing failed', { exact: true }).waitFor()
  const failed = await (await page.request.get(`${admin}/jobs`)).json()
  assert.equal(failed.length, 2)
  await rm(conflict)
  await writeFile(join(dir, 'photos/retry.png'), png)
  await panel.getByRole('button', { name: 'Retry' }).click()
  await panel.locator('.transfer-photo[data-state="done"]').nth(1).waitFor()
  await page.locator('.picture').nth(1).waitFor()
  assert.deepEqual(posts.sort(), [`${admin}/uploads`, ...failed.map(job => `${admin}/jobs/${job.id}/retry`)].sort())
  const jobs = await (await page.request.get(`${admin}/jobs`)).json()
  assert.equal(jobs.filter(job => job.kind === 'process').length, 2)
  assert.ok(jobs.every(job => job.state === 'done' && job.done === job.total))
  assert.equal(jobs.find(job => job.kind === 'upload').total, 2)
})

it('keeps stored originals after a processing failure and exposes per-photo history after reload', async (t) => {
  const { page, admin, dir } = await dashboard(t)
  const file = join(dir, 'photos/retry.png')
  const original = Buffer.from('broken')
  const posts = []
  page.on('request', request => {
    if (request.method() === 'POST') posts.push(request.url())
  })
  await upload(page, {
    files: [
      { name: 'stripes.png', mimeType: 'image/png', buffer: await readFile(fixture) },
      { name: 'retry.png', mimeType: 'image/png', buffer: original },
    ],
  })
  const panel = page.getByRole('region', { name: 'Uploads' })
  await panel.getByText('Processing failed', { exact: true }).waitFor()
  assert.deepEqual(await readFile(file), original)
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
  const jobs = await (await page.request.get(`${admin}/jobs`)).json()
  const processId = jobs.find(job => job.kind === 'process').id
  await writeFile(file, await readFile(fixture))
  await processing.getByRole('button', { name: 'Retry' }).click()
  await processing.locator('.state.done').waitFor()
  await processing.locator('.job-files li').filter({ hasText: 'retry.png' }).getByText('Completed').waitFor()
  assert.deepEqual(posts, [`${admin}/uploads`, `${admin}/jobs/${processId}/retry`])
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
  await upload(page, { folder: 'slow' })
  await upload(page, { folder: '.hidden', tags: 'Travel, Test' })
  const panel = page.getByRole('region', { name: 'Uploads' })
  await panel.getByRole('alert').filter({ hasText: /relative path/ }).waitFor()
  const stopped = page.waitForEvent('requestfailed', request => request.url() === `${admin}/uploads`)
  await panel.getByRole('button', { name: 'Stop upload' }).click()
  await stopped
  gate.resolve()
  await panel.getByText('slow/stripes.png').waitFor({ state: 'detached' })
  const retry = panel.getByRole('button', { name: 'Retry' })
  await retry.click()
  await page.keyboard.press('Escape')
  await retry.click()
  const dialog = page.locator('.upload-dialog')
  assert.ok(await dialog.getByText('stripes.png').isVisible())
  assert.equal(await dialog.locator('input[name=tags]').inputValue(), 'Travel, Test')
  const folder = dialog.locator('input[name=folder]')
  assert.equal(await folder.inputValue(), '.hidden')
  await folder.fill('fixed')
  await dialog.locator('.primary').click()
  await page.locator('.picture').waitFor()
  await panel.locator('.transfer-photo[data-state="done"]').waitFor()
  await panel.getByRole('button', { name: 'Hide batch progress' }).click()
  assert.equal(await panel.count(), 0)
  const { items } = await (await page.request.get(`${admin}/photos`)).json()
  assert.equal(items[0].s3Key, 'fixed/stripes.png')
  assert.deepEqual(items[0].tags, ['fixed', 'Travel', 'Test'])
})

it('limits thumbnail decodes, skips removed rows and uploads the original file', async (t) => {
  const { page, dir } = await dashboard(t)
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
  assert.deepEqual(await readFile(join(dir, 'photos/stripes.png')), buffer)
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

it('pairs thumbnail sliders with exact values and preserves the sync interval across toggles', async (t) => {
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
  assert.ok(!await sync.isChecked())
  assert.ok(await interval.isHidden())
  await sync.click()
  assert.equal(await interval.inputValue(), '60')
  await interval.fill('0')
  assert.ok(await sync.isChecked())
  assert.ok(await interval.evaluate(el => el.validity.rangeUnderflow))
  await interval.fill('45')
  await sync.click()
  await sync.click()
  assert.equal(await interval.inputValue(), '45')
  for (const width of [320, 390, 561, 921, 1366]) {
    await page.setViewportSize({ width, height: 720 })
    assert.ok(await page.locator('.page-scroll').evaluate(el => el.scrollWidth <= el.clientWidth))
  }
  await save(page)
  const readSite = async () => (await (await page.request.get(`${admin}/settings`)).json()).site
  const site = await readSite()
  assert.equal(site.thumbSize, 1280)
  assert.equal(site.quality, 88)
  assert.equal(site.scanMinutes, 45)
  await page.reload()
  assert.equal(await interval.inputValue(), '45')
  await sync.click()
  await save(page)
  assert.equal((await readSite()).scanMinutes, 0)
  await page.getByRole('button', { name: 'Reprocess all' }).click()
  const rebuild = page.getByRole('dialog', { name: 'Reprocess all published photos?' })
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
  await page.getByRole('button', { name: /本地目录 · 0 B · 0 张照片/ }).click()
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
})
