import type { FormEvent } from 'react'
import { useEffect, useRef, useState } from 'react'

import { notify, requireAuth, update } from './api'
import { bytes, errorText, t, tags } from './i18n'
import { Button, Field, Modal, SymbolIcon, Tool } from './ui'

const formats = '.jpg,.jpeg,.png,.webp,.avif,.heic,.heif,.hif,.tiff,.tif,.gif,.bmp,.mov,.mp4'
const video = (name: string) => /\.(?:mov|mp4)$/i.test(name)
const baseName = (name: string) => name.slice(0, name.lastIndexOf('.'))

function validate(files: File[], limit: number) {
  if (files.some(f => !f.size || f.size > limit)) {
    return t('error.file_too_large')
  }
  if (files.length > 200 || files.reduce((n, f) => n + f.size, 0) > limit * 8) {
    return t('upload.maxBatch')
  }
  if (
    files.some(
      f =>
        f.name.startsWith('.') || !formats.split(',').includes(f.name.slice(f.name.lastIndexOf('.')).toLowerCase()),
    )
    || new Set(files.map(f => f.name)).size !== files.length
  ) {
    return t('error.bad_filename')
  }
  const photos = new Set(files.filter(f => !video(f.name)).map(f => baseName(f.name)))
  if (files.some(f => video(f.name) && !photos.has(baseName(f.name)))) {
    return t('error.unpaired_video')
  }
  return ''
}

// Browsers can allocate a full image even when asked for a small bitmap.
// Serialize decodes and retain only the 2x thumbnail for each 36px icon.
let previews = Promise.resolve()
const previewSize = 72
const maxAutoPixels = 16 * 1024 * 1024 // 64 MiB at four bytes per pixel

async function needsPreviewClick(file: File) {
  // TIFF dimensions require parsing its directories. Leave it to the viewer.
  if (file.type === 'image/tiff' || /\.tiff?$/i.test(file.name)) {
    return true
  }
  if (file.type !== 'image/png' && !/\.png$/i.test(file.name)) {
    return false
  }
  // PNG stores width and height at fixed offsets in its first chunk (IHDR).
  const header = new DataView(await file.slice(0, 24).arrayBuffer())
  return header.byteLength === 24 && header.getUint32(12) === 0x49484452
    && header.getUint32(16) * header.getUint32(20) > maxAutoPixels
}

async function thumbnail(file: File, canvas: HTMLCanvasElement) {
  const image = await createImageBitmap(file)
  try {
    if (!canvas.isConnected) {
      return
    }
    const side = Math.min(image.width, image.height)
    const x = (image.width - side) / 2
    const y = (image.height - side) / 2
    canvas.getContext('2d')!.drawImage(image, x, y, side, side, 0, 0, previewSize, previewSize)
  }
  finally {
    image.close()
  }
}

function Preview({ file, limit, busy }: { file: File, limit: number, busy: boolean }) {
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const [state, setState] = useState<'auto' | 'deferred' | 'requested' | 'ready' | 'failed'>('auto')
  useEffect(() => {
    const canvas = canvasRef.current
    if (busy || !canvas || !window.createImageBitmap || (state !== 'auto' && state !== 'requested')) {
      return
    }
    let visible = false
    let queued = false
    const observer = new IntersectionObserver((entries) => {
      visible = entries.at(-1)!.isIntersecting
      if (!visible || queued) {
        return
      }
      queued = true
      previews = previews.then(async () => {
        if (!visible || !canvas.isConnected) {
          queued = false
          return
        }
        observer.disconnect()
        try {
          if (state === 'auto' && await needsPreviewClick(file)) {
            setState('deferred')
          }
          else if (visible) {
            await thumbnail(file, canvas)
            setState('ready')
          }
        }
        catch {
          setState('failed')
          if (visible && state === 'requested') {
            notify(t('upload.noPreview'))
          }
        }
      })
    })
    observer.observe(canvas.parentElement!)
    return () => {
      visible = false
      observer.disconnect()
    }
  }, [file, state, busy])
  return (
    <div className="file-icon">
      {file.size <= limit && (file.type.startsWith('image/') || /\.(?:png|tiff?)$/i.test(file.name)) && (
        <canvas ref={canvasRef} width={previewSize} height={previewSize} hidden={state !== 'ready'} aria-hidden />
      )}
      {state === 'deferred' || state === 'requested' ? (
        <Tool
          icon="eye"
          label={`${t('upload.preview')} ${file.name}`}
          busy={state === 'requested'}
          disabled={busy}
          onClick={() => setState('requested')}
        />
      ) : (
        state !== 'ready' && <SymbolIcon name={video(file.name) ? 'video-camera' : 'pic'} />
      )}
    </div>
  )
}

