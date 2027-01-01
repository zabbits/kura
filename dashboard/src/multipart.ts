import { requireAuth } from './api'

export const video = (name: string) => /\.(?:mov|mp4)$/i.test(name)
const baseName = (file: File) => file.name.slice(0, file.name.lastIndexOf('.'))

export type UploadPhoto = { image: File, companion?: File }

// Match by stem before dispatch so a movie selected first travels with its
// image. Repeated still names are fine unless a video makes the pair ambiguous.
export function groupPhotos(files: File[]) {
  const photos: UploadPhoto[] = []
  const byName = new Map<string, UploadPhoto | undefined>()
  for (const image of files) {
    if (video(image.name)) continue
    const photo = { image }
    const name = baseName(image)
    photos.push(photo)
    byName.set(name, byName.has(name) ? undefined : photo)
  }
  for (const file of files) {
    if (!video(file.name)) continue
    const photo = byName.get(baseName(file))
    if (!photo || photo.companion) return
    photo.companion = file
  }
  return photos
}

type Outcome = { percent: number } | { error: string, edit: boolean } | { accepted: true } | { unconfirmed: true }
type Request = {
  batch: { id: string, index: number, source: string }
  tags: string[]
  change: (result: Outcome) => void
}

const concurrency = 3
const confirmationTimeout = 30000

// Share the limit across selections, including retries. Release the slot
// on HTTP completion, independently of the server's processing queue.
export class UploadQueue {
  private waiting = new Map<UploadPhoto, Request>()
  private sending = new Map<UploadPhoto, XMLHttpRequest>()

  add(photo: UploadPhoto, request: Request) {
    this.waiting.set(photo, request)
    this.pump()
  }

  stop(photo: UploadPhoto) {
    this.waiting.delete(photo)
    this.sending.get(photo)?.abort()
  }

  clear() {
    this.waiting.clear()
    for (const xhr of this.sending.values()) xhr.abort()
  }

  private pump() {
    for (const [photo, { batch, tags, change }] of this.waiting) {
      if (this.sending.size >= concurrency) return
      this.waiting.delete(photo)
      const body = new FormData()
      body.append('batch', JSON.stringify(batch))
      body.append('tags', JSON.stringify(tags))
      body.append('files', photo.image)
      if (photo.companion) body.append('files', photo.companion)
      const xhr = new XMLHttpRequest()
      this.sending.set(photo, xhr)
      xhr.open('POST', '/api/admin/uploads')
      xhr.responseType = 'json'
      // Only time the response. A large file can legitimately take much
      // longer to send. Aborting releases the slot before checking receipt.
      let timer: number | undefined
      function sent() {
        if (timer !== undefined) return
        change({ percent: 100 })
        timer = window.setTimeout(() => {
          xhr.abort()
          change({ unconfirmed: true })
        }, confirmationTimeout)
      }
      xhr.upload.onprogress = ({ loaded, total }) => {
        if (!total) return
        if (loaded === total) sent()
        else change({ percent: Math.floor(100 * loaded / total) })
      }
      xhr.upload.onload = sent
      xhr.onload = () => {
        if (xhr.status === 401) {
          this.waiting.clear()
          requireAuth()
        }
        else if (xhr.status === 202 && xhr.response?.id) {
          change({ accepted: true })
        }
        else if (timer !== undefined && xhr.status >= 500 && !xhr.response?.error) {
          change({ unconfirmed: true })
        }
        else {
          const error = xhr.status === 413 ? 'file_too_large' : xhr.response?.error || 'internal'
          change({ error, edit: xhr.status >= 400 && xhr.status < 500 })
        }
      }
      xhr.onerror = xhr.ontimeout = () => change(timer === undefined
        ? { error: 'network', edit: false }
        : { unconfirmed: true })
      xhr.onloadend = () => {
        window.clearTimeout(timer)
        this.sending.delete(photo)
        this.pump()
      }
      change({ percent: 0 })
      xhr.send(body)
    }
  }
}
