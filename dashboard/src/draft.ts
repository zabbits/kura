import { useEffect, useState } from 'react'
import { create } from 'zustand'

import { notify, report } from './api'
import { t } from './i18n'

// A photo editor or a single settings tab owns the active draft.
const useDraft = create(() => ({ changed: false, saving: false }))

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

// Keep untouched fields live as server events refresh the underlying query.
export function useEdits<T extends object>(source: T) {
  const [changes, setChanges] = useState<Partial<T>>({})
  const [original, setOriginal] = useState<Partial<T>>({})
  function edit<K extends keyof T>(key: K, value: T[K]) {
    const next = { ...changes }
    if (value === source[key]) {
      delete next[key]
    }
    else {
      if (!Object.hasOwn(changes, key)) {
        setOriginal({ ...original, [key]: source[key] })
      }
      next[key] = value
    }
    setChanges(next)
    markChanged(Object.keys(next).length > 0)
  }
  function merge(latest = source) {
    const keys = Object.keys(changes) as (keyof T)[]
    const conflict = keys.some(key => latest[key] !== original[key] && latest[key] !== changes[key])
    // eslint-disable-next-line no-alert -- Match the existing synchronous unsaved draft prompt.
    if (conflict && !window.confirm(t('common.overwrite'))) {
      return
    }
    return { ...latest, ...changes }
  }
  function reset() {
    setChanges({})
    setOriginal({})
    markChanged(false)
  }
  return { draft: { ...source, ...changes }, changed: Object.keys(changes).length > 0, edit, merge, reset }
}

export function canLeave() {
  if (useDraft.getState().saving) {
    notify(t('common.saving'))
    return false
  }
  if (!useDraft.getState().changed) {
    return true
  }
  // eslint-disable-next-line no-alert -- The hashchange handler needs a synchronous leave decision.
  if (!window.confirm(t('photo.unsaved'))) {
    return false
  }
  markChanged(false)
  return true
}

export function useUnloadWarning() {
  const changed = useDraft(s => s.changed || s.saving)
  useEffect(() => {
    if (!changed) {
      return
    }
    function warn(event: BeforeUnloadEvent) {
      event.preventDefault()
      event.returnValue = true
    }
    window.addEventListener('beforeunload', warn)
    return () => window.removeEventListener('beforeunload', warn)
  }, [changed])
}
