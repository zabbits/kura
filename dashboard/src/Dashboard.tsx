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
  startOidc,
  useEvents,
  useJobs,
  useSession,
  useSettings,
  useSummary,
} from './api'
import { hasDraft, leaveDraft, useDraftPrompt, useUnloadWarning } from './draft'
import { bytes, errorText, t } from './i18n'
import type { IconName } from './icons'
import { Library } from './Library'
import type { Panel } from './Settings'
import { SettingsPanel } from './Settings'
import { TagManager } from './Tags'
import type { Page, Session } from './types'
import type { Question } from './ui'
import { Brand, Button, Confirmation, Failure, Field, Language, Loader, SymbolIcon, Tool } from './ui'
import type { UploadDraft } from './Upload'
import { Uploads } from './Upload'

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
        <Language />
      </div>
      <div className="login-main">
        <Brand />
        <form className="login-form" aria-label={t(setup ? 'login.start' : 'login.submit')} onSubmit={submit}>
          {setup && (
            <div className="login-title">
              <h1>{t('login.start')}</h1>
              <p>{t('login.intro')}</p>
            </div>
          )}
          {error && (
            <div role="alert" className="error-text">
              {error}
            </div>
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
          </Button>
          {!setup && oidc && password && (
            <>
              <div className="login-divider">{t('login.or')}</div>
              <Button busy={busy === 'oidc'} disabled={!!busy} onClick={() => void authenticate('oidc')}>
                {oidcLabel}
              </Button>
            </>
          )}
          {setup && oidc && passwordLogin && (
            <Button kind="quiet" disabled={!!busy} onClick={() => setCreateWithPassword(!createWithPassword)}>
              {password ? oidcLabel : t('login.passwordCreate')}
            </Button>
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
  tags: 'tag',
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

function historyPosition(fallback: number): number {
  const { history } = window
  if (!Number.isInteger(history.state?.kuraPosition)) {
    history.replaceState({ ...history.state, kuraPosition: fallback }, '')
  }
  return history.state.kuraPosition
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
  const [upload, setUpload] = useState<UploadDraft>()
  const [question, setQuestion] = useState<Question>()
  const prompt = useDraftPrompt()
  const [dragging, setDragging] = useState(false)
  const [filter, setFilter] = useState<string>(window.history.state?.kuraTag || '')
  const { data: settings, error: settingsError, refetch: retrySettings } = useSettings()
  const { data: summary, error: summaryError, refetch: retrySummary } = useSummary()
  const { data: jobs } = useJobs()
  const queue = jobs?.filter(active) ?? []
  const importing = queue.some(job => job.state === 'running' && job.kind === 'process')
  const failed = jobs?.filter(j => j.state === 'failed').length || 0
  const online = useEvents()
  useUnloadWarning()
  const library = page === 'visible' || page === 'removed' || page === 'missing'
  useEffect(() => {
    let position = historyPosition(0)
    function onChange() {
      const next = here()
      const target = historyPosition(position + 1)
      const delta = target - position
      if (next !== route && hasDraft() && delta !== 0) {
        // Back/forward already moved the browser. Restore the current entry
        // while asking so cancelling doesn't overwrite the destination.
        window.history.go(-delta)
        leaveDraft(() => window.history.go(delta))
        return
      }
      position = target
      setRoute(next)
      setFilter(window.history.state?.kuraTag || '')
      setOpen(false)
    }
    window.addEventListener('hashchange', onChange)
    return () => window.removeEventListener('hashchange', onChange)
  }, [route])
  useEffect(() => {
    if (upload || question || prompt) {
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
        setUpload({ files: Array.from(e.dataTransfer.files) })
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
  }, [upload, question, prompt])
  function navigate(next: Route, tag = '') {
    if (next === route && filter === tag) {
      setOpen(false)
      return
    }
    leaveDraft(() => {
      setFilter(tag)
      if (next !== route) {
        window.history.pushState({ kuraPosition: historyPosition(0) + 1, kuraTag: tag }, '', `#${next}`)
        setRoute(next)
      }
      else {
        window.history.replaceState({ ...window.history.state, kuraTag: tag }, '')
      }
      setOpen(false)
    })
  }
  const showUpload = () => setUpload({ files: [] })
  function link(item: Page) {
    const count = item === 'jobs' ? queue.length || failed : item === 'settings' || item === 'tags' ? null : summary?.[item]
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
  if (!settings && settingsError) {
    return <Failure error={settingsError} retry={() => void retrySettings()} />
  }
  if (!summary && summaryError) {
    return <Failure error={summaryError} retry={() => void retrySummary()} />
  }
  if (!settings || !summary) {
    return <Loader />
  }
  const local = settings.storage.driver === 'local'
  const storageName = local ? t('storage.local') : settings.storage.bucket
  const total = t(summary.visible === 1 ? 'grid.totalOne' : 'grid.total', summary.visible)
  const usage = importing ? t('grid.updating') : bytes(summary.size)
  const storageLabel = importing ? `${storageName} · ${usage}` : `${storageName} · ${usage} · ${total}`
  const sidebar = (
    <aside className="sidebar">
      <div className="side-top">
        <a
          className="brand-link"
          href="/"
          target="_blank"
          rel="noreferrer"
          aria-label={t('nav.gallery')}
          title={t('nav.gallery')}
        >
          <Brand />
        </a>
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
        {link('tags')}
        {link('comments')}
        {link('jobs')}
        {link('settings')}
        {summary.tags.length > 0 && (
          <>
            <div className="sidebar-label">{t('nav.quickTags')}</div>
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
        <div className="side-links">
          <Button
            className="storage-link"
            kind="quiet"
            icon={local ? 'storage' : 'cloud'}
            title={storageLabel}
            aria-label={`${t('nav.storage')} · ${storageLabel}`}
            onClick={() => navigate('settings/storage')}
          >
            <span>{usage}</span>
          </Button>
          <Language />
          <Tool
            label={t('nav.signOut')}
            icon="exit"
            className="sign-out"
            onClick={() => leaveDraft(() => {
              void api('/api/auth/sign-out', 'POST').then(requireAuth).catch(report)
            })}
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
          {(library || page === 'jobs') && (
            <div className="top-actions">
              <Button icon="upload" kind="primary" onClick={showUpload}>
                {t('grid.upload')}
              </Button>
            </div>
          )}
        </header>
        {library && (
          <Library
            key={`${page}:${filter}`}
            summary={summary}
            mobile={mobile}
            status={page}
            tag={filter}
            clearTag={() => navigate(page)}
            ask={setQuestion}
          />
        )}
        {page === 'tags' && <TagManager ask={setQuestion} show={navigate} />}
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
      {prompt && (
        <Confirmation
          question={{
            title: t(prompt.kind === 'discard' ? 'common.unsaved' : 'common.conflict'),
            body: t(prompt.kind === 'discard' ? 'common.discardHelp' : 'common.overwriteHelp'),
            action: t(prompt.kind === 'discard' ? 'common.discard' : 'common.overwrite'),
            cancel: t('common.keepEditing'),
            danger: true,
          }}
          close={prompt.respond}
        />
      )}
      <Uploads draft={upload} limit={session.maxBytes} source={settings.sourceId} select={setUpload} />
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
  if (!session.data && session.error) {
    return <Failure error={session.error} retry={() => void session.refetch()} />
  }
  if (!session.data) {
    return <Loader />
  }
  return session.data.owner ? <Studio session={session.data} /> : <SignIn session={session.data} />
}
