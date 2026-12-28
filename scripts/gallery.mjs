import { copyFileSync, cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { basename, join, resolve } from 'node:path'
import process from 'node:process'
import { fileURLToPath } from 'node:url'

import { build } from 'vite'

import { SHARE_EMBED_SCRIPT } from '../../packages/sdk/src/share-embed-script.ts'

const root = fileURLToPath(new URL('../../', import.meta.url))
const web = join(root, 'apps/web')
const dist = join(root, 'luma/dist/gallery')
const require = createRequire(join(web, 'package.json'))
const { DOMParser } = require('linkedom')

// Vite writes the route table into src, and the static plugins read files even
// in server mode. Build a private copy so neither operation touches a real library.
const sandbox = mkdtempSync(join(root, 'luma/.gallery-'))
const project = join(sandbox, 'apps/web')
const cwd = process.cwd()
function clean() {
  process.chdir(cwd)
  rmSync(sandbox, { recursive: true, force: true })
}
process.on('exit', clean)
try {
  for (const path of [
    'package.json',
    'site.config.ts',
    'env.ts',
    'tsconfig.json',
    'scripts',
    'packages/builder/src/path.ts',
    'locales/app',
    'apps/web',
  ]) {
    cpSync(join(root, path), join(sandbox, path), {
      recursive: true,
      filter: file =>
        !['node_modules', 'dist', 'public', 'photos-manifest.json', 'generated-routes.ts', '(debug)'].includes(
          basename(file),
        ) && !basename(file).startsWith('.env'),
    })
  }
  symlinkSync(join(web, 'node_modules'), join(project, 'node_modules'), 'junction')
  mkdirSync(join(project, 'src/data'), { recursive: true })
  writeFileSync(join(project, 'src/data/photos-manifest.json'), JSON.stringify({ data: [] }))
  writeFileSync(join(sandbox, 'config.json'), JSON.stringify({ telemetry: { vibeloft: false } }))
  // PageFooter uses a parent-relative alias that would resolve outside the copy.
  const tsconfigPath = join(project, 'tsconfig.json')
  const tsconfig = JSON.parse(readFileSync(tsconfigPath, 'utf8'))
  tsconfig.compilerOptions.paths['~/../../site.config'] = ['../../site.config.ts']
  writeFileSync(tsconfigPath, JSON.stringify(tsconfig))
  // Scan only application sources. The symlinked pnpm tree is outside the copy.
  const css = join(project, 'src/styles/tailwind.css')
  writeFileSync(
    css,
    readFileSync(css, 'utf8').replace('@import \'tailwindcss\';', '@import \'tailwindcss\' source(none);\n@source \'../\';'),
  )
  writeFileSync(join(sandbox, 'pnpm-workspace.yaml'), 'packages: [apps/web]\n')
  const index = join(project, 'index.html')
  writeFileSync(
    index,
    readFileSync(index, 'utf8').replaceAll('<%- title %>', 'Luma').replaceAll('<%- description %>', ''),
  )
  process.chdir(project)
  process.env.BUILD_FOR_SERVER_SERVE = '1'
  process.env.AFILMORY_EMBED_MANIFEST = 'false'
  await build({ root: project, publicDir: false, envDir: false, build: { outDir: dist, emptyOutDir: true } })
}
finally {
  process.off('exit', clean)
  clean()
}

// Keep the upstream tree intact. Give Rust explicit slots in the built HTML.
const path = resolve(dist, 'index.html')
const document = new DOMParser().parseFromString(readFileSync(path, 'utf8'), 'text/html')
for (const node of document.querySelectorAll(
  '#vibeloft-telemetry, link[href*="fonts.google"], link[href*="fonts.gstatic"], meta[name="apple-itunes-app"]',
)) {
  node.remove()
}
document.querySelector('#config').textContent = '/*LUMA_CONFIG*/'
document.querySelector('#manifest').textContent = 'window.__MANIFEST__=/*LUMA_MANIFEST*/;'
document.querySelector('title').textContent = 'LUMA_PAGE_TITLE'
document.querySelector('#splash-screen h1').textContent = 'LUMA_SITE_TITLE'
document.querySelector('#splash-screen p').textContent = 'LUMA_DESCRIPTION'
document.querySelector('meta[name="apple-mobile-web-app-title"]').setAttribute('content', 'LUMA_SITE_TITLE')
document.querySelector('meta[name="description"]').setAttribute('content', 'LUMA_DESCRIPTION')
writeFileSync(path, document.toString())
for (const file of ['favicon.ico', 'apple-touch-icon.png', 'android-chrome-192x192.png']) {
  copyFileSync(join(web, 'public', file), join(dist, file))
}
writeFileSync(join(dist, 'embed.js'), SHARE_EMBED_SCRIPT)
