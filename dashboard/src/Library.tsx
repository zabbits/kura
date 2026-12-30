import { useInfiniteQuery } from '@tanstack/react-query'
import { useVirtualizer } from '@tanstack/react-virtual'
import type { FormEvent, MouseEvent, ReactNode } from 'react'
import { useEffect, useMemo, useRef, useState } from 'react'

import { api, notify, report, sendTask, update } from './api'
import { canLeave, useEdits, useSave } from './draft'
import { bytes, date, t, tags } from './i18n'
import type { LibraryStatus, Photo, Photos, Summary } from './types'
import type { Question } from './ui'
import { Button, Empty, Failure, Field, Loader, Modal, SymbolIcon, Tool } from './ui'

type Props = {
  status: LibraryStatus
  mobile: boolean
  tag: string
  clearTag: () => void
  summary: Summary
  upload: () => void
  sync: () => void
  ask: (q: Question) => void
}
const defaults = { camera: '', lens: '', from: '', to: '', tag: '' }
const perPage = 96
const cellGap = 10

function Thumbnail({ item }: { item: Photo }) {
  // Newly imported rows can precede publication of the public gallery snapshot.
  const revision = new URL(item.thumbnailUrl, window.location.origin).search
  return (
    <img
      src={`/api/admin/photos/${item.id}/thumb${revision}`}
      alt={item.title}
      decoding="async"
      draggable={false}
    />
  )
}

function Editor({
  photo,
  close,
  remove,
  restore,
  rebuild,
  destroy,
  mobile,
}: {
  photo: Photo
  close: () => void
  remove: () => void
  restore: () => void
  rebuild: () => void
  destroy: () => void
  mobile: boolean
}) {
  const { busy, save } = useSave()
  const [preview, setPreview] = useState<'original' | 'thumbnail'>()
  const visible = photo.status === 'visible'
  const { draft, changed, edit, merge, reset } = useEdits({
    title: photo.title,
    description: photo.description,
    tags: photo.tags.join(', '),
  })
  function bind(key: keyof typeof draft) {
    return {
      value: draft[key],
      onChange: (e: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) => edit(key, e.target.value),
      disabled: busy,
    }
  }
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const fields = merge()
    if (!fields) {
      return
    }
    const names = fields.tags === photo.tags.join(', ') ? photo.tags : tags(fields.tags)
    void save(async () => {
      await api(`photos/${photo.id}`, 'PATCH', { ...fields, tags: names })
      await update('library')
      reset()
      notify(t('common.saved'))
    })
  }
  const form = (
    <div className="detail-scroll">
      <button
        className="preview"
        type="button"
        onClick={() => setPreview(visible ? 'original' : 'thumbnail')}
        aria-label={t('common.open')}
      >
        <Thumbnail item={photo} />
      </button>
      <div className="file-summary">
        <strong>{photo.s3Key.split('/').pop()}</strong>
        <div>
          {photo.format}
          {' '}
          ·
          {photo.width}
          {' '}
          ×
          {photo.height}
          {' '}
          ·
          {bytes(photo.size)}
        </div>
      </div>
      {visible && (
        <div className="metrics">
          <span title={t('stats.views')}>
            <SymbolIcon name="eye" size={16} />
            {photo.views}
          </span>
          <span title={t('stats.reactions')}>
            <SymbolIcon name="heart" size={16} />
            {photo.reactions}
          </span>
          <span title={t('stats.comments')}>
            <SymbolIcon name="comment" size={16} />
            {photo.comments}
          </span>
          <a href={`/photos/${photo.id}`} target="_blank" rel="noreferrer">
            {t('photo.gallery')}
            <SymbolIcon name="external-link" size={15} />
          </a>
        </div>
      )}
      <form onSubmit={submit} className="editor-form" aria-busy={busy}>
        <Field label={t('photo.title')}>
          <input name="title" {...bind('title')} required maxLength={330} />
        </Field>
        <Field label={t('photo.description')}>
          <textarea
            rows={2}
            name="description"
            placeholder={t('photo.caption')}
            {...bind('description')}
            maxLength={3300}
          />
        </Field>
        <Field label={t('photo.tags')}>
          <input name="tags" placeholder={t('photo.tagsHint')} {...bind('tags')} />
        </Field>
        <Button type="submit" busy={busy} disabled={!changed} kind="primary">
          {t('common.save')}
        </Button>
      </form>
      <dl className="info">
        <dt>{t('grid.taken')}</dt>
        <dd>{date(photo.dateTaken)}</dd>
        {photo.exif?.Model && (
          <>
            <dt>{t('grid.camera')}</dt>
            <dd>
              {photo.exif.Make}
              {' '}
              {photo.exif.Model}
            </dd>
          </>
        )}
        {photo.exif?.LensModel && (
          <>
            <dt>{t('grid.lens')}</dt>
            <dd>{photo.exif.LensModel}</dd>
          </>
        )}
        <dt>{t('photo.key')}</dt>
        <dd>{photo.s3Key}</dd>
      </dl>
      {photo.location && (
        <p className="tip">
          <SymbolIcon name="earth" size={16} />
          {t('photo.gps')}
        </p>
      )}
      {photo.status === 'missing' && <p className="help">{t('grid.missingHelp')}</p>}
      <div className="detail-actions">
        {visible && (
          <>
            <Button icon="refresh-2" onClick={rebuild}>
              {t('grid.rebuild')}
            </Button>
            <Button icon="archive" onClick={remove}>
              {t('grid.hide')}
            </Button>
          </>
        )}
        {photo.status === 'removed' && (
          <Button icon="restore" onClick={restore}>
            {t('grid.restore')}
          </Button>
        )}
        {!visible && (
          <Button kind="quiet" className="red" icon="delete-2" onClick={destroy}>
            {t('grid.destroy')}
          </Button>
        )}
      </div>
      {preview && (
        <Modal title={photo.title} close={() => setPreview(undefined)} variant="lightbox">
          {preview === 'original' ? (
            <img src={photo.originalUrl} alt={photo.title} onError={() => setPreview('thumbnail')} />
          ) : (
            <>
              <Thumbnail item={photo} />
              {visible && <p className="help">{t('photo.thumbnailOnly')}</p>}
            </>
          )}
        </Modal>
      )}
    </div>
  )
  if (mobile) {
    return (
      <Modal title={t('photo.edit')} close={close} variant="mobile-editor">
        {form}
      </Modal>
    )
  }
  return (
    <aside className="detail">
      <div className="section-title">
        <h2>{t('photo.edit')}</h2>
        <Tool icon="close" label={t('common.close')} onClick={close} />
      </div>
      {form}
    </aside>
  )
}

