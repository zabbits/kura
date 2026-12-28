import { useEffect } from 'react'
import { create } from 'zustand'

import { t } from './i18n'

// A photo editor or a single settings tab owns the active draft.
const useDraft = create<{ changed: boolean }>(() => ({ changed: false }))

export function markChanged(changed = true) {
  useDraft.setState({ changed })
}

export function canLeave() {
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
  const changed = useDraft(s => s.changed)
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
