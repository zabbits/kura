import { QueryClient, useQuery } from '@tanstack/react-query'
import { useEffect, useState } from 'react'
import { create } from 'zustand'

import { errorText, t } from './i18n'
import type { Job, Session, Settings, Summary } from './types'

export const client = new QueryClient({ defaultOptions: { queries: { staleTime: 30000, retry: 1 } } })
export function invalidate(key: string) {
  // A background refetch would briefly render thumbnails or comments from
  // the previous library when navigating back from Storage.
  if (key === 'photos' || key === 'comments') {
    client.removeQueries({ queryKey: [key], type: 'inactive' })
  }
  return client.invalidateQueries({ queryKey: [key] })
}

type ToastState = { note?: { text: string, error: boolean, id: number } }
export const useNote = create<ToastState>(() => ({}))
let timer: number
export function notify(text: string, error = false) {
  window.clearTimeout(timer)
  useNote.setState({ note: { text, error, id: Date.now() } })
  timer = window.setTimeout(() => useNote.setState({ note: undefined }), error ? 6000 : 3200)
}

export function report(cause: unknown) {
  notify(cause instanceof Error ? cause.message : t('error.internal'), true)
}
export function requireAuth() {
  client.clear()
  window.location.reload()
}
export async function api<T = void>(path: string, method = 'GET', data?: unknown): Promise<T> {
  const endpoint = path.startsWith('/') ? path : `/api/admin/${path}`
  let response: Response
  try {
    response = await fetch(endpoint, {
      method,
      headers: data === undefined ? {} : { 'Content-Type': 'application/json' },
      body: data === undefined ? undefined : JSON.stringify(data),
    })
  }
  catch {
    throw new Error(t('error.network'))
  }
  if (response.status === 401 && !['login', 'setup', 'password'].includes(path)) {
    requireAuth()
  }
  if (!response.ok) {
    const detail = await response.json().catch(() => null)
    throw new Error(errorText(detail?.error || 'internal'))
  }
  return response.status === 204 ? (undefined as T) : ((await response.json()) as T)
}
export function useSession() {
  return useQuery({ queryKey: ['session'], queryFn: () => api<Session>('session') })
}
export function useSettings() {
  return useQuery({ queryKey: ['settings'], queryFn: () => api<Settings>('settings') })
}
export function useSummary() {
  return useQuery({ queryKey: ['summary'], queryFn: () => api<Summary>('summary') })
}
export function useJobs() {
  return useQuery({
    queryKey: ['jobs'],
    queryFn: () => api<Job[]>('jobs'),
    refetchInterval: q => (q.state.data?.some(active) ? 3000 : 60000),
  })
}
export function active(job: Job) {
  return job.state === 'running' || job.state === 'queued'
}

export function update(domain = 'all') {
  if (['library', 'settings', 'all'].includes(domain)) {
    void invalidate('photos')
  }
  if (['library', 'comments', 'all'].includes(domain)) {
    void invalidate('summary')
  }
  if (['library', 'comments', 'all'].includes(domain)) {
    void invalidate('comments')
  }
  if (['settings', 'all'].includes(domain)) {
    void invalidate('settings')
  }
  if (['jobs', 'all'].includes(domain)) {
    void invalidate('jobs')
  }
}
export function useEvents() {
  const [online, setOnline] = useState(true)
  useEffect(() => {
    const stream = new EventSource('/api/admin/events')
    stream.onopen = () => {
      setOnline(true)
      update()
    }
    stream.onmessage = event => update(event.data)
    stream.onerror = () => {
      setOnline(false)
      void invalidate('session')
    }
    return () => stream.close()
  }, [])
  return online
}
export async function sendTask(path: string, data?: unknown) {
  await api(path, 'POST', data)
  notify(t('jobs.sent'))
  update('jobs')
}
