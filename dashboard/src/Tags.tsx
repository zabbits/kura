import type { FormEvent } from 'react'
import { useId, useLayoutEffect, useRef, useState } from 'react'

import { api, notify, update, useTags } from './api'
import { t } from './i18n'
import type { LibraryStatus, Tag } from './types'
import type { Question } from './ui'
import { Button, Empty, Failure, Field, Loader, Modal, SymbolIcon, Tool } from './ui'

export type TagSelection = { tags: string[], tagInput: string }

// Include the last name even if the form was submitted without pressing Enter.
export function selectedTags({ tags, tagInput }: TagSelection) {
  const name = tagInput.trim()
  return name && !tags.includes(name) ? [...tags, name] : tags
}

type TagFieldProps = {
  value: TagSelection
  change: (value: TagSelection) => void
  disabled?: boolean
}

export function TagField({ value, change, disabled }: TagFieldProps) {
  const { data = [] } = useTags()
  const id = useId()
  const input = useRef<HTMLInputElement>(null)
  const chips = useRef<HTMLUListElement>(null)
  const { tags, tagInput } = value
  const selected = new Set(tags)
  useLayoutEffect(() => {
    if (chips.current && document.activeElement === input.current) {
      chips.current.scrollTop = chips.current.scrollHeight
    }
  }, [tags.length])
  function add() {
    change({ tags: selectedTags(value), tagInput: '' })
    input.current?.focus()
  }
  function remove(name: string) {
    change({ tags: tags.filter(tag => tag !== name), tagInput })
  }
  return (
    <div className="field tag-field">
      <label htmlFor={id}>{t('photo.tags')}</label>
      {tags.length > 0 && (
        <ul className="tag-chips" ref={chips}>
          {tags.map(name => (
            <li key={name}>
              <bdi>{name}</bdi>
              <Tool
                icon="close"
                label={t('tags.remove').replace('{name}', () => name)}
                disabled={disabled}
                onClick={() => remove(name)}
              />
            </li>
          ))}
        </ul>
      )}
      <div className="tag-entry">
        <input
          id={id}
          ref={input}
          name="tags"
          list={id + '-options'}
          autoComplete="off"
          disabled={disabled}
          placeholder={t('photo.tagsHint')}
          value={tagInput}
          onChange={e => change({ tags, tagInput: e.target.value })}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing) return
            if (e.key === 'Enter') {
              e.preventDefault()
              if (tagInput.trim()) add()
            }
            else if (e.key === 'Backspace' && !e.repeat && !tagInput && tags.length) {
              remove(tags[tags.length - 1])
            }
          }}
        />
        <Tool icon="add" label={t('tags.add')} disabled={disabled || !tagInput.trim()} onClick={add} />
      </div>
      <datalist id={id + '-options'}>
        {data.filter(tag => !selected.has(tag.name)).map(tag => (
          <option key={tag.id} value={tag.name} />
        ))}
      </datalist>
    </div>
  )
}

type Dialog = { action: 'create', tag?: never } | { action: 'rename' | 'merge', tag: Tag }

