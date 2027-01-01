import { queryOptions, useQueries } from '@tanstack/react-query'
import type { FormEvent } from 'react'
import { memo, useCallback, useEffect, useRef, useState } from 'react'

import { api, ApiError, notify, report, update } from './api'
import { bytes, errorText, t } from './i18n'
import type { IconName } from './icons'
import type { UploadPhoto } from './multipart'
import { groupPhotos, UploadQueue, video } from './multipart'
import type { TagSelection } from './Tags'
import { selectedTags, TagField } from './Tags'
import type { Job, JobFile } from './types'
import { Button, Modal, SymbolIcon, Tool } from './ui'

const formats = '.jpg,.jpeg,.png,.webp,.avif,.heic,.heif,.hif,.tiff,.tif,.gif,.bmp,.mov,.mp4'

function validate(files: File[], limit: number, photos?: UploadPhoto[]) {
  if (files.some(f => !f.size || f.size > limit)) {
    return t('error.file_too_large')
  }
  if (files.length > 200) {
    return t('upload.maxBatch')
  }
  if (
    files.some(
      f =>
        f.name.startsWith('.') || !formats.split(',').includes(f.name.slice(f.name.lastIndexOf('.')).toLowerCase()),
    )
  ) {
    return t('error.bad_filename')
  }
  if (!photos) {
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

function Preview({ file, limit }: { file: File, limit: number }) {
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const [state, setState] = useState<'auto' | 'deferred' | 'requested' | 'ready' | 'failed'>('auto')
  useEffect(() => {
    const canvas = canvasRef.current
    if (!canvas || !window.createImageBitmap || (state !== 'auto' && state !== 'requested')) {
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
  }, [file, state])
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
          onClick={() => setState('requested')}
        />
      ) : (
        state !== 'ready' && <SymbolIcon name={video(file.name) ? 'video-camera' : 'pic'} />
      )}
    </div>
  )
}

export type UploadDraft = { files: File[], tags?: string[], replace?: { id: string, index: number } }

type DialogProps = {
  initial: UploadDraft
  limit: number
  close: () => void
  start: (photos: UploadPhoto[], tags: string[]) => void
}

// Progress events from earlier uploads shouldn't revalidate or redraw the next batch.
const UploadDialog = memo(function UploadDialog({ initial, limit, close, start }: DialogProps) {
  const [entries, setEntries] = useState(() => initial.files.map((file, id) => ({ file, id })))
  const [selection, setSelection] = useState<TagSelection>({ tags: initial.tags ?? [], tagInput: '' })
  const nextIdRef = useRef(initial.files.length)
  const files = entries.map(entry => entry.file)
  const [highlight, setHighlight] = useState(false)
  const pickerRef = useRef<HTMLInputElement>(null)
  const photos = groupPhotos(files)
  const problem = validate(files, limit, photos)
  function add(incoming: FileList | null) {
    if (!incoming) {
      return
    }
    const batch = Array.from(incoming, file => ({ file, id: nextIdRef.current++ }))
    setEntries(previous => [...previous, ...batch])
  }
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!problem && photos?.length) {
      start(photos, selectedTags(selection))
    }
  }
  return (
    <Modal title={t('upload.heading')} close={close} variant="upload-dialog">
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
              <Button kind="quiet" icon="add" onClick={() => pickerRef.current?.click()}>
                {t('upload.more')}
              </Button>
            </div>
            <div className="file-list">
              {entries.map(({ file, id }) => (
                <div className="file-row" key={id}>
                  <Preview file={file} limit={limit} />
                  <strong title={file.name}>{file.name}</strong>
                  <small>{bytes(file.size)}</small>
                  <Tool
                    label={t('common.remove')}
                    icon="close"
                    onClick={() => setEntries(entries.filter(entry => entry.id !== id))}
                  />
                </div>
              ))}
            </div>
          </div>
        )}
        <p className="help">{t('upload.pair')}</p>
        <TagField value={selection} change={setSelection} />
        <div className="tip">
          <SymbolIcon name="information" size={16} />
          {t('upload.warning')}
        </div>
        {problem && (
          <p className="error-text" role="alert">
            {problem}
          </p>
        )}
        <div className="modal-actions">
          <Button kind="quiet" onClick={close}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" kind="primary" icon="upload" disabled={!!problem || files.length === 0}>
            {t('upload.publish')}
          </Button>
        </div>
      </form>
    </Modal>
  )
})

