import type { FormEvent, ReactNode } from 'react'
import { useState } from 'react'

import { api, notify, report, sendTask, update } from './api'
import { canLeave, markChanged } from './draft'
import { t } from './i18n'
import type { Session, Settings, Site, StorageConfig } from './types'
import type { Question } from './ui'
import { Button, Field, SymbolIcon } from './ui'

type Ask = (q: Question) => void
type Panel = 'gallery' | 'storage' | 'processing' | 'account'
const panels = {
  gallery: 'site.section',
  storage: 'nav.storage',
  processing: 'process.section',
  account: 'account.section',
} as const

function Form({
  children,
  submit,
  actions,
  label = t('common.save'),
}: {
  children: ReactNode
  submit: (form: HTMLFormElement) => Promise<void>
  actions?: ReactNode
  label?: string
}) {
  const [busy, setBusy] = useState(false)
  async function send(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    setBusy(true)
    try {
      await submit(event.currentTarget)
    }
    catch (e) {
      report(e)
    }
    finally {
      setBusy(false)
    }
  }
  return (
    <form className="preferences" onChange={() => markChanged()} onSubmit={send}>
      {children}
      <div className="submit-line">
        {actions}
        <Button type="submit" kind="primary" busy={busy}>
          {label}
        </Button>
      </div>
    </form>
  )
}
function Toggle({
  title,
  hint,
  checked,
  change,
}: {
  title: string
  hint?: string
  checked: boolean
  change: (checked: boolean) => void
}) {
  return (
    <label className="toggle-row">
      <span>
        {title}
        {hint && <small>{hint}</small>}
      </span>
      <input type="checkbox" role="switch" checked={checked} onChange={e => change(e.target.checked)} />
    </label>
  )
}

async function saveSite(site: Site) {
  await api('settings', 'PUT', site)
  update('settings')
  markChanged(false)
  notify(t('common.saved'))
}
function Gallery({ site, github }: { site: Site, github: boolean }) {
  const [draft, setDraft] = useState(site)
  function bind(
    key:
      | 'title'
      | 'author'
      | 'description'
      | 'avatar'
      | 'authorUrl'
      | 'github'
      | 'twitter'
      | 'accentColor'
      | 'mapStyle'
      | 'icp'
      | 'police',
  ) {
    return {
      value: draft[key],
      onChange: (event: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) =>
        setDraft({ ...draft, [key]: event.target.value }),
    }
  }
  return (
    <Form submit={() => saveSite(draft)}>
      <h2>{t('site.web')}</h2>
      <div className="pair">
        <Field label={t('site.name')}>
          <input required maxLength={100} {...bind('title')} />
        </Field>
        <Field label={t('site.author')}>
          <input required maxLength={65} {...bind('author')} />
        </Field>
      </div>
      <Field label={t('site.description')}>
        <textarea rows={3} maxLength={650} {...bind('description')} />
      </Field>
      <div className="pair">
        <Field label={t('site.avatar')}>
          <input type="url" placeholder="https://" {...bind('avatar')} />
        </Field>
        <Field label={t('site.authorUrl')}>
          <input type="url" placeholder="https://" {...bind('authorUrl')} />
        </Field>
      </div>
      <div className="pair">
        <Field label={t('site.accent')}>
          <div className="swatch">
            <input type="color" {...bind('accentColor')} />
            <span>{draft.accentColor.toUpperCase()}</span>
          </div>
        </Field>
        <Field label={t('site.projection')}>
          <select
            value={draft.mapProjection}
            onChange={e => setDraft({ ...draft, mapProjection: e.target.value as Site['mapProjection'] })}
          >
            <option value="mercator">{t('site.mercator')}</option>
            <option value="globe">{t('site.globe')}</option>
          </select>
        </Field>
      </div>
      <h2>{t('site.social')}</h2>
      <div className="pair">
        <Field label="GitHub">
          <input placeholder={t('site.handle')} {...bind('github')} />
        </Field>
        <Field label="X / Twitter">
          <input placeholder={t('site.handle')} {...bind('twitter')} />
        </Field>
      </div>
      <Toggle
        title={t('site.comments')}
        hint={t(github ? 'site.hasGithub' : 'site.noGithub')}
        checked={draft.comments}
        change={comments => setDraft({ ...draft, comments })}
      />
      <details className="advanced">
        <summary>{t('site.advanced')}</summary>
        <Field label={t('site.mapStyle')} hint={t('site.mapHint')}>
          <input type="url" {...bind('mapStyle')} />
        </Field>
        <div className="pair">
          <Field label={t('site.regionAccent')}>
            <select
              value={draft.regionAccent}
              onChange={e => setDraft({ ...draft, regionAccent: e.target.value as Site['regionAccent'] })}
            >
              <option value="system">{t('site.system')}</option>
              <option value="photo">{t('site.photo')}</option>
            </select>
          </Field>
          <Field label={t('site.regionLabels')}>
            <select
              value={draft.regionLabels}
              onChange={e => setDraft({ ...draft, regionLabels: e.target.value as Site['regionLabels'] })}
            >
              <option value="edge">{t('site.edge')}</option>
              <option value="floating">{t('site.floating')}</option>
            </select>
          </Field>
        </div>
        <div className="pair">
          <Field label={t('site.icp')}>
            <input maxLength={65} {...bind('icp')} />
          </Field>
          <Field label={t('site.police')}>
            <input maxLength={65} {...bind('police')} />
          </Field>
        </div>
      </details>
    </Form>
  )
}

