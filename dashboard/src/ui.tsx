import type { IconifyIcon } from '@iconify/react'
import { Icon } from '@iconify/react'
import * as Dialog from '@radix-ui/react-dialog'
import type { ButtonHTMLAttributes, PropsWithChildren, ReactNode } from 'react'
import { useState } from 'react'

import { report, useNote } from './api'
import { leaveDraft } from './draft'
import { switchLocale, t } from './i18n'
import type { IconName } from './icons'

declare const __KURA_ICONS__: Record<IconName, IconifyIcon>

export function SymbolIcon({ name, size = 18 }: { name: IconName, size?: number }) {
  return (
    <Icon
      aria-hidden
      icon={__KURA_ICONS__[name]}
      width={size}
      height={size}
      className={name === 'loading' ? 'spin' : ''}
    />
  )
}
export const Brand = () => (
  <img className="brand" src="/platform/kura-signature.svg" width="480" height="188" alt="Kura" />
)
export const Language = () => (
  <Tool icon="translate" label={t('nav.language')} onClick={() => leaveDraft(switchLocale)} />
)

type ButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & {
  icon?: IconName
  kind?: 'primary' | 'quiet' | 'danger' | 'normal'
  busy?: boolean
}
export function Button({
  kind = 'normal',
  icon,
  busy,
  children,
  type = 'button',
  disabled,
  className = '',
  ...props
}: ButtonProps) {
  return (
    <button
      type={type}
      className={['button', kind, className, children ? '' : 'square'].join(' ')}
      disabled={busy || disabled}
      {...props}
    >
      {(busy || icon) && <SymbolIcon name={busy ? 'loading' : icon!} />}
      {children}
    </button>
  )
}
export function Tool({ icon, label, ...props }: ButtonProps & { label: string, icon: IconName }) {
  return <Button icon={icon} kind="quiet" aria-label={label} title={label} {...props} />
}

export function Loader() {
  return (
    <div role="status" aria-label={t('common.loading')} className="loader">
      <SymbolIcon name="loading" size={26} />
    </div>
  )
}
export function Notice() {
  const note = useNote(s => s.note)
  if (!note) {
    return null
  }
  return (
    <div role={note.error ? 'alert' : 'status'} key={note.id} className={`notice ${note.error ? 'is-error' : ''}`}>
      <SymbolIcon name={note.error ? 'alert' : 'check-circle'} />
      {note.text}
    </div>
  )
}
export function Failure({ error, retry }: { error: Error, retry?: () => void }) {
  return (
    <div className="failure" role="alert">
      <SymbolIcon name="alert" />
      <p>{error.message}</p>
      {retry && <Button onClick={retry}>{t('common.retry')}</Button>}
    </div>
  )
}

export function Modal({
  title,
  children,
  close,
  variant = '',
  locked = false,
}: {
  title: string
  children: ReactNode
  close: () => void
  variant?: string
  locked?: boolean
}) {
  // These controlled dialogs are mounted by their caller without a Dialog.Trigger.
  const [trigger] = useState(() => document.activeElement)
  return (
    <Dialog.Root
      open
      onOpenChange={(open) => {
        if (!open && !locked) {
          close()
        }
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="scrim" />
        <Dialog.Content
          aria-describedby={undefined}
          className={`modal ${variant}`}
          onCloseAutoFocus={(event) => {
            if (trigger instanceof HTMLElement && trigger.isConnected) {
              event.preventDefault()
              trigger.focus({ preventScroll: true })
            }
          }}
        >
          <div className="modal-heading">
            <Dialog.Title>{title}</Dialog.Title>
            <Tool label={t('common.close')} icon="close" onClick={close} disabled={locked} />
          </div>
          {children}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  )
}
type Prompt = { title: string, body: string, action: string, danger?: boolean, cancel?: string }
export type Question = Prompt & { run: () => Promise<void> }
export function Confirmation({ question, close }: { question: Prompt | Question, close: (accepted: boolean) => void }) {
  const [busy, setBusy] = useState(false)
  const cancel = () => close(false)
  return (
    <Modal close={cancel} title={question.title} locked={busy} variant="confirmation">
      <Dialog.Description>{question.body}</Dialog.Description>
      <div className="modal-actions">
        <Button kind="quiet" onClick={cancel} disabled={busy} autoFocus>
          {question.cancel ?? t('common.cancel')}
        </Button>
        <Button
          kind={question.danger ? 'danger' : 'primary'}
          busy={busy}
          onClick={async () => {
            if (!('run' in question)) {
              close(true)
              return
            }
            setBusy(true)
            try {
              await question.run()
              close(true)
            }
            catch (e) {
              report(e)
            }
            finally {
              setBusy(false)
            }
          }}
        >
          {question.action}
        </Button>
      </div>
    </Modal>
  )
}
export function Field({
  label,
  hint,
  children,
  className = '',
}: PropsWithChildren<{ label: string, hint?: string, className?: string }>) {
  return (
    <label className={`field ${className}`}>
      <span>{label}</span>
      {children}
      {hint && <small>{hint}</small>}
    </label>
  )
}
export function Empty({
  icon,
  title,
  hint,
  children,
}: PropsWithChildren<{ icon: IconName, title: string, hint?: string }>) {
  return (
    <div className="empty">
      <div className="empty-icon">
        <SymbolIcon name={icon} size={32} />
      </div>
      <h2>{title}</h2>
      {hint && <p>{hint}</p>}
      {' '}
      {children}
    </div>
  )
}