type Item = {
  index: number
  name: string
  live: boolean
  size: number
  // Release both File objects as soon as the server accepts the photo.
  request?: { photo: UploadPhoto, percent?: number, error?: string, edit?: boolean }
}

type Selection = { id: string, source: string, tags: string[] }
type Batch = { selection: Selection, items: Item[] }

type ServerPhoto = {
  state: JobFile['state'] | 'publishing'
  phase?: 'upload' | 'process'
  addedTags?: number
  jobId?: string
  error?: string | null
}
type UploadStatus = {
  state: Job['state']
  discarded: number[]
  pending: Record<number, ServerPhoto>
  results: Record<number, ServerPhoto>
  duplicates: number
  addedTags: number
}

function uploadStatus(id: string) {
  return api<UploadStatus>(`uploads/${id}`, 'GET', undefined, AbortSignal.timeout(10000))
}

function missing(status: UploadStatus, index: number) {
  return !status.pending[index] && !status.results[index] && !status.discarded.includes(index)
}

// Only one status query per selection, including selections larger than
// Activity's history limit. An earlier response may predate later uploads.
function statusQuery({ selection: { id }, items }: Batch) {
  const accepted = items.filter(item => !item.request).map(item => item.index)
  const incomplete = (status?: UploadStatus) => !status || accepted.some(index => missing(status, index))
  return queryOptions({
    queryKey: ['uploads', id],
    enabled: ({ state }) => accepted.length > 0 && (state.data?.state !== 'done' || incomplete(state.data)),
    queryFn: async () => {
      const status = await uploadStatus(id)
      // Only remove missing rows which were already accepted when this
      // query began. An explicitly dismissed upload disappears from history.
      for (const index of accepted) {
        if (missing(status, index)) status.discarded.push(index)
      }
      return status
    },
    gcTime: 0,
    staleTime: 0,
    refetchInterval: ({ state }) => {
      if (state.error) return state.error instanceof ApiError && state.error.status === 404 ? false : 3000
      if (!state.data || incomplete(state.data) || state.data.state === 'running') return 600
      return state.data.state === 'queued' ? 2000 : false
    },
  })
}

type PhotoProgress = Omit<ServerPhoto, 'state'> & {
  state: 'waiting' | 'uploading' | 'sent' | ServerPhoto['state']
  percent?: number
}

function progressFor({ request, index }: Item, status?: UploadStatus): PhotoProgress {
  if (!request) return status?.pending[index] ?? status?.results[index] ?? { state: 'queued', phase: 'upload' }
  if (request.error) return { state: 'failed', error: request.error }
  const { percent } = request
  return { state: percent === undefined ? 'waiting' : percent < 100 ? 'uploading' : 'sent', percent: percent ?? 0 }
}

const priority = {
  processing: 0, saving: 0, publishing: 0, uploading: 0, storing: 0,
  failed: 1, waiting: 2, queued: 2, sent: 3, stored: 3, duplicate: 4, done: 4,
}
const stageIcons: Partial<Record<PhotoProgress['state'], IconName>> = {
  sent: 'loading',
  queued: 'sandglass',
  storing: 'storage',
  stored: 'check',
  processing: 'loading',
  saving: 'save',
  publishing: 'loading',
  done: 'check-circle',
  duplicate: 'check',
  failed: 'alert',
}

function progressLabel(state: PhotoProgress['state'], phase?: ServerPhoto['phase'], addedTags?: number) {
  if (state === 'duplicate' && addedTags) return t('upload.merged', addedTags)
  if (state === 'failed') return t(phase === 'process' ? 'upload.processFailed' : 'upload.uploadFailed')
  if (state === 'queued' && phase === 'process') return t('upload.processQueued')
  return t(`upload.${state}`)
}

type Actions = {
  remove: (id: string, indices?: number[]) => void
  stop: (id: string, item: Item) => void
  retry: (selection: Selection, item: Item) => void
}

function Retry({ ids }: { ids: string[] }) {
  const [busy, setBusy] = useState(false)
  async function retryJobs() {
    setBusy(true)
    const errors: unknown[] = []
    for (const id of new Set(ids)) {
      try {
        await api(`jobs/${id}/retry`, 'POST')
      }
      catch (error) {
        errors.push(error)
      }
    }
    if (errors.length === 1) report(errors[0])
    if (errors.length > 1) notify(t('upload.retryErrors', errors.length), true)
    void update('jobs')
    setBusy(false)
  }
  if (ids.length === 1) {
    return <Tool icon="refresh-2" label={t('common.retry')} busy={busy} onClick={() => void retryJobs()} />
  }
  return (
    <Button kind="quiet" icon="refresh-2" busy={busy} onClick={() => void retryJobs()}>
      {t('upload.retryFailed')}
    </Button>
  )
}

