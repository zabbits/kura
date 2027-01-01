import { QueryClient, useQuery } from '@tanstack/react-query'
import { useEffect, useState } from 'react'
import { create } from 'zustand'

import { errorText, t } from './i18n'
import type { Job, Session, Settings, Summary, Tag } from './types'

export const client = new QueryClient({ defaultOptions: { queries: { staleTime: 30000, retry: 1 } } })
export function invalidate(key: string) {
  // A background refetch would briefly render thumbnails or comments from
  // the previous library when navigating back from Storage.
  if (key === 'photos' || key === 'comments' || key === 'tags') {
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
export class ApiError extends Error {
  readonly status: number
  constructor(status: number, message: string) {
    super(message)
    this.status = status
  }
}
export async function api<T = void>(path: string, method = 'GET', data?: unknown, signal?: AbortSignal): Promise<T> {
  const endpoint = path.startsWith('/') ? path : `/api/admin/${path}`
  let response: Response
  try {
    response = await fetch(endpoint, {
      method,
      signal,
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
    throw new ApiError(response.status, errorText(detail?.error || 'internal'))
  }
  return response.status === 204 ? (undefined as T) : ((await response.json()) as T)
}
export async function startOidc(options: { setup?: Record<string, FormDataEntryValue>, fromAccount?: boolean }) {
  const { url } = await api<{ url: string }>('oidc', 'POST', options)
  window.location.assign(url)
}
// A failed refresh must leave the dashboard (including its upload queue)
// mounted. Retry even if the server recovers without a new event.
function useDashboardData<T>(path: string) {
  const query = useQuery({
    queryKey: [path],
    queryFn: () => api<T>(path),
    refetchOnReconnect: 'always',
    refetchInterval: q => q.state.status === 'error' && q.state.data !== undefined ? 10000 : false,
  })
  useEffect(() => {
    if (query.isRefetchError) notify(t('common.refreshFailed'), true)
  }, [query.isRefetchError])
  return query
}
export function useSession() {
  return useDashboardData<Session>('session')
}
export function useSettings() {
  return useDashboardData<Settings>('settings')
}
export function useSummary() {
  return useDashboardData<Summary>('summary')
}
export function useTags() {
  return useQuery({ queryKey: ['tags'], queryFn: () => api<Tag[]>('tags') })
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
  const keys = []
  if (domain === 'session') {
    keys.push('session')
  }
  if (['library', 'settings', 'all'].includes(domain)) {
    keys.push('photos')
  }
  if (['library', 'comments', 'all'].includes(domain)) {
    keys.push('summary', 'comments')
  }
  if (['library', 'tags', 'settings', 'all'].includes(domain)) {
    keys.push('tags')
  }
  if (['settings', 'oidc', 'all'].includes(domain)) {
    keys.push('settings')
  }
  if (['jobs', 'all'].includes(domain)) {
    keys.push('jobs', 'uploads', 'job-files')
  }
  return Promise.all(keys.map(invalidate))
}
export function useEvents() {
  const [online, setOnline] = useState(true)
  useEffect(() => {
    const stream = new EventSource('/api/admin/events')
    stream.onopen = () => {
      setOnline(true)
      update()
    }
    // Many photos can finish in the same frame. Refresh each affected
    // view once per interval, even during a continuous stream of events.
    const pending = new Set<string>()
    let timer: number | undefined
    stream.onmessage = (event) => {
      if (event.data !== 'jobs' && event.data !== 'library') {
        void update(event.data)
        return
      }
      pending.add(event.data)
      timer ??= window.setTimeout(() => {
        for (const domain of pending) void update(domain)
        pending.clear()
        timer = undefined
      }, 200)
    }
    stream.onerror = () => {
      setOnline(false)
      void invalidate('session')
    }
    return () => {
      window.clearTimeout(timer)
      stream.close()
    }
  }, [])
  return online
}
export async function sendTask(path: string, data?: unknown) {
  await api(path, 'POST', data)
  notify(t('jobs.sent'))
  update('jobs')
}
