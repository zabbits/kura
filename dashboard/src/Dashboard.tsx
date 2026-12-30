import * as Dialog from '@radix-ui/react-dialog'
import type { FormEvent } from 'react'
import { useEffect, useState } from 'react'

import { Activity, Discussion } from './Activity'
import {
  active,
  api,
  invalidate,
  notify,
  report,
  requireAuth,
  sendTask,
  startOidc,
  useEvents,
  useJobs,
  useSession,
  useSettings,
  useSummary,
} from './api'
import { canLeave, useUnloadWarning } from './draft'
import { bytes, errorText, t } from './i18n'
import type { IconName } from './icons'
import { Library } from './Library'
import type { Panel } from './Settings'
import { SettingsPanel } from './Settings'
import type { Page, Session } from './types'
import type { Question } from './ui'
import { Brand, Button, Confirmation, Failure, Field, Language, Loader, SymbolIcon, Tool } from './ui'
import { Upload } from './Upload'

function useOidcError() {
  const [error, setError] = useState(() => {
    const reason = new URLSearchParams(window.location.search).get('oidc')
    return reason ? errorText(`oidc_${reason}`) : ''
  })
  useEffect(() => {
    const url = new URL(window.location.href)
    if (url.searchParams.has('oidc')) {
      url.searchParams.delete('oidc')
      window.history.replaceState(null, '', url)
    }
  }, [])
  return [error, setError] as const
}

function SignIn({ session }: { session: Session }) {
  const { setup, oidc, passwordLogin } = session
  const [error, setError] = useOidcError()
  const [busy, setBusy] = useState<'password' | 'oidc'>()
  const [createWithPassword, setCreateWithPassword] = useState(false)
  const [show, setShow] = useState(false)
  const password = passwordLogin && (!setup || !oidc || createWithPassword)
  const oidcLabel = t(setup ? 'login.oidcCreate' : 'login.oidc').replace('{provider}', () => oidc || '')
  async function authenticate(method: 'password' | 'oidc', form?: HTMLFormElement) {
    setBusy(method)
    setError('')
    try {
      const data = form && Object.fromEntries(new FormData(form))
      if (method === 'oidc') {
        await startOidc(setup ? { setup: data } : {})
        return
      }
      await api(setup ? 'setup' : 'login', 'POST', data)
      await invalidate('session')
    }
    catch (e) {
      setError((e as Error).message)
    }
    finally {
      setBusy(undefined)
    }
  }
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    void authenticate(password ? 'password' : 'oidc', event.currentTarget)
  }
  return (
    <main className="login">
      <div className="login-top">
        <Brand />
        <Language />
      </div>
      <div className="login-main">
        <div className="aperture" aria-hidden>
          <svg viewBox="-240 -240 480 480" fill="none" stroke="currentColor">
            {Array.from({ length: 84 }, (_, i) => (
              <rect
                key={i}
                x="-126"
                y="-138"
                width="252"
                height="276"
                rx="56"
                transform={`rotate(${i * 1.08}) scale(${1.22 - i * 0.009})`}
                strokeWidth={1.25}
                opacity={0.3 + i / 130}
              />
            ))}
            <circle r="29" fill="currentColor" />
          </svg>
        </div>
        <form className="login-form" onSubmit={submit}>
          <div className="login-title">
            <h1>{t(setup ? 'login.start' : 'login.welcome')}</h1>
            <p>{t(setup ? 'login.intro' : 'login.hint')}</p>
          </div>
          {error && (
            <div role="alert" className="error-text">
              {error}
            </div>
          )}
          {!setup && oidc && password && (
            <>
              <Button busy={busy === 'oidc'} disabled={!!busy} onClick={() => void authenticate('oidc')}>
                {oidcLabel}
                <SymbolIcon name="arrow-right-up" />
              </Button>
              <div className="login-divider">{t('login.or')}</div>
            </>
          )}
          {setup && (
            <>
              <Field label={t('login.token')} hint={t('login.tokenHint')}>
                <input name="token" type="password" required autoComplete="off" />
              </Field>
              <Field label={t('site.name')}>
                <input name="title" maxLength={100} defaultValue="Kura" required />
              </Field>
            </>
          )}
          {(setup || password) && (
            <Field label={t('login.email')}>
              <input name="email" type="email" required autoComplete="username" placeholder="you@example.com" />
            </Field>
          )}
          {password && (
            <Field label={t('login.password')}>
              <div className="with-action">
                <input
                  name="password"
                  type={show ? 'text' : 'password'}
                  autoComplete={setup ? 'new-password' : 'current-password'}
                  minLength={setup ? 10 : undefined}
                  placeholder={setup ? t('login.passwordHint') : undefined}
                  required
                />
                <Tool
                  icon={show ? 'eye-close' : 'eye'}
                  label={t('login.password')}
                  aria-pressed={show}
                  onClick={() => setShow(!show)}
                />
              </div>
            </Field>
          )}
          <Button type="submit" kind="primary" busy={busy === (password ? 'password' : 'oidc')} disabled={!!busy}>
            {password ? t(setup ? 'login.create' : 'login.submit') : oidcLabel}
            <SymbolIcon name={password ? 'arrow-right' : 'arrow-right-up'} />
          </Button>
          {setup && oidc && passwordLogin && (
            <Button kind="quiet" disabled={!!busy} onClick={() => setCreateWithPassword(!createWithPassword)}>
              {password ? oidcLabel : t('login.passwordCreate')}
            </Button>
          )}
          {!setup && (
            <a className="back-link" href="/">
              <SymbolIcon name="arrow-left" size={16} />
              {t('nav.gallery')}
            </a>
          )}
        </form>
      </div>
    </main>
  )
}

