import assert from 'node:assert/strict'
import { Buffer } from 'node:buffer'
import { createHash, generateKeyPairSync, randomUUID, sign } from 'node:crypto'
import { once } from 'node:events'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { text } from 'node:stream/consumers'
// eslint-disable-next-line test/no-import-node-test -- This standalone dashboard uses node --test.
import { it } from 'node:test'

import { chromium } from 'playwright'

import { launch } from './server.mjs'

const clientId = 'kura'
const owner = randomUUID()
const email = 'owner@example.org'
const password = randomUUID()
const encoded = value => Buffer.from(JSON.stringify(value)).toString('base64url')

// A disposable issuer on a separate host from the gallery. Exercise discovery,
// the browser redirect, PKCE and signed ID tokens without external accounts.
async function issuerFixture(t, confidential) {
  const { publicKey, privateKey } = generateKeyPairSync('rsa', { modulusLength: 2048 })
  const jwk = { ...publicKey.export({ format: 'jwk' }), use: 'sig', alg: 'RS256', kid: 'test' }
  const pending = new Map()
  const test = { secret: confidential ? randomUUID() : '', claims: {}, exchanges: 0 }
  const errors = []
  const server = createServer(async (req, res) => {
    try {
      const { issuer, origin, secret } = test
      const { pathname, searchParams: params } = new URL(req.url, issuer)
      const send = data => res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(data))
      const redirect = `${origin}/api/admin/oidc/callback`
      if (pathname === '/tenant/.well-known/openid-configuration') {
        return send({
          issuer,
          authorization_endpoint: `${issuer}/authorize`,
          token_endpoint: `${issuer}/token`,
          jwks_uri: `${issuer}/jwks`,
          response_types_supported: ['code'],
          subject_types_supported: ['public'],
          id_token_signing_alg_values_supported: ['RS256'],
          token_endpoint_auth_methods_supported: test.postOnly ? ['client_secret_post'] : ['client_secret_basic', 'client_secret_post', 'none'],
        })
      }
      if (pathname === '/tenant/jwks') {
        return send({ keys: [jwk] })
      }
      if (pathname === '/tenant/authorize') {
        assert.equal(params.get('client_id'), clientId)
        assert.equal(params.get('redirect_uri'), redirect)
        assert.equal(params.get('response_type'), 'code')
        assert.equal(params.get('scope'), 'openid')
        assert.equal(params.get('code_challenge_method'), 'S256')
        assert.ok(params.get('state') && params.get('nonce') && params.get('code_challenge'))
        assert.ok(!params.has('client_secret') && !params.has('token') && !params.has('email'))
        if (test.cancel) {
          const query = new URLSearchParams({ state: params.get('state'), error: 'access_denied' })
          return res.writeHead(302, { Location: `${redirect}?${query}` }).end()
        }
        const code = randomUUID()
        pending.set(code, { params, claims: test.claims })
        const query = new URLSearchParams({ code, state: params.get('state'), iss: issuer })
        return res.writeHead(302, { Location: `${redirect}?${query}` }).end()
      }
      if (pathname === '/tenant/token') {
        assert.equal(req.method, 'POST')
        const data = new URLSearchParams(await text(req))
        assert.equal(data.get('grant_type'), 'authorization_code')
        assert.equal(data.get('redirect_uri'), redirect)
        if (secret && !test.postOnly) {
          assert.equal(req.headers.authorization, `Basic ${Buffer.from(`${clientId}:${secret}`).toString('base64')}`)
        }
        else {
          assert.equal(data.get('client_id'), clientId)
          assert.equal(data.get('client_secret'), secret || null)
          assert.equal(req.headers.authorization, undefined)
        }
        const request = pending.get(data.get('code'))
        assert.ok(request)
        pending.delete(data.get('code'))
        const challenge = createHash('sha256').update(data.get('code_verifier')).digest('base64url')
        assert.equal(challenge, request.params.get('code_challenge'))
        test.exchanges++
        await test.beforeToken?.()
        const now = Math.floor(Date.now() / 1000)
        const access = randomUUID()
        const claims = {
          iss: issuer,
          aud: clientId,
          sub: owner,
          iat: now,
          exp: now + 120,
          nonce: request.params.get('nonce'),
          at_hash: createHash('sha256').update(access).digest().subarray(0, 16).toString('base64url'),
          email,
          email_verified: true,
          ...request.claims,
        }
        const body = `${encoded({ alg: 'RS256', typ: 'JWT', kid: 'test' })}.${encoded(claims)}`
        const signature = sign('sha256', Buffer.from(body), privateKey)
        if (test.invalidSignature) {
          signature[0] ^= 1
        }
        return send({
          token_type: 'Bearer',
          access_token: access,
          id_token: `${body}.${signature.toString('base64url')}`,
        })
      }
      res.writeHead(404).end()
    }
    catch (error) {
      errors.push(error)
      res.writeHead(500).end()
    }
  }).listen(0, '127.0.0.1')
  await once(server, 'listening')
  test.issuer = `http://localhost:${server.address().port}/tenant`
  t.after(async () => {
    await new Promise(resolve => server.close(resolve))
    assert.deepEqual(errors, [])
  })
  return test
}

