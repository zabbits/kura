import { tags } from './i18n'

export const video = (name: string) => /\.(?:mov|mp4)$/i.test(name)
export const baseName = (name: string) => name.slice(0, name.lastIndexOf('.'))

type FileRange = { start: number, size: number }
export type UploadPhoto = {
  index: number
  name: string
  image: FileRange
  companion?: FileRange
}

// XHR counts the entire multipart body, including headers. Build it out of
// small headers and the original File blobs so we know the exact byte ranges
// without reading a potentially large batch into JavaScript memory.
export function uploadBody(files: File[], folder: string, tagInput: string) {
  const boundary = 'kura-' + crypto.getRandomValues(new Uint32Array(4)).join('-')
  const field = (name: string) => `--${boundary}\r\nContent-Disposition: form-data; name="${name}"`
  const fields = new Blob([
    field('folder'), '\r\n\r\n', folder, '\r\n',
    field('tags'), '\r\n\r\n', JSON.stringify(tags(tagInput)), '\r\n',
  ])
  const parts: BlobPart[] = [fields]
  let offset = fields.size
  const photos: UploadPhoto[] = []
  const videos = new Map<string, FileRange>()
  files.forEach((file, index) => {
    const filename = file.name.replaceAll('\r', '%0D').replaceAll('\n', '%0A').replaceAll('"', '%22')
    const header = new Blob([
      field('files'), `; filename="${filename}"\r\nContent-Type: application/octet-stream\r\n\r\n`,
    ])
    parts.push(header, file, '\r\n')
    const range = { start: offset + header.size, size: file.size }
    offset = range.start + range.size + 2
    if (video(file.name)) {
      videos.set(baseName(file.name), range)
    }
    else {
      photos.push({ index, name: folder ? `${folder}/${file.name}` : file.name, image: range })
    }
  })
  // Match the server's pairing order, including videos selected before their photo.
  for (const photo of photos) {
    const key = baseName(files[photo.index].name)
    photo.companion = videos.get(key)
    videos.delete(key)
  }
  parts.push(`--${boundary}--\r\n`)
  const body = new Blob(parts, { type: `multipart/form-data; boundary=${boundary}` })
  return { body, photos }
}

export function photoProgress({ image, companion }: UploadPhoto, sent: number) {
  const loaded = (file: FileRange) => Math.min(file.size, Math.max(0, sent - file.start))
  const bytes = loaded(image) + (companion ? loaded(companion) : 0)
  const total = image.size + (companion?.size ?? 0)
  return { started: bytes > 0, percent: Math.floor(100 * bytes / total) }
}