function TagsDialog({ ids, close, finish }: { ids: string[], close: () => void, finish: () => void }) {
  const [busy, setBusy] = useState(false)
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const form = new FormData(event.currentTarget)
    setBusy(true)
    try {
      await api('photos/batch', 'POST', { ids, action: form.get('action'), tags: tags(String(form.get('tags'))) })
      update('library')
      finish()
      close()
      notify(t('common.saved'))
    }
    catch (e) {
      report(e)
    }
    finally {
      setBusy(false)
    }
  }
  return (
    <Modal title={t('grid.editTags')} close={close} locked={busy} variant="tag-modal">
      <form onSubmit={submit}>
        <div className="pair">
          <Field label={t('grid.selection', ids.length)}>
            <select name="action" disabled={busy}>
              <option value="addTags">{t('grid.addTags')}</option>
              <option value="removeTags">{t('grid.removeTags')}</option>
            </select>
          </Field>
          <Field label={t('photo.tags')}>
            <input name="tags" required placeholder={t('photo.tagsHint')} disabled={busy} />
          </Field>
        </div>
        <div className="modal-actions">
          <Button onClick={close} kind="quiet" disabled={busy}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" busy={busy} kind="primary">
            {t('common.save')}
          </Button>
        </div>
      </form>
    </Modal>
  )
}

function Filters({ short, close, children }: { short: boolean, close: () => void, children: ReactNode }) {
  const fields = <div className="filters">{children}</div>
  if (!short) {
    return fields
  }
  return (
    <Modal title={t('grid.filter')} close={close} variant="filter-dialog">
      {fields}
      <div className="modal-actions">
        <Button kind="primary" onClick={close}>{t('common.done')}</Button>
      </div>
    </Modal>
  )
}