async function setup(t, { oidcOnly = false, dashboard = false, pin = true } = {}) {
  const idp = await issuerFixture(t, !oidcOnly)
  const dir = await mkdtemp(join(tmpdir(), 'kura-oidc-'))
  let app
  let browser
  t.after(async () => {
    await browser?.close()
    await app?.stop()
    await rm(dir, { recursive: true, force: true })
  })
  async function restart(env = {}) {
    await app?.stop()
    const provider = dashboard ? {} : {
      KURA_OIDC_NAME: 'Pocket ID',
      KURA_OIDC_ISSUER: idp.issuer,
      KURA_OIDC_CLIENT_ID: clientId,
      KURA_OIDC_CLIENT_SECRET: idp.secret,
      KURA_OIDC_SUBJECT: pin ? owner : '',
    }
    app = await launch(dir, { ...provider, ...env })
    idp.origin = app.origin
  }
  await restart(oidcOnly ? { KURA_PASSWORD_LOGIN: 'false' } : {})
  const token = (await readFile(join(dir, 'data/setup-token'), 'utf8')).trim()
  const open = async () => {
    browser ??= await chromium.launch()
    const page = await browser.newPage({ locale: 'en-US' })
    page.setDefaultTimeout(6000)
    await page.goto(`${idp.origin}/platform/`)
    return page
  }
  return { idp, restart, open, token }
}

async function account(page) {
  await page.locator('.nav-link').filter({ hasText: 'Settings' }).click()
  await page.locator('.panel-tabs').getByText('Account').click()
  return page.getByRole('switch', { name: /Allow password sign-in/ })
}