type RowProps = PhotoProgress & Actions & { selection: Selection, item: Item }
const PhotoRow = memo(function PhotoRow({ selection, item, state, phase, percent, error, addedTags, jobId, stop, retry, remove }: RowProps) {
  const icon = stageIcons[state]
  const label = progressLabel(state, phase, addedTags)
  return (
    <div className="transfer-photo" data-state={state} role="group" aria-label={item.name} aria-description={label}>
      <div className="line">
        <SymbolIcon name={item.live ? 'live-photo' : 'pic'} size={16} />
        <span className="transfer-name" title={item.name}><bdi>{item.name}</bdi></span>
        <span className="transfer-stage">
          {icon && <SymbolIcon name={icon} size={14} />}
          {label}{state === 'uploading' && ` ${percent}%`}
        </span>
        {(state === 'waiting' || state === 'uploading') && (
          <Tool icon="close" label={t('upload.cancel')} onClick={() => stop(selection.id, item)} />
        )}
        {state === 'failed' && (jobId ? <Retry ids={[jobId]} /> : (
          <>
            <Tool icon="refresh-2" label={t('common.retry')} onClick={() => retry(selection, item)} />
            <Tool icon="close" label={t('common.remove')} onClick={() => remove(selection.id, [item.index])} />
          </>
        ))}
      </div>
      {percent !== undefined && <progress aria-label={item.name} max={100} value={percent} />}
      {error && <p className="error-text" role="alert">{errorText(error)}</p>}
    </div>
  )
})

function BatchActions({ id, discarded, complete, autoHide, duplicate, remove }: Pick<Actions, 'remove'> & {
  id: string, discarded?: number[], complete: boolean, autoHide: boolean, duplicate: boolean
}) {
  useEffect(() => {
    if (discarded?.length) remove(id, discarded)
  }, [id, discarded, remove])
  useEffect(() => {
    if (!autoHide || !complete) return
    const timer = window.setTimeout(() => remove(id), duplicate ? 6500 : 3000)
    return () => window.clearTimeout(timer)
  }, [id, complete, autoHide, duplicate, remove])
  return <Tool label={t('upload.hide')} icon="close" onClick={() => remove(id)} />
}

function UploadTasks({ tasks, ...actions }: { tasks: Batch[] } & Actions) {
  const [expanded, setExpanded] = useState(true)
  const results = useQueries({ queries: tasks.map(statusQuery) })
  let total = 0
  let sent = 0
  let failed = 0
  let sending = false
  let processing = false
  const batches = tasks.map((batch, i) => {
    const result = results[i]
    const status = result.data
    const rows = batch.items.map((item) => {
      const progress = progressFor(item, status)
      total++
      if (!item.request || progress.percent === 100) sent++
      if (progress.state === 'failed') failed++
      else if (item.request) sending = true
      else if (progress.state !== 'done' && progress.state !== 'duplicate' && !result.error) processing = true
      return { item, progress }
    })
    rows.sort((a, b) => priority[a.progress.state] - priority[b.progress.state])
    return { batch, rows, result, status }
  })
  return (
    <section className="upload-tasks" aria-label={t('upload.tasks')}>
      <button
        type="button"
        className="line"
        aria-expanded={expanded}
        onClick={() => setExpanded(!expanded)}
        title={sending ? t('upload.stay') : undefined}
      >
        <SymbolIcon name={processing && !sending ? 'loading' : 'upload'} />
        <strong>{t('upload.tasks')}</strong>
        <span className="spacer" title={t('upload.transferred')}>{sent} / {total}</span>
        {failed > 0 && <span className="red">{t('jobs.failedCount', failed)}</span>}
        <SymbolIcon name={expanded ? 'down' : 'up'} />
      </button>
      <div className="transfer-list" hidden={!expanded}>
        {batches.map(({ batch, rows, result, status }) => {
          const complete = rows.every(({ progress }) => progress.state === 'done' || progress.state === 'duplicate')
          const inFlight = batch.items.some(item => item.request && !item.request.error)
          const missing = result.error instanceof ApiError && result.error.status === 404
          const failures = rows.flatMap(({ progress }) =>
            progress.state === 'failed' && progress.jobId ? [progress.jobId] : [])
          return (
            <div className="transfer" key={batch.selection.id} data-complete={complete}>
              <div className="line transfer-heading">
                <small>
                  {t(rows.length === 1 ? 'grid.totalOne' : 'grid.total', rows.length)}
                  {' · '}{bytes(batch.items.reduce((n, item) => n + item.size, 0))}
                </small>
                {failures.length > 1 && <Retry ids={failures} />}
                {!inFlight && (
                  <BatchActions
                    id={batch.selection.id}
                    complete={complete}
                    autoHide={!sending && !processing}
                    duplicate={!!status?.duplicates}
                    discarded={missing ? batch.items.filter(item => !item.request).map(item => item.index) : status?.discarded}
                    remove={actions.remove}
                  />
                )}
              </div>
              {rows.length > 1 && !!status?.duplicates && (
                <p className="duplicate-summary" role="status">
                  {t('upload.duplicates', status.duplicates)}
                  {status.addedTags > 0 && ` · ${t('upload.addedTags', status.addedTags)}`}
                </p>
              )}
              {result.error && !missing && (
                <div className="line error-text" role="alert">
                  {result.error.message}
                  <Tool icon="refresh-2" label={t('common.retry')} onClick={() => void result.refetch()} />
                </div>
              )}
              {rows.map(({ item, progress }) => (
                <PhotoRow key={item.index} selection={batch.selection} item={item} {...actions} {...progress} />
              ))}
            </div>
          )
        })}
      </div>
    </section>
  )
}