function TagDialog({ dialog, choices, close }: { dialog: Dialog, choices: Tag[], close: () => void }) {
  const { action, tag } = dialog
  const [busy, setBusy] = useState(false)
  const [name, setName] = useState(tag?.name ?? '')
  const [target, setTarget] = useState('')
  const [error, setError] = useState('')
  const merging = action === 'merge'
  const title = t(`tags.${action}`)
  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    setBusy(true)
    setError('')
    try {
      if (merging) {
        await api(`tags/${tag.id}/merge`, 'POST', { targetId: Number(target) })
      }
      else {
        await api(tag ? `tags/${tag.id}` : 'tags', tag ? 'PATCH' : 'POST', { name: name.trim() })
      }
      await update('library')
      notify(t('common.saved'))
      close()
    }
    catch (e) {
      setError((e as Error).message)
      setBusy(false)
    }
  }
  return (
    <Modal title={title} close={close} locked={busy} variant="tag-dialog">
      <form onSubmit={save}>
        {merging ? (
          <>
            <p>{t('tags.mergeHelp', tag.count).replace('{name}', () => tag.name)}</p>
            <Field label={t('tags.target')}>
              <select required disabled={busy} value={target} onChange={e => setTarget(e.target.value)}>
                <option value="" disabled>{t('tags.choose')}</option>
                {choices.filter(t => t.id !== tag.id).map(t => <option key={t.id} value={t.id}>{t.name}</option>)}
              </select>
            </Field>
          </>
        ) : (
          <Field label={t('tags.name')}>
            <input required disabled={busy} value={name} maxLength={255} onChange={e => setName(e.target.value)} />
          </Field>
        )}
        {error && <p role="alert" className="error-text">{error}</p>}
        <div className="modal-actions">
          <Button kind="quiet" onClick={close} disabled={busy}>{t('common.cancel')}</Button>
          <Button
            type="submit"
            kind="primary"
            busy={busy}
            disabled={merging ? !target : !name.trim() || name.trim() === tag?.name}
          >
            {action === 'rename' ? t('common.save') : title}
          </Button>
        </div>
      </form>
    </Modal>
  )
}

type Props = {
  ask: (question: Question) => void
  show: (page: LibraryStatus, tag: string) => void
}

const sections = ['visible', 'removed', 'missing'] as const

export function TagManager({ ask, show }: Props) {
  const { data, error, refetch } = useTags()
  const [query, setQuery] = useState('')
  const [dialog, setDialog] = useState<Dialog>()
  if (error) return <Failure error={error} retry={() => void refetch()} />
  if (!data) return <Loader />
  const search = query.trim().toLocaleLowerCase()
  const list = data.filter(t => t.name.toLocaleLowerCase().includes(search))
  function discard(tag: Tag) {
    ask({
      title: t('tags.deleteAsk').replace('{name}', () => tag.name),
      body: t('tags.deleteHelp', tag.count),
      action: t('tags.delete'),
      danger: true,
      run: async () => {
        await api(`tags/${tag.id}`, 'DELETE')
        await update('library')
        notify(t('common.saved'))
      },
    })
  }
  return (
    <div className="page-scroll">
      <section className="list-page tag-page">
        <div className="tag-tools">
          <div className="search">
            <SymbolIcon name="search" size={17} />
            <input
              type="search"
              placeholder={t('tags.search')}
              aria-label={t('tags.search')}
              value={query}
              onChange={e => setQuery(e.target.value)}
            />
          </div>
          <Button kind="primary" icon="add" onClick={() => setDialog({ action: 'create' })}>
            {t('tags.create')}
          </Button>
        </div>
        {!list.length ? (
          <Empty icon="tag" title={t(search ? 'tags.none' : 'tags.empty')} hint={search ? undefined : t('tags.hint')} />
        ) : (
          <ul className="tag-list">
            {list.map(tag => {
              const pages = sections.filter(s => tag[s] > 0)
              return (
                <li key={tag.id}>
                  <div className="list-icon"><SymbolIcon name="tag" size={20} /></div>
                  <div className="tag-info">
                    <strong><bdi>{tag.name}</bdi></strong>
                    <div>
                      {!tag.count && <small>{t('tags.unused')}</small>}
                      {pages.map(page => (
                        <button type="button" key={page} onClick={() => show(page, tag.name)}>
                          {t(page === 'visible' ? 'tags.visible' : `nav.${page}`)} · {tag[page].toLocaleString()}
                        </button>
                      ))}
                    </div>
                  </div>
                  <div className="line">
                    <Tool label={t('tags.rename')} icon="edit" onClick={() => setDialog({ action: 'rename', tag })} />
                    <Tool
                      label={t('tags.merge')}
                      icon="git-merge"
                      disabled={data.length < 2}
                      onClick={() => setDialog({ action: 'merge', tag })}
                    />
                    <Tool label={t('tags.delete')} icon="delete-2" onClick={() => discard(tag)} />
                  </div>
                </li>
              )
            })}
          </ul>
        )}
        {dialog && <TagDialog dialog={dialog} choices={data} close={() => setDialog(undefined)} />}
      </section>
    </div>
  )
}
