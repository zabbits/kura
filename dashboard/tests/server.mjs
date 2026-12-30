import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { createServer } from 'node:net'
import { join } from 'node:path'
import process from 'node:process'
import { setTimeout as delay } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'

export const root = fileURLToPath(new URL('../../', import.meta.url))

export async function launch(dir, env = {}) {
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
      ...env,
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
