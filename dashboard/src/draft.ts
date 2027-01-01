import { useEffect, useState } from 'react'
import { create } from 'zustand'

import { notify, report } from './api'
import { t } from './i18n'

type DraftPrompt = {
  kind: 'discard' | 'overwrite'
  respond: (accepted: boolean) => void
}

// A photo editor or a single settings tab owns the active draft.
const useDraft = create<{ changed: boolean, saving: boolean, prompt?: DraftPrompt }>(() => ({
  changed: false,
  saving: false,
}))

export function useDraftPrompt() {
  return useDraft(s => s.prompt)
}

function confirmDraft(kind: DraftPrompt['kind']) {
  return new Promise<boolean>((resolve) => {
    function respond(accepted: boolean) {
      useDraft.setState({ prompt: undefined })
      resolve(accepted)
    }
    useDraft.setState({ prompt: { kind, respond } })
  })
}

export function markChanged(changed = true) {
  useDraft.setState({ changed })
}

export function useSave() {
  const busy = useDraft(s => s.saving)
  async function save(submit: () => Promise<void>) {
    if (useDraft.getState().saving) {
      return
    }
    useDraft.setState({ saving: true })
    try {
      await submit()
    }
    catch (error) {
      report(error)
    }
    finally {
      useDraft.setState({ saving: false })
    }
  }
  return { busy, save }
}

function sameField(a: unknown, b: unknown) {
  return a === b || (Array.isArray(a) && Array.isArray(b)
    && a.length === b.length && a.every((item, i) => item === b[i]))
}

// Keep untouched fields live as server events refresh the underlying query.
export function useEdits<T extends object>(source: T) {
  const [changes, setChanges] = useState<Partial<T>>({})
  const [original, setOriginal] = useState<Partial<T>>({})
  function edit<K extends keyof T>(key: K, value: T[K]) {
    const fields: Partial<T> = {}
    fields[key] = value
    patch(fields)
  }
  function patch(fields: Partial<T>) {
    const next = { ...changes }
    const before = { ...original }
    for (const key of Object.keys(fields) as (keyof T)[]) {
      if (sameField(fields[key], source[key])) {
        delete next[key]
        delete before[key]
      }
      else {
        if (!Object.hasOwn(changes, key)) before[key] = source[key]
        next[key] = fields[key]
      }
    }
    setOriginal(before)
    setChanges(next)
    markChanged(Object.keys(next).length > 0)
  }
  async function merge(latest = source) {
    const keys = Object.keys(changes) as (keyof T)[]
    const conflict = keys.some(key => !sameField(latest[key], original[key]) && !sameField(latest[key], changes[key]))
    if (conflict && !await confirmDraft('overwrite')) {
      return
    }
    return { ...latest, ...changes }
  }
  function reset() {
    setChanges({})
    setOriginal({})
    markChanged(false)
  }
  return { draft: { ...source, ...changes }, changed: Object.keys(changes).length > 0, edit, patch, merge, reset }
}

export function hasDraft() {
  const { changed, saving } = useDraft.getState()
  return changed || saving
}

// Unedited forms and controlled inputs must still update synchronously.
export function leaveDraft(proceed: () => void) {
  const { changed, saving, prompt } = useDraft.getState()
  if (prompt) {
    return
  }
  if (saving) {
    notify(t('common.saving'))
    return
  }
  if (!changed) {
    proceed()
    return
  }
  void confirmDraft('discard').then((accepted) => {
    if (accepted) {
      markChanged(false)
      proceed()
    }
  })
}

export function useUnloadWarning() {
  const changed = useDraft(s => s.changed || s.saving)
  useEffect(() => {
    if (!changed) {
      return
    }
    function warn(event: BeforeUnloadEvent) {
      if (hasDraft()) {
        event.preventDefault()
        event.returnValue = true
      }
    }
    window.addEventListener('beforeunload', warn)
    return () => window.removeEventListener('beforeunload', warn)
  }, [changed])
}