function Storage({ settings, ask }: { settings: Settings, ask: Ask }) {
  const [draft, setDraft] = useState<StorageConfig>({
    ...settings.storage,
    region: settings.storage.region || 'us-east-1',
  })
  const [busy, setBusy] = useState(false)
  const newCredentials = (['driver', 'endpoint', 'accessKey', 'bucket', 'region', 'virtualHost'] as const).some(
    key => draft[key] !== settings.storage[key],
  )
  function bind(key: 'prefix' | 'endpoint' | 'region' | 'bucket' | 'accessKey' | 'secretKey') {
    return {
      value: draft[key],
      onChange: (e: React.ChangeEvent<HTMLInputElement>) => setDraft({ ...draft, [key]: e.target.value }),
    }
  }
  async function test() {
    setBusy(true)
    try {
      await api('storage/test', 'POST', draft)
      notify(t('storage.connected'))
    }
    catch (e) {
      report(e)
    }
    finally {
      setBusy(false)
    }
  }
  async function save() {
    await api('storage', 'PUT', draft)
    update()
    markChanged(false)
    notify(t('storage.saved'))
    setDraft({ ...draft, secretKey: '' })
  }
  return (
    <Form
      submit={async () => {
        if (
          draft.driver !== settings.storage.driver
          || draft.prefix !== settings.storage.prefix
          || draft.endpoint !== settings.storage.endpoint
          || draft.bucket !== settings.storage.bucket
        ) {
          ask({ title: t('storage.switch'), body: t('storage.help'), action: t('common.save'), run: save })
        }
        else {
          await save()
        }
      }}
      actions={(
        <Button busy={busy} onClick={test}>
          {t('storage.test')}
        </Button>
      )}
    >
      <h2>{t('storage.provider')}</h2>
      <div className="providers">
        {(['local', 's3'] as const).map(driver => (
          <button
            key={driver}
            type="button"
            aria-pressed={draft.driver === driver}
            onClick={() => {
              if (driver === draft.driver) {
                return
              }
              markChanged()
              setDraft({ ...draft, driver, prefix: driver === settings.storage.driver ? settings.storage.prefix : '' })
            }}
          >
            <SymbolIcon name={driver === 'local' ? 'folder-open' : 'cloud'} size={21} />
            {t(driver === 'local' ? 'storage.local' : 'storage.s3')}
            {driver === draft.driver && <SymbolIcon name="check-circle" size={17} />}
          </button>
        ))}
      </div>
      <p className="help">{t('storage.help')}</p>
      {draft.driver === 'local' ? (
        <Field label={t('storage.root')}>
          <input value={settings.localRoot} readOnly />
        </Field>
      ) : (
        <>
          <Field label={t('storage.endpoint')}>
            <input type="url" placeholder="https://s3.example.com" {...bind('endpoint')} />
          </Field>
          <div className="pair">
            <Field label={t('storage.bucket')}>
              <input required {...bind('bucket')} />
            </Field>
            <Field label={t('storage.region')}>
              <input required {...bind('region')} />
            </Field>
          </div>
          <Field label={t('storage.access')}>
            <input required autoComplete="off" {...bind('accessKey')} />
          </Field>
          <Field label={t('storage.secret')} hint={t('storage.keyHelp')}>
            <input
              type="password"
              required={newCredentials}
              autoComplete="new-password"
              placeholder={newCredentials ? '' : t('storage.blank')}
              {...bind('secretKey')}
            />
          </Field>
          <Toggle
            title={t('storage.virtual')}
            hint={t('storage.virtualHelp')}
            checked={draft.virtualHost}
            change={virtualHost => setDraft({ ...draft, virtualHost })}
          />
        </>
      )}
      <Field label={t('storage.prefix')}>
        <input placeholder={t('storage.empty')} {...bind('prefix')} />
      </Field>
    </Form>
  )
}

