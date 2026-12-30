import type { FormEvent, ReactNode } from 'react'
import { useRef, useState } from 'react'

import { api, invalidate, notify, report, sendTask, startOidc, update } from './api'
import { leaveDraft, markChanged, useEdits, useSave } from './draft'
import { t } from './i18n'
import type { OidcSettings, Session, Settings, Site, StorageConfig } from './types'
import type { Question } from './ui'
import { Button, Field, SymbolIcon } from './ui'

type Ask = (q: Question) => void
export type Panel = 'gallery' | 'storage' | 'processing' | 'account'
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
  const { busy, save } = useSave()
  function send(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const form = event.currentTarget
    void save(() => submit(form))
  }
  return (
    <form className="preferences" onChangeCapture={() => markChanged()} onSubmit={send} aria-busy={busy}>
      <fieldset disabled={busy}>
        {children}
        <div className="submit-line">
          {actions}
          <Button type="submit" kind="primary" busy={busy}>
            {label}
          </Button>
        </div>
      </fieldset>
    </form>
  )
}
function Toggle({
  title,
  hint,
  checked,
  disabled,
  change,
}: {
  title: string
  hint?: string
  checked: boolean
  disabled?: boolean
  change: (checked: boolean) => void
}) {
  return (
    <label className="toggle-row">
      <span>
        {title}
        {hint && <small>{hint}</small>}
      </span>
      <input type="checkbox" role="switch" checked={checked} disabled={disabled} onChange={e => change(e.target.checked)} />
    </label>
  )
}

function siteFields(site: Site) {
  return {
    ...site,
    thumbSize: String(site.thumbSize),
    quality: String(site.quality),
    scanMinutes: site.scanMinutes ? String(site.scanMinutes) : null,
  }
}

function useSite(site: Site) {
  const { draft, edit, merge, reset } = useEdits(siteFields(site))
  async function save() {
    // Both panels share a full-object PUT. Include other tabs' latest changes.
    const latest = await api<Settings>('settings')
    const fields = await merge(siteFields(latest.site))
    if (!fields) {
      return
    }
    await api('settings', 'PUT', {
      ...fields,
      thumbSize: Number(fields.thumbSize),
      quality: Number(fields.quality),
      scanMinutes: Number(fields.scanMinutes ?? 0),
    })
    await update('settings')
    reset()
    notify(t('common.saved'))
  }
  return { draft, edit, save }
}

