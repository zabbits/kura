import { icons } from '@iconify-json/mingcute'
import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

import { iconNames } from './src/icons.ts'

// Ship just the symbols used by the dashboard. No requests to an icon CDN.
const localIcons = Object.fromEntries(
  iconNames.map((name) => {
    const icon = icons.icons[`${name}-line`]
    if (!icon) {
      throw new Error(`Unknown icon ${name}`)
    }
    return [name, { width: icons.width, height: icons.height, ...icon }]
  }),
)

export default defineConfig({
  plugins: [react(), tailwindcss()],
  define: { __LUMA_ICONS__: JSON.stringify(localIcons) },
  base: '/platform/',
  build: { outDir: '../dist/dashboard', emptyOutDir: true },
})