function Processing({ site, ask }: { site: Site, ask: Ask }) {
  return (
    <>
      <Form
        submit={async (form) => {
          const data = new FormData(form)
          await saveSite({
            ...site,
            thumbSize: Number(data.get('size')),
            quality: Number(data.get('quality')),
            scanMinutes: Number(data.get('scan')),
          })
        }}
      >
        <h2>{t('process.section')}</h2>
        <div className="pair">
          <Field label={t('process.size')}>
            <input type="number" required min={320} max={2560} name="size" defaultValue={site.thumbSize} />
          </Field>
          <Field label={t('process.quality')}>
            <input type="number" required min={40} max={100} name="quality" defaultValue={site.quality} />
          </Field>
        </div>
        <p className="help">{t('process.help')}</p>
        <Field label={t('process.interval')} hint={t('process.manual')}>
          <input type="number" min={0} max={10080} required name="scan" defaultValue={site.scanMinutes} />
        </Field>
      </Form>
      <Button
        icon="refresh-2"
        onClick={() =>
          ask({
            title: t('process.rebuild'),
            body: t('grid.rebuildHelp'),
            action: t('grid.rebuild'),
            run: () => sendTask('photos/batch', { action: 'rebuild', ids: [] }),
          })}
      >
        {t('process.rebuild')}
      </Button>
    </>
  )
}

function Account({ session }: { session: Session }) {
  return (
    <Form
      label={t('account.change')}
      submit={async (form) => {
        const data = new FormData(form)
        await api('password', 'POST', { oldPassword: data.get('oldPassword'), password: data.get('password') })
        form.reset()
        markChanged(false)
        notify(t('common.saved'))
      }}
    >
      <h2>{session.email}</h2>
      <input type="hidden" name="email" value={session.email || ''} autoComplete="username" />
      <Field label={t('account.current')}>
        <input type="password" required name="oldPassword" autoComplete="current-password" />
      </Field>
      <Field label={t('account.new')} hint={t('account.help')}>
        <input
          type="password"
          required
          name="password"
          minLength={10}
          autoComplete="new-password"
          placeholder={t('login.passwordHint')}
        />
      </Field>
    </Form>
  )
}

export function SettingsPanel({ settings, session, ask }: { settings: Settings, session: Session, ask: Ask }) {
  const [panel, setPanel] = useState<Panel>('gallery')
  return (
    <div className="page-scroll">
      <div className="settings-body">
        <div className="panel-tabs">
          {(Object.keys(panels) as Panel[]).map(key => (
            <button
              key={key}
              aria-pressed={panel === key}
              onClick={() => {
                if (key !== panel && canLeave()) {
                  setPanel(key)
                }
              }}
              type="button"
            >
              {t(panels[key])}
            </button>
          ))}
        </div>
        {panel === 'gallery' && <Gallery site={settings.site} github={session.github} />}
        {panel === 'storage' && <Storage settings={settings} ask={ask} />}
        {panel === 'processing' && <Processing site={settings.site} ask={ask} />}
        {panel === 'account' && <Account session={session} />}
      </div>
    </div>
  )
}