it('only an OIDC owner can disable password sign-in and revoke password sessions', { timeout: 45000 }, async (t) => {
  const { idp, restart, open, token } = await setup(t)
  const local = await open()
  await local.getByText('Create gallery with email and password').click()
  await local.locator('input[name=token]').fill(token)
  await local.locator('input[name=email]').fill(email)
  await local.locator('input[name=password]').fill(password)
  await local.getByRole('button', { name: 'Create gallery', exact: true }).click()
  assert.ok(await (await account(local)).isDisabled())
  const toggle = (page, enabled) => page.request.post(`${idp.origin}/api/admin/password-login`, { data: { enabled } })
  assert.equal((await toggle(local, false)).status(), 403)

  const page = await open()
  const signIn = page.getByRole('button', { name: 'Sign in with Pocket ID' })
  idp.cancel = true
  await signIn.click()
  await page.getByText(/did not grant access/).waitFor()
  idp.cancel = false
  idp.claims = { sub: 'another-user-with-the-same-email' }
  await signIn.click()
  await page.getByText(/does not have owner access/).waitFor()
  idp.claims = {}
  await signIn.click()
  const button = await account(page)
  assert.ok(await button.isChecked())
  await button.click()
  await page.getByRole('dialog').getByRole('button', { name: 'Disable password sign-in' }).click()
  await page.getByRole('dialog').waitFor({ state: 'detached' })
  assert.ok(!(await button.isChecked()))
  assert.equal(await page.locator('input[name=oldPassword]').count(), 0)
  await local.getByText('Sign in with Pocket ID').waitFor()
  assert.equal(await local.locator('input[name=password]').count(), 0)
  assert.equal((await local.request.get(`${idp.origin}/api/admin/settings`)).status(), 401)
  const login = () => local.request.post(`${idp.origin}/api/admin/login`, { data: { email, password } })
  assert.equal((await login()).status(), 403)
  const change = await page.request.post(`${idp.origin}/api/admin/password`, { data: { oldPassword: password, password } })
  assert.equal(change.status(), 403)
  await page.goto('about:blank')
  await restart({ KURA_PASSWORD_LOGIN: 'true' })
  assert.equal((await login()).status(), 200)
  await restart()
  const session = async () => (await page.request.get(`${idp.origin}/api/admin/session`)).json()
  assert.equal((await session()).oidcSession, true)
  assert.equal((await session()).passwordLogin, false)
  assert.equal((await local.request.get(`${idp.origin}/api/admin/settings`)).status(), 401)
  assert.equal((await toggle(page, true)).status(), 200)
  assert.equal((await login()).status(), 200)
  await restart({ KURA_PASSWORD_LOGIN: 'false' })
  assert.equal((await local.request.get(`${idp.origin}/api/admin/settings`)).status(), 401)
  assert.equal((await toggle(page, true)).status(), 403)
  await restart({ KURA_OIDC_SUBJECT: 'new-owner' })
  assert.equal((await session()).owner, false)
})

it('OIDC-only setup verifies the token and identity before creating a passwordless owner', { timeout: 45000 }, async (t) => {
  const { idp, restart, open, token } = await setup(t, { oidcOnly: true })
  const page = await open()
  const create = page.getByRole('button', { name: 'Create gallery with Pocket ID' })
  await create.waitFor()
  assert.equal(await page.locator('input[name=password]').count(), 0)
  const form = async () => {
    await page.locator('input[name=token]').fill(token)
    await page.locator('input[name=email]').fill(email)
    await create.click()
  }
  idp.claims = { sub: 'not-the-owner' }
  await form()
  await page.getByText(/does not have owner access/).waitFor()
  idp.claims = {}
  await form()
  const button = await account(page)
  assert.ok(await button.isDisabled())
  assert.ok(!(await button.isChecked()))
  assert.equal(await page.locator('input[type=password]').count(), 0)
  await page.getByRole('button', { name: 'Sign out' }).click()
  await page.getByText('Sign in with Pocket ID').waitFor()
  assert.equal(await page.locator('input').count(), 0)
  await restart()
  await page.goto(`${idp.origin}/platform/`)
  await page.getByText('Sign in with Pocket ID').click()
  await account(page)
  await page.locator('input[name=password]').fill(password)
  await page.getByRole('button', { name: 'Set password' }).click()
  await page.locator('input[name=oldPassword]').waitFor()
  const state = await (await page.request.get(`${idp.origin}/api/admin/session`)).json()
  assert.ok(state.passwordLogin && state.oidcSession)
})

async function authorize(idp, body = {}) {
  const start = await fetch(`${idp.origin}/api/admin/oidc`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  })
  assert.equal(start.status, 200)
  const cookie = start.headers.get('set-cookie').split(';')[0]
  const { url } = await start.json()
  const redirect = await fetch(url, { redirect: 'manual' })
  const callback = redirect.headers.get('location')
  const finish = async (withCookie = true) => {
    const result = await fetch(callback, { headers: withCookie ? { cookie } : {}, redirect: 'manual' })
    assert.equal(result.status, 303)
    assert.equal(result.headers.get('cache-control'), 'no-store')
    assert.equal(result.headers.get('referrer-policy'), 'no-referrer')
    const target = result.headers.get('location')
    assert.equal(result.headers.getSetCookie().some(c => c.startsWith('kura_session=')), target === '/platform/')
    return target
  }
  return finish
}