const pages: Record<Page, IconName> = {
  visible: 'photo-album',
  removed: 'archive',
  missing: 'file-warning',
  comments: 'comment',
  jobs: 'task',
  settings: 'settings-3',
}
type Route = Page | `settings/${Exclude<Panel, 'gallery'>}`
function here(): Route {
  const path = window.location.hash.slice(1)
  if (path === 'settings/account' || path === 'settings/storage' || path === 'settings/processing') {
    return path
  }
  return Object.hasOwn(pages, path) ? (path as Page) : 'visible'
}
function Studio({ session }: { session: Session }) {
  const [route, setRoute] = useState(here)
  const [page, panel = 'gallery'] = route.split('/') as [Page, Panel?]
  const [oidcError] = useOidcError()
  useEffect(() => {
    if (oidcError) {
      notify(oidcError, true)
    }
  }, [oidcError])
  const [open, setOpen] = useState(false)
  const [mobile, setMobile] = useState(window.innerWidth <= 920)
  useEffect(() => {
    const layout = window.matchMedia('(max-width: 920px)')
    function change() {
      setMobile(layout.matches)
      setOpen(false)
    }
    layout.addEventListener('change', change)
    return () => layout.removeEventListener('change', change)
  }, [])
  const [upload, setUpload] = useState<File[] | null>(null)
  const [question, setQuestion] = useState<Question>()
  const [dragging, setDragging] = useState(false)
  const [filter, setFilter] = useState('')
  const { data: settings, error: settingsError } = useSettings()
  const { data: summary, error: summaryError } = useSummary()
  const { data: jobs } = useJobs()
  const queue = jobs?.filter(active) ?? []
  const importing = queue.some(job => job.state === 'running' && (job.kind === 'sync' || job.kind === 'upload'))
  const failed = jobs?.filter(j => j.state === 'failed').length || 0
  const online = useEvents()
  useUnloadWarning()
  const library = page === 'visible' || page === 'removed' || page === 'missing'
  useEffect(() => {
    function onChange() {
      const next = here()
      if (next !== route && !canLeave()) {
        window.history.replaceState(null, '', `#${route}`)
        return
      }
      setRoute(next)
      setOpen(false)
    }
    window.addEventListener('hashchange', onChange)
    return () => window.removeEventListener('hashchange', onChange)
  }, [route])
  useEffect(() => {
    if (upload || question) {
      return
    }
    const dragOver = (e: DragEvent) => {
      if (e.dataTransfer?.types.includes('Files')) {
        e.preventDefault()
        setDragging(true)
      }
    }
    const leave = (e: DragEvent) => {
      if (!e.relatedTarget) {
        setDragging(false)
      }
    }
    const drop = (e: DragEvent) => {
      e.preventDefault()
      setDragging(false)
      if (e.dataTransfer?.files.length) {
        setUpload(Array.from(e.dataTransfer.files))
      }
    }
    window.addEventListener('dragover', dragOver)
    window.addEventListener('dragleave', leave)
    window.addEventListener('drop', drop)
    return () => {
      window.removeEventListener('dragover', dragOver)
      window.removeEventListener('dragleave', leave)
      window.removeEventListener('drop', drop)
    }
  }, [upload, question])
  function sync() {
    setQuestion({
      title: t('grid.syncAsk'),
      body: t('grid.syncHelp'),
      action: t('grid.startSync'),
      run: () => sendTask('sync'),
    })
  }
  function navigate(next: Route, tag = '') {
    if ((next !== route || filter !== tag) && !canLeave()) {
      return
    }
    setFilter(tag)
    window.location.hash = next
    setOpen(false)
  }
  const showUpload = () => setUpload([])
  function link(item: Page) {
    const count = item === 'jobs' ? queue.length || failed : item === 'settings' ? null : summary?.[item]
    return (
      <button
        key={item}
        type="button"
        className={`nav-link ${item === page && !filter ? 'current' : ''}`}
        aria-current={item === page ? 'page' : undefined}
        onClick={() => navigate(item)}
      >
        <SymbolIcon name={pages[item]} />
        <span>{t(`nav.${item}`)}</span>
        {!!count && !(item === 'visible' && importing) && (
          <span className={item === 'jobs' && failed && !queue.length ? 'bad-count' : 'nav-count'}>
            {count.toLocaleString()}
          </span>
        )}
      </button>
    )
  }
  if (settingsError || summaryError) {
    return <Failure error={(settingsError || summaryError)!} retry={() => window.location.reload()} />
  }
  if (!settings || !summary) {
    return <Loader />
  }
  const provider = settings.storage.driver
  const sidebar = (
    <aside className="sidebar">
      <div className="side-top">
        <Brand />
        {mobile && (
          <>
            <Dialog.Title className="sr-only">{t('nav.menu')}</Dialog.Title>
            <Tool icon="close" label={t('common.close')} onClick={() => setOpen(false)} />
          </>
        )}
      </div>
      <nav>
        <div className="sidebar-label">{t('nav.section')}</div>
        {link('visible')}
        {link('removed')}
        {link('missing')}
        <div className="sidebar-label">{t('nav.manage')}</div>
        {link('comments')}
        {link('jobs')}
        {link('settings')}
        {summary.tags.length > 0 && (
          <>
            <div className="sidebar-label">{t('nav.tags')}</div>
            {summary.tags.slice(0, 12).map(tag => (
              <button
                type="button"
                key={tag}
                onClick={() => navigate('visible', tag)}
                className={`nav-link tag-link ${page === 'visible' && filter === tag ? 'current' : ''}`}
              >
                <SymbolIcon name="hashtag" size={16} />
                <span>{tag}</span>
              </button>
            ))}
          </>
        )}
      </nav>
      <div className="side-bottom">
        {!online && <p className="offline">{t('jobs.connection')}</p>}
        {queue[0] && (
          <button type="button" className="queue-card" onClick={() => navigate('jobs')}>
            <span>
              <SymbolIcon name="loading" size={16} />
              {t(`jobs.${queue[0].kind}`)}
            </span>
            <progress value={queue[0].total ? queue[0].done : undefined} max={queue[0].total || 1} />
          </button>
        )}
        <div className="side-info">
          <SymbolIcon name={provider === 'local' ? 'folder' : 'cloud'} />
          <div>
            <strong>{provider === 's3' ? settings.storage.bucket : t('storage.local')}</strong>
            <small>{importing ? t('grid.updating') : `${bytes(summary.size)} · ${t('grid.total', summary.visible)}`}</small>
          </div>
        </div>
        <div className="side-links">
          <Language />
          <Tool
            label={t('nav.signOut')}
            icon="exit"
            onClick={() => {
              if (canLeave()) {
                void api('/api/auth/sign-out', 'POST').then(requireAuth).catch(report)
              }
            }}
          />
        </div>
      </div>
    </aside>
  )
  return (
    <div className="studio">
      {!mobile && sidebar}
      <main className="workspace">
        <header className="topbar">
          {mobile && (
            <Dialog.Root open={open} onOpenChange={setOpen}>
              <Dialog.Trigger asChild>
                <Tool label={t('nav.menu')} icon="menu" />
              </Dialog.Trigger>
              <Dialog.Portal>
                <Dialog.Overlay className="mobile-shade" />
                <Dialog.Content asChild aria-describedby={undefined}>{sidebar}</Dialog.Content>
              </Dialog.Portal>
            </Dialog.Root>
          )}
          <h1>{t(`nav.${page}`)}</h1>
          {library && (
            <span className="count" role="status">
              {page === 'visible' && importing ? t('grid.updating') : summary[page].toLocaleString()}
            </span>
          )}
          <div className="top-actions">
            <a className="button quiet to-gallery" href="/" target="_blank" rel="noreferrer" title={t('nav.gallery')}>
              <span>{t('nav.gallery')}</span>
              <SymbolIcon name="arrow-right-up" />
            </a>
            {(library || page === 'jobs') && (
              <>
                <Button
                  className="sync-action"
                  icon="refresh-2"
                  onClick={sync}
                  aria-label={t('grid.sync')}
                  title={t('grid.sync')}
                >
                  <span>{t('grid.sync')}</span>
                </Button>
                <Button icon="upload" kind="primary" onClick={showUpload}>
                  {t('grid.upload')}
                </Button>
              </>
            )}
          </div>
        </header>
        {library && (
          <Library
            key={`${page}:${filter}`}
            summary={summary}
            mobile={mobile}
            status={page}
            tag={filter}
            clearTag={() => setFilter('')}
            upload={showUpload}
            sync={sync}
            ask={setQuestion}
          />
        )}
        {page === 'jobs' && <Activity ask={setQuestion} />}
        {page === 'comments' && <Discussion ask={setQuestion} enabled={session.github && settings.site.comments} />}
        {page === 'settings' && (
          <SettingsPanel
            session={session}
            settings={settings}
            ask={setQuestion}
            panel={panel}
            select={key => navigate(key === 'gallery' ? 'settings' : `settings/${key}`)}
          />
        )}
      </main>
      {question && <Confirmation question={question} close={() => setQuestion(undefined)} />}
      {upload && <Upload initial={upload} limit={session.maxBytes} close={() => setUpload(null)} />}
      {dragging && (
        <div className="drag-cover">
          <SymbolIcon name="upload" size={38} />
          {t('upload.added')}
        </div>
      )}
    </div>
  )
}

export function Dashboard() {
  const session = useSession()
  if (session.error) {
    return <Failure error={session.error} retry={() => void session.refetch()} />
  }
  if (!session.data) {
    return <Loader />
  }
  return session.data.owner ? <Studio session={session.data} /> : <SignIn session={session.data} />
}
