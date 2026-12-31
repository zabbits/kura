import { queryOptions, useQueries } from '@tanstack/react-query'
import type { FormEvent } from 'react'
import { memo, useCallback, useEffect, useRef, useState } from 'react'

import { api, notify, report, requireAuth, update, useJobs } from './api'
import { bytes, errorText, t } from './i18n'
import type { IconName } from './icons'
import type { UploadPhoto } from './multipart'
import { baseName, photoProgress, uploadBody, video } from './multipart'
import type { Job, JobFile } from './types'
import { Button, Field, Modal, SymbolIcon, Tool } from './ui'

const formats = '.jpg,.jpeg,.png,.webp,.avif,.heic,.heif,.hif,.tiff,.tif,.gif,.bmp,.mov,.mp4'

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
  if (files.some(f => video(f.name) && !photos.delete(baseName(f.name)))) {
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

export type UploadDraft = { files: File[], folder?: string, tags?: string }

type DialogProps = {
  initial: UploadDraft
  limit: number
  close: () => void
  start: (files: File[], values: FormData) => void
}

// Progress events from earlier uploads shouldn't revalidate or redraw the next batch.
const UploadDialog = memo(function UploadDialog({ initial, limit, close, start }: DialogProps) {
  const [entries, setEntries] = useState(() => initial.files.map((file, id) => ({ file, id })))
  const nextIdRef = useRef(initial.files.length)
  const files = entries.map(entry => entry.file)
  const [highlight, setHighlight] = useState(false)
  const pickerRef = useRef<HTMLInputElement>(null)
  const problem = validate(files, limit)
  function add(incoming: FileList | null) {
    if (!incoming) {
      return
    }
    const batch = Array.from(incoming, file => ({ file, id: nextIdRef.current++ }))
    setEntries(previous => [...previous, ...batch])
  }
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!problem && files.length) {
      start(files, new FormData(event.currentTarget))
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
        <div className="pair">
          <Field label={t('upload.folder')}>
            <input name="folder" placeholder={t('upload.folderHint')} defaultValue={initial.folder} />
          </Field>
          <Field label={t('photo.tags')}>
            <input name="tags" placeholder={t('photo.tagsHint')} defaultValue={initial.tags} />
          </Field>
        </div>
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

type RequestState = {
  draft: UploadDraft
  xhr: XMLHttpRequest
  sent: number
  error?: string
}

type Transfer = {
  id: number
  photos: UploadPhoto[]
  size: number
} & ({ request: RequestState, job?: never } | { job: string, request?: never })

type ServerPhoto = {
  state: JobFile['state']
  phase?: 'upload' | 'process'
  jobId?: string
  error?: string | null
}
type UploadStatus = {
  state: Job['state']
  // Completed photos are omitted. File indices survive Live Photo pairing and retries.
  pending: Record<number, ServerPhoto>
}
const completed: UploadStatus = { state: 'done', pending: {} }
type ListedState = Job['state'] | 'missing' | undefined

function batchState(jobs: Job[] | undefined, upload: string | undefined, error: Error | null): ListedState {
  if (!upload || !jobs || error) return undefined
  const batch = jobs.filter(job => job.id === upload || job.uploadId === upload)
  for (const state of ['running', 'queued', 'failed'] as const) {
    if (batch.some(job => job.state === state)) return state
  }
  // Never infer completion or dismissal from a truncated activity list.
  if (jobs.length >= 100) return undefined
  // A completed upload hands off all its files atomically. Discarding a
  // failed task on either side must not turn the whole batch into a success.
  const parent = batch.find(job => job.kind === 'upload')
  if (!parent) return 'missing'
  const processed = batch.reduce((sum, job) => sum + (job.kind === 'process' ? job.total : 0), 0)
  return parent.hasFiles && processed !== parent.total ? 'missing' : 'done'
}

function statusQuery({ id, job }: Transfer, listed: ListedState) {
  return queryOptions({
    queryKey: ['uploads', job ?? id],
    // The jobs feed already tells us when a waiting or failed batch starts.
    // Only poll the worker for individual stages while that batch is active.
    enabled: ({ state: { data } }) => !!job && listed !== 'missing' && listed !== 'done' && data?.state !== 'done'
      && (!data || data.state === 'running' || data.state !== listed),
    queryFn: () => api<UploadStatus>(`uploads/${job}`),
    gcTime: 0,
    staleTime: 0,
    refetchInterval: ({ state }) => {
      if (state.data?.state === 'running') {
        return 600
      }
      // A long queue may extend beyond the most recent 100 jobs.
      return state.data?.state === 'queued' ? 2000 : false
    },
  })
}

type PhotoProgress = {
  state: 'waiting' | 'uploading' | 'sent' | ServerPhoto['state']
  phase?: ServerPhoto['phase']
  percent?: number
  error?: string | null
}
function progressFor(photo: UploadPhoto, request?: RequestState, status?: UploadStatus): PhotoProgress {
  if (request?.error) {
    return { state: 'failed' }
  }
  if (request) {
    const { started, percent } = photoProgress(photo, request.sent)
    return { state: !started ? 'waiting' : percent < 100 ? 'uploading' : 'sent', percent }
  }
  return status ? status.pending[photo.index] ?? { state: 'done' } : { state: 'sent', percent: 100 }
}

const priority = {
  processing: 0, saving: 0, uploading: 0, storing: 0,
  failed: 1, waiting: 2, queued: 2, sent: 3, stored: 3, done: 4,
}
const stageIcons: Partial<Record<PhotoProgress['state'], IconName>> = {
  queued: 'sandglass',
  storing: 'storage',
  stored: 'check',
  processing: 'loading',
  saving: 'save',
  done: 'check-circle',
  failed: 'alert',
}

function progressLabel(state: PhotoProgress['state'], phase?: ServerPhoto['phase']) {
  if (state === 'failed') return t(phase === 'process' ? 'upload.processFailed' : 'upload.uploadFailed')
  if (state === 'queued' && phase === 'process') return t('upload.processQueued')
  return state === 'done' || state === 'queued' ? t(`jobs.${state}`) : t(`upload.${state}`)
}

// Most rows are unchanged between XHR progress events, even in a 200-file batch.
const PhotoRow = memo(function PhotoRow({ photo, state, phase, percent, error }: PhotoProgress & { photo: UploadPhoto }) {
  const icon = stageIcons[state]
  const label = progressLabel(state, phase)
  return (
    <div className="transfer-photo" data-state={state} role="group" aria-label={photo.name} aria-description={label}>
      <div className="line">
        <SymbolIcon name={photo.companion ? 'live-photo' : 'pic'} size={16} />
        <span className="transfer-name" title={photo.name}><bdi>{photo.name}</bdi></span>
        <span className="transfer-stage">
          {icon && <SymbolIcon name={icon} size={14} />}
          {label}{state === 'uploading' && ` ${percent}%`}
        </span>
      </div>
      {percent !== undefined && <progress aria-label={photo.name} max={100} value={percent} />}
      {error && <p className="error-text">{errorText(error)}</p>}
    </div>
  )
})

type TaskProps = {
  tasks: Transfer[]
  retry: (batch: UploadDraft) => void
  remove: (id: number) => void
}

function TransferActions({ task, listed, status, autoHide, retry, remove, refresh }: Omit<TaskProps, 'tasks'> & {
  task: Transfer
  listed: ListedState
  status?: UploadStatus
  autoHide: boolean
  refresh: () => void
}) {
  const [busy, setBusy] = useState(false)
  const seen = useRef(false)
  const { id, request, job } = task
  useEffect(() => {
    // An accepted upload may arrive before the next jobs refresh. Only drop a
    // missing job after it was listed (discarded task or a library switch).
    if (listed === 'missing' && seen.current) {
      remove(id)
      return
    }
    if (listed && listed !== 'missing') {
      seen.current = true
    }
    if (!autoHide || status?.state !== 'done') {
      return
    }
    const timer = window.setTimeout(() => remove(id), 2500)
    return () => window.clearTimeout(timer)
  }, [id, listed, status?.state, autoHide, remove])
  async function retryJob() {
    setBusy(true)
    try {
      const failed = Object.values(status?.pending ?? {}).filter(file => file.state === 'failed')
      const ids = new Set(failed.map(file => file.jobId ?? job))
      if (!ids.size) ids.add(job)
      await Promise.all([...ids].map(id => api(`jobs/${id}/retry`, 'POST')))
      // A fast retry can fail again before the next jobs refresh.
      refresh()
    }
    catch (e) {
      report(e)
    }
    finally {
      update('jobs')
      setBusy(false)
    }
  }
  if (request && !request.error) {
    return (
      <Button kind="quiet" onClick={() => request.xhr.abort()}>
        {t('upload.cancel')}
      </Button>
    )
  }
  return (
    <>
      {(request?.error || status?.state === 'failed') && (
        <Button kind="quiet" busy={busy} icon="refresh-2" onClick={() => request ? retry(request.draft) : void retryJob()}>
          {t('common.retry')}
        </Button>
      )}
      <Tool label={t(request ? 'common.remove' : 'upload.hide')} icon="close" onClick={() => remove(id)} />
    </>
  )
}

function UploadTasks({ tasks, retry, remove }: TaskProps) {
  const [expanded, setExpanded] = useState(true)
  const { data: jobs, error } = useJobs()
  const states = tasks.map(task => batchState(jobs, task.job, error))
  const results = useQueries({
    queries: tasks.map((task, i) => statusQuery(task, states[i])),
  })
  const statuses = results.map((result, i) => states[i] === 'done' ? completed : result.data)
  const sending = tasks.some(task => task.request && !task.request.error)
  // Keep completed batches in the count until the other batches finish.
  const processing = tasks.some((task, i) => {
    const state = statuses[i]?.state
    return task.job && !results[i].error && state !== 'done' && state !== 'failed'
  })
  let total = 0
  let sent = 0
  let failed = 0
  const batches = tasks.map((task, i) => {
    const result = results[i]
    const status = statuses[i]
    const rows = task.photos.map((photo) => {
      const progress = progressFor(photo, task.request, status)
      total++
      // A photo can finish transferring long before the batch is accepted.
      if (!task.request || progress.percent === 100) sent++
      if (progress.state === 'failed') failed++
      return { photo, progress }
    })
    // Keep current work in view even in a large batch, preserving selection order within each stage.
    rows.sort((a, b) => priority[a.progress.state] - priority[b.progress.state])
    return (
      <div className="transfer" key={task.id} data-complete={status?.state === 'done'}>
        <div className="line transfer-heading">
          <small>
            {tasks.length > 1 && `${t(task.photos.length === 1 ? 'grid.totalOne' : 'grid.total', task.photos.length)} · `}
            {bytes(task.size)}
          </small>
          <TransferActions
            task={task}
            listed={states[i]}
            status={status}
            autoHide={!sending && !processing}
            retry={retry}
            remove={remove}
            refresh={result.refetch}
          />
        </div>
        {task.request?.error && <p className="error-text" role="alert">{task.request.error}</p>}
        {result.error && status?.state !== 'done' && (
          <div className="line error-text" role="alert">
            {result.error.message}
            <Tool icon="refresh-2" label={t('common.retry')} onClick={() => void result.refetch()} />
          </div>
        )}
        {rows.map(({ photo, progress }) => <PhotoRow key={photo.index} photo={photo} {...progress} />)}
      </div>
    )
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
        <span className="spacer" title={t('upload.sent')}>{sent} / {total}</span>
        {failed > 0 && <span className="red">{t('jobs.failedCount', failed)}</span>}
        <SymbolIcon name={expanded ? 'down' : 'up'} />
      </button>
      <div className="transfer-list" hidden={!expanded}>{batches}</div>
    </section>
  )
}

type UploadProps = {
  draft?: UploadDraft
  limit: number
  select: (draft?: UploadDraft) => void
}

export function Uploads({ draft, limit, select }: UploadProps) {
  const [tasks, setTasks] = useState<Transfer[]>([])
  const nextId = useRef(0)
  const close = useCallback(() => select(), [select])
  const remove = useCallback((id: number) => {
    setTasks(current => current.filter(task => task.id !== id))
  }, [])
  const start = useCallback((files: File[], values: FormData) => {
    const folder = String(values.get('folder')).trim().replace(/^\/+|\/+$/g, '')
    const batch = { files, folder, tags: String(values.get('tags')) }
    const { body, photos } = uploadBody(files, folder, batch.tags)
    const id = nextId.current++
    const info = { id, photos, size: files.reduce((total, file) => total + file.size, 0) }
    const xhr = new XMLHttpRequest()
    const request = { draft: batch, xhr, sent: 0 }
    function change(next: Transfer) {
      setTasks(current => current.map(task => task.id === id ? next : task))
    }
    function fail(error: string) {
      change({ ...info, request: { ...request, error } })
    }
    xhr.open('POST', '/api/admin/uploads')
    xhr.responseType = 'json'
    xhr.upload.onprogress = event => change({ ...info, request: { ...request, sent: event.loaded } })
    xhr.onabort = () => remove(id)
    xhr.onerror = () => fail(t('error.network'))
    xhr.onload = () => {
      if (xhr.status === 401) {
        requireAuth()
        return
      }
      if (xhr.status >= 200 && xhr.status < 300 && xhr.response?.id) {
        // Release the File objects once the server has the batch.
        change({ ...info, job: xhr.response.id })
        update('jobs')
      }
      else {
        fail(xhr.status === 413 ? t('upload.maxBatch') : errorText(xhr.response?.error || 'internal'))
      }
    }
    // Keep a failed batch until its replacement is submitted, even if the user cancels editing.
    setTasks(current => [{ ...info, request }, ...current.filter(task => task.request?.draft !== draft)])
    xhr.send(body)
    close()
  }, [draft, close, remove])
  return (
    <>
      {draft && <UploadDialog initial={draft} limit={limit} close={close} start={start} />}
      {tasks.length > 0 && <UploadTasks tasks={tasks} retry={select} remove={remove} />}
    </>
  )
}