it('binds each authorization to one browser and validates signed ID token claims', { timeout: 30000 }, async (t) => {
  const { idp, token } = await setup(t)
  idp.postOnly = true
  const attempt = () => authorize(idp, { setup: { token, email, title: 'Test' } })
  idp.invalidSignature = true
  const finish = await attempt()
  assert.equal(await finish(false), '/platform/?oidc=expired')
  assert.equal(idp.exchanges, 0)
  assert.equal(await finish(), '/platform/?oidc=failed')
  assert.equal(await finish(), '/platform/?oidc=expired')
  assert.equal(idp.exchanges, 1)
  idp.invalidSignature = false
  for (const claims of [
    { iss: 'https://another.example.org' },
    { nonce: 'different-request' },
    { sub: '' },
    { sub: 'a'.repeat(256) },
    { exp: 1 },
    { iat: Math.floor(Date.now() / 1000) + 600 },
    { aud: 'another-app' },
    { azp: 'another-party' },
    { at_hash: 'invalid' },
  ]) {
    idp.claims = claims
    const next = await attempt()
    assert.equal(await next(), '/platform/?oidc=failed')
  }
  const state = await (await fetch(`${idp.origin}/api/admin/session`)).json()
  assert.ok(state.setup && !state.owner)
})

it('configures OIDC in Account, links the first verified owner and keeps the binding after restart', { timeout: 45000 }, async (t) => {
  const { idp, open, restart, token } = await setup(t, { dashboard: true })
  const page = await open()
  await page.locator('input[name=token]').fill(token)
  await page.locator('input[name=email]').fill(email)
  await page.locator('input[name=password]').fill(password)
  await page.getByRole('button', { name: 'Create gallery', exact: true }).click()
  const toggle = await account(page)
  const configure = page.getByRole('button', { name: 'Configure OIDC' })
  await configure.click()
  assert.equal(await page.getByLabel(/Callback URL/).inputValue(), `${idp.origin}/api/admin/oidc/callback`)
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin: idp.origin })
  await page.getByRole('button', { name: 'Copy URL' }).click()
  await page.getByText('Callback URL copied').waitFor()
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), `${idp.origin}/api/admin/oidc/callback`)
  await page.getByText(/first account to sign in/).waitFor()
  await page.locator('input[name=issuer]').fill(idp.issuer)
  await page.locator('input[name=name]').fill('Pocket ID')
  await page.locator('input[name=clientId]').fill(clientId)
  await page.locator('input[name=clientSecret]').fill(idp.secret)
  const save = page.getByRole('button', { name: 'Save changes' })
  await save.click()
  const bind = page.getByRole('button', { name: 'Sign in and link account' })
  await bind.waitFor()
  assert.ok(await toggle.isDisabled())
  const settings = async () => (await (await page.request.get(`${idp.origin}/api/admin/settings`)).json()).oidc
  const session = async () => (await page.request.get(`${idp.origin}/api/admin/session`)).json()
  const initial = await settings()
  assert.equal(initial.hasSecret, true)
  assert.equal(initial.subject, null)
  assert.equal(initial.clientSecret, undefined)
  assert.equal((await session()).oidc, 'Pocket ID')
  await configure.click()
  assert.equal(await page.locator('input[name=clientSecret]').inputValue(), '')
  await save.click()

  idp.claims = { sub: 'unverified' }
  idp.invalidSignature = true
  await bind.click()
  await page.getByText(/OIDC sign-in failed/).waitFor()
  assert.equal((await settings()).subject, null)
  assert.equal((await session()).oidcSession, false)
  idp.invalidSignature = false
  idp.claims = { sub: owner, email: 'different-email@example.org' }
  await bind.click()
  await page.getByText(`Owner linked · ${owner}`).waitFor()
  assert.ok(await toggle.isEnabled())
  assert.equal((await session()).oidcSession, true)
  assert.equal((await settings()).subject, owner)
  await toggle.click()
  await page.getByRole('dialog').getByRole('button', { name: 'Disable password sign-in' }).click()
  await page.getByRole('dialog').waitFor({ state: 'detached' })
  assert.equal((await session()).passwordLogin, false)
  await configure.click()
  assert.ok(await page.getByRole('switch', { name: /Enable OIDC/ }).isDisabled())
  const data = { name: 'Pocket ID', issuer: idp.issuer, clientId, enabled: false }
  const disable = await page.request.put(`${idp.origin}/api/admin/settings/oidc`, { data })
  assert.equal(disable.status(), 409)
  assert.equal((await disable.json()).error, 'password_required')

  await page.goto('about:blank')
  await restart()
  assert.equal((await session()).oidcSession, true)
  assert.equal((await settings()).subject, owner)
  const other = await open()
  const button = other.getByRole('button', { name: 'Sign in with Pocket ID' })
  await button.waitFor()
  assert.equal(await other.locator('input[name=password]').count(), 0)
  idp.claims = { sub: 'another-user', email }
  await button.click()
  await other.getByText(/does not have owner access/).waitFor()
  idp.claims = { sub: owner }
  await button.click()
  await account(other)
  await other.getByText(`Owner linked · ${owner}`).waitFor()

  // Replacing the credentials keeps the owner but requires a fresh sign-in
  // before the fallback password can be disabled again.
  const passwordLogin = `${idp.origin}/api/admin/password-login`
  assert.equal((await page.request.post(passwordLogin, { data: { enabled: true } })).status(), 200)
  idp.secret = randomUUID()
  const rotate = await page.request.put(`${idp.origin}/api/admin/settings/oidc`, {
    data: { ...data, enabled: true, clientSecret: idp.secret },
  })
  assert.equal(rotate.status(), 204)
  assert.equal((await session()).owner, false)
  assert.equal((await page.request.post(passwordLogin, { data: { enabled: false } })).status(), 401)
  await button.click()
  await account(other)
  await other.getByText(`Owner linked · ${owner}`).waitFor()
})

