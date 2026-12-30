import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import process from 'node:process'
import { pathToFileURL } from 'node:url'

import upstream from './upstream.json' with { type: 'json' }

const cache = join(import.meta.dirname, '../.cache/afilmory')
const args = process.argv.slice(2)
const update = args[0] === '--update'
const revision = update ? args[1] : upstream.revision
if (args.length !== (update ? 2 : 0) || !/^[a-f0-9]{40}$/.test(revision)) {
  throw new Error('Usage: node gallery/fetch.mjs [--update <full Afilmory commit SHA>]')
}
const destination = join(cache, revision)
const marker = join(destination, '.kura-sha256')

async function download() {
  const url = `https://codeload.github.com/${upstream.repository}/tar.gz/${revision}`
  process.stderr.write(`Downloading ${url}\n`)
  const response = await fetch(url, { signal: AbortSignal.timeout(120000) })
  if (!response.ok) {
    throw new Error(`Afilmory download failed (HTTP ${response.status})`)
  }
  const archive = await response.bytes()
  const sha256 = createHash('sha256').update(archive).digest('hex')
  if (revision === upstream.revision && sha256 !== upstream.sha256) {
    throw new Error(`Afilmory archive checksum mismatch for ${revision}. Expected ${upstream.sha256}, got ${sha256}`)
  }
  mkdirSync(cache, { recursive: true })
  const temp = mkdtempSync(join(cache, '.fetch-'))
  try {
    // Extract only build inputs from the verified archive.
    const files = [
      'LICENSE',
      'package.json',
      'pnpm-lock.yaml',
      'pnpm-workspace.yaml',
      'tsconfig.json',
      'site.config.ts',
      'env.ts',
      'packages',
      'apps/web',
      // Keep an unselected workspace manifest so pnpm prunes the lockfile to the
      // web dependency graph. With all projects selected it also installs Next.js.
      'apps/ssr/package.json',
      'locales/app',
      'scripts',
      'patches',
      'eslint.config.mjs',
      'plugins/eslint',
    ]
    const prefix = `${upstream.repository.split('/')[1].toLowerCase()}-${revision}`
    execFileSync('tar', ['-xzf', '-', '--strip-components=1', '-C', temp, ...files.map(f => `${prefix}/${f}`)], {
      input: archive,
    })
    const version = join(temp, 'packages/builder/src/manifest/version.ts')
    const { CURRENT_MANIFEST_VERSION } = await import(pathToFileURL(version).href)
    if (CURRENT_MANIFEST_VERSION !== upstream.manifestVersion) {
      throw new Error(
        `Afilmory expects ${CURRENT_MANIFEST_VERSION}. Check Kura's ${upstream.manifestVersion} adapter before updating.`,
      )
    }
    writeFileSync(join(temp, '.kura-sha256'), sha256)
    if (existsSync(destination)) {
      if (!existsSync(marker) || readFileSync(marker, 'utf8') !== sha256) {
        throw new Error(`Unexpected cache contents. Check ${destination} before retrying.`)
      }
    }
    else {
      renameSync(temp, destination)
    }
    if (update) {
      const lock = { ...upstream, revision, sha256 }
      writeFileSync(new URL('./upstream.json', import.meta.url), `${JSON.stringify(lock, null, 2)}\n`)
    }
  }
  finally {
    rmSync(temp, { recursive: true, force: true })
  }
}

async function main() {
  if (update || !existsSync(marker) || readFileSync(marker, 'utf8') !== upstream.sha256) {
    await download()
  }
  // Let callers pass the pinned workspace to pnpm, even on a cache hit.
  process.stdout.write(`${destination}\n`)
}

main().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