function Gallery({ site, github }: { site: Site, github: boolean }) {
  const { draft, edit, save } = useSite(site)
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
        edit(key, event.target.value),
    }
  }
  return (
    <Form submit={save}>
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
            onChange={e => edit('mapProjection', e.target.value as Site['mapProjection'])}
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
        change={comments => edit('comments', comments)}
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
              onChange={e => edit('regionAccent', e.target.value as Site['regionAccent'])}
            >
              <option value="system">{t('site.system')}</option>
              <option value="photo">{t('site.photo')}</option>
            </select>
          </Field>
          <Field label={t('site.regionLabels')}>
            <select
              value={draft.regionLabels}
              onChange={e => edit('regionLabels', e.target.value as Site['regionLabels'])}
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

function ProcessingField({ name, label, unit, min, max, value, change }: {
  name: 'size' | 'quality' | 'scan'
  label: string
  unit: string
  min: number
  max: number
  value: string
  change: (value: string) => void
}) {
  const bounded = Math.min(max, Math.max(min, Number(value)))
  const id = `process-${name}`
  const onChange = (event: React.ChangeEvent<HTMLInputElement>) => change(event.target.value)
  return (
    <div className="process-field">
      <label htmlFor={id}>{label}</label>
      {name !== 'scan' && (
        <input
          type="range"
          aria-label={label}
          aria-valuetext={`${bounded} ${unit}`}
          min={min}
          max={max}
          value={bounded}
          onChange={onChange}
          style={{ backgroundSize: `${(bounded - min) * 100 / (max - min)}% 4px, 100% 4px` }}
        />
      )}
      <div className="process-number">
        <input
          type="number"
          inputMode="numeric"
          required
          id={id}
          name={name}
          min={min}
          max={max}
          value={value}
          onChange={onChange}
          aria-describedby={`${id}-unit`}
        />
        <span id={`${id}-unit`}>{unit}</span>
      </div>
    </div>
  )
}

function Processing({ site, ask }: { site: Site, ask: Ask }) {
  const { draft, edit, save } = useSite(site)
  const lastIntervalRef = useRef('60')
  function toggleSync(enabled: boolean) {
    if (!enabled && draft.scanMinutes && Number(draft.scanMinutes) > 0) {
      lastIntervalRef.current = draft.scanMinutes
    }
    edit('scanMinutes', enabled ? lastIntervalRef.current : null)
  }
  function rebuild() {
    ask({
      title: t('process.rebuild'),
      body: t('grid.rebuildHelp'),
      action: t('grid.rebuild'),
      run: () => sendTask('photos/batch', { action: 'rebuild', ids: [] }),
    })
  }
  return (
    <Form
      submit={save}
      actions={(
        <Button className="reprocess" icon="refresh-2" onClick={rebuild}>
          {t('process.rebuildAction')}
        </Button>
      )}
    >
      <section className="processing">
        <h2>{t('process.thumbnails')}</h2>
        <p>{t('process.help')}</p>
        <ProcessingField
          name="size"
          label={t('process.size')}
          unit="px"
          min={320}
          max={2560}
          value={draft.thumbSize}
          change={value => edit('thumbSize', value)}
        />
        <ProcessingField
          name="quality"
          label={t('process.quality')}
          unit="%"
          min={40}
          max={100}
          value={draft.quality}
          change={value => edit('quality', value)}
        />
      </section>
      <section className="processing">
        <Toggle
          title={t('process.sync')}
          hint={t('process.syncHelp')}
          checked={draft.scanMinutes !== null}
          change={toggleSync}
        />
        {draft.scanMinutes !== null && (
          <ProcessingField
            name="scan"
            label={t('process.interval')}
            unit={t('process.minutes')}
            min={1}
            max={10080}
            value={draft.scanMinutes}
            change={value => edit('scanMinutes', value)}
          />
        )}
      </section>
    </Form>
  )
}

function PasswordForm({ initial, email }: { initial: boolean, email: string | null }) {
  return (
    <Form
      label={t(initial ? 'account.set' : 'account.change')}
      submit={async (form) => {
        await api('password', 'POST', Object.fromEntries(new FormData(form)))
        form.reset()
        markChanged(false)
        await invalidate('session')
        notify(t('common.saved'))
      }}
    >
      <input type="hidden" name="email" value={email || ''} autoComplete="username" />
      {!initial && (
        <Field label={t('account.current')}>
          <input type="password" required name="oldPassword" autoComplete="current-password" />
        </Field>
      )}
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

function OidcForm({ config, locked, close }: { config: OidcSettings, locked: boolean, close: () => void }) {
  const callbackRef = useRef<HTMLInputElement>(null)
  const [enabled, setEnabled] = useState(config.enabled || !config.issuer)
  const [issuer, setIssuer] = useState(config.issuer)
  const [clientId, setClientId] = useState(config.clientId)
  const [publicClient, setPublicClient] = useState(!!config.issuer && !config.hasSecret)
  const [secretEntered, setSecretEntered] = useState(false)
  const sameIssuer = issuer.trim() === config.issuer
  const sameClient = sameIssuer && clientId.trim() === config.clientId
  const keepSecret = config.hasSecret && sameClient
  const changingSecret = publicClient ? config.hasSecret : !config.hasSecret || secretEntered
  async function copyCallback() {
    try {
      await navigator.clipboard.writeText(config.callbackUrl)
      notify(t('oidc.copied'))
    }
    catch {
      callbackRef.current?.select()
      notify(t('oidc.copyManually'))
    }
  }
  async function save(form: HTMLFormElement) {
    const fields = new FormData(form)
    await api('settings/oidc', 'PUT', {
      enabled,
      name: fields.get('name'),
      issuer,
      clientId,
      publicClient,
      clientSecret: fields.get('clientSecret') || '',
    })
    markChanged(false)
    await Promise.all([invalidate('settings'), invalidate('session')])
    close()
    notify(t('common.saved'))
  }
  return (
    <Form
      submit={save}
      actions={<Button onClick={() => leaveDraft(close)}>{t('common.cancel')}</Button>}
    >
      <h2>{t('oidc.configure')}</h2>
      <Toggle
        title={t('oidc.enabled')}
        checked={enabled}
        disabled={locked}
        change={setEnabled}
        hint={locked ? t('error.password_required') : undefined}
      />
      {enabled && (!config.subject || !sameIssuer) && <p className="oidc-warning">{t('oidc.first')}</p>}
      <div className="field">
        <div className="oidc-callback">
          <Field label={t('oidc.callback')}>
            <input ref={callbackRef} readOnly value={config.callbackUrl} onFocus={e => e.currentTarget.select()} />
          </Field>
          <Button onClick={() => void copyCallback()}>{t('oidc.copy')}</Button>
        </div>
        <small>{t('oidc.callbackHelp')}</small>
      </div>
      <Field label={t('oidc.issuer')} hint={t('oidc.issuerHelp')}>
        <input
          name="issuer"
          type="url"
          required
          readOnly={locked}
          value={issuer}
          placeholder="https://id.example.com"
          onChange={e => setIssuer(e.target.value)}
        />
      </Field>
      <div className="pair">
        <Field label={t('oidc.name')}>
          <input name="name" required maxLength={64} defaultValue={config.name || 'OIDC'} placeholder="Pocket ID" />
        </Field>
        <Field label={t('oidc.clientId')}>
          <input name="clientId" required readOnly={locked} value={clientId} onChange={e => setClientId(e.target.value)} />
        </Field>
      </div>
      <Toggle
        title={t('oidc.publicClient')}
        checked={publicClient}
        disabled={locked}
        change={setPublicClient}
        hint={publicClient && config.hasSecret ? t('oidc.forgetSecret') : undefined}
      />
      {!publicClient && (
        <Field label={t('oidc.clientSecret')}>
          <input
            name="clientSecret"
            type="password"
            autoComplete="new-password"
            required={!keepSecret}
            disabled={locked}
            placeholder={keepSecret ? t('oidc.keepSecret') : undefined}
            onChange={e => setSecretEntered(!!e.target.value.trim())}
          />
        </Field>
      )}
      {config.enabled && (!enabled || !sameClient || changingSecret) && <p className="oidc-warning">{t('oidc.revoke')}</p>}
    </Form>
  )
}

function Account({ session, config, ask }: { session: Session, config: OidcSettings, ask: Ask }) {
  const { email, oidc, oidcSession, passwordLogin, passwordManaged, canSetPassword } = session
  const [editing, setEditing] = useState(false)
  const [busy, setBusy] = useState(false)
  if (editing) {
    return <OidcForm config={config} locked={!passwordLogin} close={() => setEditing(false)} />
  }
  async function signIn() {
    setBusy(true)
    try {
      await startOidc({ fromAccount: true })
    }
    catch (error) {
      report(error)
      setBusy(false)
    }
  }
  function change(enabled: boolean) {
    ask({
      title: t(enabled ? 'account.enable' : 'account.disable'),
      body: enabled ? t('account.enableHelp') : t('account.disableHelp').replace('{provider}', () => oidc || ''),
      action: t(enabled ? 'account.enable' : 'account.disable'),
      danger: !enabled,
      run: async () => {
        await api('password-login', 'POST', { enabled })
        markChanged(false)
        await invalidate('session')
        notify(t('common.saved'))
      },
    })
  }
  return (
    <>
      <div className="preferences">
        <h2>{email}</h2>
        {oidc && (
          <>
            <p className="help">{t(oidcSession ? 'account.via' : 'account.available').replace('{provider}', () => oidc)}</p>
            {canSetPassword
              ? <p className="help">{t('account.setHelp')}</p>
              : (
                  <Toggle
                    title={t('account.passwordLogin')}
                    hint={passwordManaged ? t('error.password_managed') : oidcSession ? undefined : t('error.oidc_required')}
                    checked={passwordLogin}
                    disabled={passwordManaged || !oidcSession}
                    change={change}
                  />
                )}
          </>
        )}
      </div>
      <section className="preferences oidc-settings">
        <div className="oidc-heading">
          <h2>{t('oidc.section')}</h2>
          {!config.managed && <Button onClick={() => leaveDraft(() => setEditing(true))}>{t('oidc.configure')}</Button>}
        </div>
        {config.issuer
          ? (
              <div className="help">
                <p>{config.issuer}</p>
                {config.subject && <p>{t('oidc.bound').replace('{subject}', () => config.subject!)}</p>}
                {!config.enabled && <p>{t('oidc.disabled')}</p>}
                {config.managed && <p>{t('error.oidc_managed')}</p>}
              </div>
            )
          : <p className="help">{t('oidc.intro')}</p>}
        {oidc && !config.subject && <p className="oidc-warning">{t('oidc.first')}</p>}
        {oidc && !oidcSession && (
          <div>
            <Button kind="primary" busy={busy} onClick={() => leaveDraft(() => void signIn())}>
              {config.subject ? t('login.oidc').replace('{provider}', () => oidc) : t('oidc.bind')}
            </Button>
          </div>
        )}
      </section>
      {(passwordLogin || canSetPassword) && <PasswordForm initial={canSetPassword} email={email} />}
    </>
  )
}

export function SettingsPanel({ settings, session, ask, panel, select }: {
  settings: Settings
  session: Session
  ask: Ask
  panel: Panel
  select: (panel: Panel) => void
}) {
  return (
    <div className="page-scroll">
      <div className="settings-body">
        <div className="panel-tabs">
          {(Object.keys(panels) as Panel[]).map(key => (
            <button
              key={key}
              aria-pressed={panel === key}
              onClick={() => select(key)}
              type="button"
            >
              {t(panels[key])}
            </button>
          ))}
        </div>
        {panel === 'gallery' && <Gallery site={settings.site} github={session.github} />}
        {panel === 'storage' && <Storage settings={settings} ask={ask} />}
        {panel === 'processing' && <Processing site={settings.site} ask={ask} />}
        {panel === 'account' && <Account session={session} config={settings.oidc} ask={ask} />}
      </div>
    </div>
  )
}