it('accepts just one first OIDC user and rejects a callback for replaced settings', { timeout: 30000 }, async (t) => {
  const { idp, open, token } = await setup(t, { dashboard: true })
  const page = await open()
  const admin = `${idp.origin}/api/admin`
  const response = await page.request.post(`${admin}/setup`, { data: { token, email, title: 'Test', password } })
  assert.equal(response.status(), 200)
  const settings = async () => (await (await page.request.get(`${admin}/settings`)).json()).oidc
  const save = async (enabled, name, clientSecret = '') => {
    const data = { issuer: idp.issuer, name, clientId, clientSecret, enabled }
    const result = await page.request.put(`${admin}/settings/oidc`, { data })
    assert.equal(result.status(), 204)
  }
  await save(true, 'Original', idp.secret)
  const stale = await authorize(idp)
  idp.beforeToken = async () => {
    await save(true, 'New name')
    idp.beforeToken = undefined
  }
  assert.equal(await stale(), '/platform/?oidc=expired')
  assert.equal((await settings()).subject, null)

  const subjects = ['first-user', 'second-user']
  idp.claims = { sub: subjects[0] }
  const left = await authorize(idp)
  idp.claims = { sub: subjects[1] }
  const right = await authorize(idp)
  const results = await Promise.all([left(), right()])
  const winner = results.indexOf('/platform/')
  assert.deepEqual([...results].sort(), ['/platform/', '/platform/?oidc=denied'])
  assert.equal((await settings()).subject, subjects[winner])
  await save(false, 'Disabled')
  await save(true, 'New name')
  idp.claims = { sub: subjects[1 - winner] }
  assert.equal(await (await authorize(idp))(), '/platform/?oidc=denied')
  idp.claims = { sub: subjects[winner] }
  assert.equal(await (await authorize(idp))(), '/platform/')
})

it('allows first-time setup via an unpinned OIDC provider only with the setup token', { timeout: 30000 }, async (t) => {
  const { idp, token } = await setup(t, { pin: false, oidcOnly: true })
  const body = { setup: { token, email, title: 'First sign-in' } }
  const stale = await authorize(idp, body)
  idp.claims = { sub: 'initial-oidc-owner' }
  const first = await authorize(idp, body)
  assert.equal(await first(), '/platform/')
  assert.equal(await stale(), '/platform/?oidc=expired')
  idp.claims = {}
  assert.equal(await (await authorize(idp))(), '/platform/?oidc=denied')
})