export function Upload({ initial, limit, close }: { initial: File[], limit: number, close: () => void }) {
  const [entries, setEntries] = useState(() => initial.map((file, id) => ({ file, id })))
  const nextIdRef = useRef(initial.length)
  const files = entries.map(entry => entry.file)
  const [failure, setFailure] = useState('')
  const [progress, setProgress] = useState<number>()
  const [highlight, setHighlight] = useState(false)
  const pickerRef = useRef<HTMLInputElement>(null)
  const requestRef = useRef<XMLHttpRequest>(null)
  const busy = progress !== undefined
  const problem = validate(files, limit)
  function add(incoming: FileList | null) {
    if (!incoming || busy) {
      return
    }
    const batch = Array.from(incoming, file => ({ file, id: nextIdRef.current++ }))
    setFailure('')
    setEntries(previous => [...previous, ...batch])
  }
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (problem || busy || !files.length) {
      return
    }
    const values = new FormData(event.currentTarget)
    values.set('tags', JSON.stringify(tags(String(values.get('tags')))))
    values.set(
      'folder',
      String(values.get('folder'))
        .trim()
        .replace(/^\/+|\/+$/g, ''),
    )
    files.forEach(file => values.append('files', file, file.name))
    const xhr = new XMLHttpRequest()
    requestRef.current = xhr
    setProgress(0)
    setFailure('')
    xhr.open('POST', '/api/admin/uploads')
    xhr.upload.onprogress = (event) => {
      if (event.lengthComputable) {
        setProgress(Math.floor((100 * event.loaded) / event.total))
      }
    }
    xhr.onabort = () => setProgress(undefined)
    xhr.onerror = () => {
      setProgress(undefined)
      setFailure(t('error.network'))
    }
    xhr.responseType = 'json'
    xhr.onload = () => {
      if (xhr.status === 401) {
        requireAuth()
        return
      }
      if (xhr.status >= 200 && xhr.status < 300) {
        update('jobs')
        notify(t('upload.queued'))
        close()
      }
      else {
        setProgress(undefined)
        setFailure(xhr.status === 413 ? t('upload.maxBatch') : errorText(xhr.response?.error || 'internal'))
      }
    }
    xhr.send(values)
  }
  return (
    <Modal title={t('upload.heading')} close={close} locked={busy} variant="upload-dialog">
      <form
        onSubmit={submit}
        onDragOver={(e) => {
          e.preventDefault()
          setHighlight(true)
        }}
        onDragLeave={(e) => {
          if (!e.currentTarget.contains(e.relatedTarget as Node)) {
            setHighlight(false)
          }
        }}
        onDrop={(e) => {
          e.preventDefault()
          setHighlight(false)
          add(e.dataTransfer.files)
        }}
        className={highlight ? 'upload-active' : ''}
      >
        <input
          ref={pickerRef}
          type="file"
          accept={formats}
          multiple
          hidden
          onChange={(e) => {
            add(e.target.files)
            e.target.value = ''
          }}
        />
        {files.length === 0 ? (
          <button type="button" className="dropzone" onClick={() => pickerRef.current?.click()}>
            <SymbolIcon name="upload" size={28} />
            <strong>{t('upload.drop')}</strong>
            <span>{t('upload.choose')}</span>
            <small>{t('upload.limits', limit / 1048576)}</small>
          </button>
        ) : (
          <div className="upload-list">
            <div className="list-heading">
              <strong>{t('upload.total', files.length)}</strong>
              <small>{bytes(files.reduce((n, f) => n + f.size, 0))}</small>
              <Button kind="quiet" icon="add" disabled={busy} onClick={() => pickerRef.current?.click()}>
                {t('upload.more')}
              </Button>
            </div>
            <div className="file-list">
              {entries.map(({ file, id }) => (
                <div className="file-row" key={id}>
                  <Preview file={file} limit={limit} busy={busy} />
                  <strong title={file.name}>{file.name}</strong>
                  <small>{bytes(file.size)}</small>
                  <Tool
                    label={t('common.remove')}
                    icon="close"
                    disabled={busy}
                    onClick={() => {
                      setEntries(entries.filter(entry => entry.id !== id))
                      setFailure('')
                    }}
                  />
                </div>
              ))}
            </div>
          </div>
        )}
        <p className="help">{t('upload.pair')}</p>
        <div className="pair">
          <Field label={t('upload.folder')}>
            <input name="folder" placeholder={t('upload.folderHint')} disabled={busy} />
          </Field>
          <Field label={t('photo.tags')}>
            <input name="tags" placeholder={t('photo.tagsHint')} disabled={busy} />
          </Field>
        </div>
        <div className="tip">
          <SymbolIcon name="information" size={16} />
          {t('upload.warning')}
        </div>
        {(problem || failure) && (
          <p className="error-text" role="alert">
            {problem || failure}
          </p>
        )}
        {busy && (
          <div className="transfer">
            <div>
              <span>{t('upload.stay')}</span>
              <strong>
                {progress}
                %
              </strong>
            </div>
            <progress max={100} value={progress} />
          </div>
        )}
        <div className="modal-actions">
          <Button kind="quiet" onClick={() => (busy ? requestRef.current?.abort() : close())}>
            {t(busy ? 'upload.cancel' : 'common.cancel')}
          </Button>
          <Button type="submit" kind="primary" icon="upload" busy={busy} disabled={!!problem || files.length === 0}>
            {t(busy ? 'upload.pending' : 'upload.publish')}
          </Button>
        </div>
      </form>
    </Modal>
  )
}