type UploadProps = {
  draft?: UploadDraft
  limit: number
  source: string
  select: (draft?: UploadDraft) => void
}

export function Uploads({ draft, limit, source, select }: UploadProps) {
  const [tasks, setTasks] = useState<Batch[]>([])
  const [queue] = useState(() => new UploadQueue())
  useEffect(() => () => queue.clear(), [queue])
  const close = useCallback(() => select(), [select])
  const remove = useCallback((id: string, indices?: number[]) => {
    setTasks(current => current.flatMap((batch) => {
      if (batch.selection.id !== id) return [batch]
      const items = indices ? batch.items.filter(item => !indices.includes(item.index)) : []
      return items.length ? [{ ...batch, items }] : []
    }))
  }, [])
  const stop = useCallback((id: string, item: Item) => {
    if (item.request) queue.stop(item.request.photo)
    remove(id, [item.index])
  }, [queue, remove])
  const send = useCallback(({ id, source, tags }: Selection, { index, request }: Item) => {
    if (!request) return
    const { photo } = request
    function change(next: Item['request']) {
      setTasks(current => current.map(batch => batch.selection.id !== id ? batch : {
        ...batch,
        items: batch.items.map(item => item.index === index ? { ...item, request: next } : item),
      }))
    }
    if (request.error) change({ photo })
    queue.add(photo, {
      batch: { id, source, index },
      tags,
      change: async (outcome) => {
        if ('unconfirmed' in outcome) {
          // A lost response can hide an accepted upload. Keep the File until
          // this exact position is accounted for, even if its siblings finished.
          const status = await uploadStatus(id).catch(() => undefined)
          change(status && !missing(status, index) ? undefined : { photo, error: 'unconfirmed' })
        }
        else change('accepted' in outcome ? undefined : { photo, ...outcome })
      },
    })
  }, [queue])
  const retry = useCallback((selection: Selection, item: Item) => {
    if (!item.request) return
    if (item.request.edit) {
      const { image, companion } = item.request.photo
      select({
        files: companion ? [image, companion] : [image],
        tags: selection.tags,
        replace: { id: selection.id, index: item.index },
      })
    }
    else send(selection, item)
  }, [select, send])
  const start = useCallback((photos: UploadPhoto[], tags: string[]) => {
    const id = Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, '0')).join('')
    const items = photos.map((photo, index) => ({
      index, name: photo.image.name, live: !!photo.companion, request: { photo },
      size: photo.image.size + (photo.companion?.size ?? 0),
    }))
    const selection = { id, source, tags }
    if (draft?.replace) remove(draft.replace.id, [draft.replace.index])
    setTasks(current => [{ selection, items }, ...current])
    for (const item of items) send(selection, item)
    close()
  }, [draft, source, close, remove, send])
  return (
    <>
      {draft && <UploadDialog initial={draft} limit={limit} close={close} start={start} />}
      {tasks.length > 0 && <UploadTasks tasks={tasks} retry={retry} stop={stop} remove={remove} />}
    </>
  )
}