export function Library({ status, mobile, summary, tag, clearTag, ask, upload, sync }: Props) {
  const [sort, setSort] = useState('added')
  const [search, setSearch] = useState('')
  const [query, setQuery] = useState('')
  const [filters, setFilters] = useState({ ...defaults, tag })
  const [short, setShort] = useState(window.innerHeight <= 480)
  const [showFilters, setShowFilters] = useState(!!tag && !short)
  const [editor, setEditor] = useState('')
  const [batch, setBatch] = useState(false)
  const [picked, setPicked] = useState<Set<string>>(() => new Set())
  const [size, setSize] = useState(() => Number(localStorage.getItem('kura.size')) || 202)
  const anchorRef = useRef(-1)
  const contentRef = useRef<HTMLDivElement>(null)
  const [width, setWidth] = useState(0)
  const params = new URLSearchParams({ sort, status, search: query, ...filters, limit: String(perPage) }).toString()
  const photos = useInfiniteQuery({
    queryKey: ['photos', params],
    initialPageParam: 0,
    queryFn: ({ pageParam }) => api<Photos>(`photos?${params}&offset=${pageParam}`),
    getNextPageParam: (page, pages) => (page.more ? pages.length * perPage : undefined),
  })
  const list = useMemo(() => {
    const seen = new Set<string>()
    return photos.data?.pages.flatMap(p => p.items).filter(p => !seen.has(p.id) && seen.add(p.id)) ?? []
  }, [photos.data])
  const current = list.find(p => p.id === editor)
  const count = Object.values(filters).filter(Boolean).length
  const selected = list.filter(p => picked.has(p.id)).map(p => p.id)
  const targetSize = mobile ? Math.min(size, short ? 130 : 140) : size
  const columns = Math.max(1, Math.floor((width + cellGap) / targetSize))
  const cell = (width + cellGap) / columns
  const rows = Math.ceil(list.length / columns)
  const virtual = useVirtualizer({
    count: rows + (photos.hasNextPage ? 1 : 0),
    getScrollElement: () => contentRef.current,
    estimateSize: () => cell || size,
    overscan: 3,
  })
  const rendered = virtual.getVirtualItems()
  const last = rendered.at(-1)?.index
  useEffect(() => {
    const timeout = window.setTimeout(() => setQuery(search.trim()), 220)
    return () => window.clearTimeout(timeout)
  }, [search])
  useEffect(() => {
    const el = contentRef.current!
    const observer = new ResizeObserver(([entry]) => setWidth(entry.contentRect.width))
    observer.observe(el)
    return () => observer.disconnect()
  }, [])
  useEffect(() => {
    const height = window.matchMedia('(max-height: 480px)')
    function change() {
      setShort(height.matches)
      setShowFilters(false)
    }
    height.addEventListener('change', change)
    return () => height.removeEventListener('change', change)
  }, [])
  useEffect(() => {
    virtual.measure()
  }, [cell, columns, virtual])
  useEffect(() => {
    if (last !== undefined && last >= rows - 1 && photos.hasNextPage && !photos.isFetching && !photos.error) {
      void photos.fetchNextPage()
    }
  }, [last, rows, photos])
  useEffect(() => {
    setPicked(new Set())
    setEditor('')
    anchorRef.current = -1
    contentRef.current?.scrollTo(0, 0)
  }, [params])
  function navigate(next = '') {
    if (!canLeave()) {
      return false
    }
    setEditor(next)
    return true
  }
  useEffect(() => {
    function escape(event: KeyboardEvent) {
      if (event.defaultPrevented || event.key !== 'Escape' || document.querySelector('[role="dialog"]')) {
        return
      }
      if (editor) {
        navigate()
      }
      else {
        setPicked(new Set())
      }
    }
    window.addEventListener('keydown', escape)
    return () => window.removeEventListener('keydown', escape)
  }, [editor])
  function pick(event: MouseEvent, index: number) {
    if (!navigate()) {
      return
    }
    const id = list[index].id
    const next = new Set(picked)
    if (event.shiftKey && anchorRef.current >= 0) {
      for (const item of list.slice(Math.min(anchorRef.current, index), Math.max(anchorRef.current, index) + 1)) {
        next.add(item.id)
      }
    }
    else if (next.has(id)) {
      next.delete(id)
    }
    else {
      next.add(id)
    }
    anchorRef.current = index
    setPicked(next)
  }
  function reset() {
    setFilters(defaults)
    setSearch('')
    setQuery('')
    if (tag) {
      clearTag()
    }
  }
  function clear() {
    setPicked(new Set())
    anchorRef.current = -1
    setEditor('')
  }
  function act(action: 'remove' | 'restore' | 'delete' | 'rebuild') {
    const ids = editor ? [editor] : selected
    if (editor && !canLeave()) {
      return
    }
    const run = async () => {
      if (action === 'delete' || action === 'rebuild') {
        await sendTask('photos/batch', { action, ids })
      }
      else {
        const { needsSync } = await api<{ needsSync: number }>('photos/batch', 'POST', { action, ids })
        if (needsSync) {
          notify(t('grid.stale', needsSync), true)
        }
        else {
          notify(t('common.saved'))
        }
        update('library')
      }
      clear()
    }
    if (action === 'restore') {
      void run().catch(report)
      return
    }
    if (action === 'remove') {
      ask({ title: t('grid.hideAsk', ids.length), body: t('grid.hideHelp'), action: t('grid.hide'), run })
    }
    if (action === 'delete') {
      ask({
        title: t('grid.destroyAsk', ids.length),
        body: t('grid.destroyHelp'),
        action: t('grid.destroy'),
        danger: true,
        run,
      })
    }
    if (action === 'rebuild') {
      ask({ title: t('grid.rebuildAsk'), body: t('grid.rebuildHelp'), action: t('grid.rebuild'), run })
    }
  }
  const empty = () => {
    if (photos.error) {
      return <Failure error={photos.error} retry={() => void photos.refetch()} />
    }
    if (photos.isPending) {
      return <Loader />
    }
    if (query || count) {
      return (
        <Empty icon="search" title={t('grid.none')}>
          <Button
            onClick={() => {
              if (navigate()) {
                reset()
              }
            }}
          >
            {t('common.reset')}
          </Button>
        </Empty>
      )
    }
    if (status === 'removed') {
      return <Empty icon="archive" title={t('grid.unpublished')} hint={t('grid.unpublishedHelp')} />
    }
    if (status === 'missing') {
      return <Empty icon="check-circle" title={t('grid.complete')} hint={t('grid.completeHelp')} />
    }
    return (
      <Empty icon="pic" title={t('grid.empty')} hint={t('grid.emptyHelp')}>
        <div className="line">
          <Button kind="primary" icon="upload" onClick={upload}>
            {t('grid.upload')}
          </Button>
          <Button icon="refresh-2" onClick={sync}>
            {t('grid.sync')}
          </Button>
        </div>
      </Empty>
    )
  }
  return (
    <div className="library">
      <section className="browser">
        <div className="tools">
          <div className="search">
            <SymbolIcon name="search" size={17} />
            <input
              type="search"
              aria-label={t('grid.search')}
              placeholder={t('grid.search')}
              value={search}
              onChange={(e) => {
                if (navigate()) {
                  setSearch(e.target.value)
                }
              }}
            />
          </div>
          <Button
            icon="filter"
            kind="quiet"
            aria-pressed={showFilters || count > 0}
            aria-expanded={showFilters}
            aria-haspopup={short ? 'dialog' : undefined}
            aria-label={t('grid.filter')}
            onClick={() => setShowFilters(!showFilters)}
          >
            <span className="noncompact">{t('grid.filter')}</span>
            {count > 0 && <b>{count}</b>}
          </Button>
          <div className="sort">
            <SymbolIcon name="sort-descending" />
            <select
              aria-label={t('grid.sort')}
              value={sort}
              onChange={(e) => {
                if (navigate()) {
                  setSort(e.target.value)
                }
              }}
            >
              <option value="added">{t('grid.added')}</option>
              <option value="taken">{t('grid.taken')}</option>
              <option value="views">{t('stats.views')}</option>
              <option value="name">{t('grid.name')}</option>
            </select>
          </div>
          <div className="spacer" />
          <div className="density">
            <SymbolIcon name="layout-grid" size={14} />
            <input
              type="range"
              aria-label={t('grid.size')}
              min={128}
              max={334}
              value={size}
              onChange={(e) => {
                setSize(+e.target.value)
                localStorage.setItem('kura.size', e.target.value)
              }}
            />
            <SymbolIcon name="grid" size={18} />
          </div>
          <Tool
            label={t('grid.pickAll')}
            icon="checkbox"
            aria-pressed={selected.length > 0 && selected.length === list.length}
            onClick={() => {
              if (navigate()) {
                setPicked(new Set(selected.length === list.length ? [] : list.map(p => p.id)))
              }
            }}
            disabled={!list.length}
          />
        </div>
        {showFilters && (
          <Filters short={short} close={() => setShowFilters(false)}>
            {(['tag', 'camera', 'lens'] as const).map(key => (
              <Field key={key} label={t(key === 'tag' ? 'grid.tag' : key === 'camera' ? 'grid.camera' : 'grid.lens')}>
                <select
                  value={filters[key]}
                  onChange={(e) => {
                    if (navigate()) {
                      setFilters({ ...filters, [key]: e.target.value })
                    }
                  }}
                >
                  <option value="">{t('grid.all')}</option>
                  {summary[key === 'tag' ? 'tags' : key === 'camera' ? 'cameras' : 'lenses'].map(option => (
                    <option key={option}>{option}</option>
                  ))}
                </select>
              </Field>
            ))}
            {(['from', 'to'] as const).map(key => (
              <Field key={key} label={t(key === 'from' ? 'grid.from' : 'grid.to')}>
                <input
                  type="date"
                  value={filters[key]}
                  onChange={(e) => {
                    if (navigate()) {
                      setFilters({ ...filters, [key]: e.target.value })
                    }
                  }}
                />
              </Field>
            ))}
            <Button
              kind="quiet"
              onClick={() => {
                if (navigate()) {
                  reset()
                }
              }}
            >
              {t('common.reset')}
            </Button>
          </Filters>
        )}
        {selected.length > 0 && (
          <div className="selection">
            <Tool icon="close" label={t('common.clear')} onClick={clear} />
            <strong title={t('grid.rangeHint')}>{t('grid.selection', selected.length)}</strong>
            <div className="spacer" />
            <Button kind="quiet" icon="tag" onClick={() => setBatch(true)}>
              {t('grid.editTags')}
            </Button>
            {status === 'visible' && (
              <>
                <Button kind="quiet" icon="refresh-2" onClick={() => act('rebuild')}>
                  {t('grid.rebuild')}
                </Button>
                <Button kind="quiet" icon="archive" onClick={() => act('remove')}>
                  {t('grid.hide')}
                </Button>
              </>
            )}
            {status === 'removed' && (
              <Button kind="quiet" icon="restore" onClick={() => act('restore')}>
                {t('grid.restore')}
              </Button>
            )}
            {status !== 'visible' && (
              <Button kind="quiet" icon="delete-2" className="red" onClick={() => act('delete')}>
                {t('grid.destroy')}
              </Button>
            )}
          </div>
        )}
        <div ref={contentRef} className="grid-scroll">
          {list.length === 0 ? (
            empty()
          ) : (
            <div className="grid-stage" style={{ height: virtual.getTotalSize() }}>
              {rendered.map((row) => {
                const start = row.index * columns
                return (
                  <div
                    key={row.key.toString()}
                    className="grid-row"
                    style={{
                      transform: `translateY(${row.start}px)`,
                      gridTemplateColumns: `repeat(${columns},minmax(0,1fr))`,
                      gap: cellGap,
                    }}
                  >
                    {row.index === rows ? (
                      <Loader />
                    ) : (
                      list.slice(start, start + columns).map((p, i) => {
                        const selected = picked.has(p.id)
                        return (
                          <div
                            key={p.id}
                            className={`tile ${selected ? 'picked ' : ''}${editor === p.id ? 'inspecting' : ''}`}
                          >
                            <button
                              type="button"
                              className="picture"
                              aria-label={p.title}
                              onClick={(event) => {
                                if (event.shiftKey || event.metaKey || event.ctrlKey || picked.size) {
                                  pick(event, start + i)
                                }
                                else {
                                  navigate(editor === p.id ? '' : p.id)
                                }
                              }}
                            >
                              <Thumbnail item={p} />
                              <span className="caption">
                                <span>{p.title}</span>
                                <small>{p.format}</small>
                              </span>
                              {(p.video || p.isHDR) && (
                                <span className="badge">
                                  {p.video && <SymbolIcon name="live-photo" size={16} />}
                                  {p.isHDR && 'HDR'}
                                </span>
                              )}
                            </button>
                            <button
                              type="button"
                              className="pick"
                              title={t('grid.rangeHint')}
                              aria-label={`${t('common.select')} ${p.title}`}
                              aria-pressed={selected}
                              onClick={e => pick(e, start + i)}
                            >
                              {selected && <SymbolIcon name="check" size={16} />}
                            </button>
                          </div>
                        )
                      })
                    )}
                  </div>
                )
              })}
            </div>
          )}
        </div>
      </section>
      {current && (
        <Editor
          key={current.id}
          photo={current}
          mobile={mobile}
          close={() => navigate()}
          remove={() => act('remove')}
          restore={() => act('restore')}
          rebuild={() => act('rebuild')}
          destroy={() => act('delete')}
        />
      )}
      {batch && <TagsDialog ids={selected} close={() => setBatch(false)} finish={clear} />}
    </div>
  )
}
