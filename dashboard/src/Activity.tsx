import { keepPreviousData, useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { useState } from 'react'

import { active, api, report, sendTask, update, useJobs } from './api'
import { date, errorText, locale, t } from './i18n'
import type { IconName } from './icons'
import type { Comments, Job, JobFile } from './types'
import type { Question } from './ui'
import { Button, Empty, Failure, Loader, SymbolIcon, Tool } from './ui'

type Props = { ask: (q: Question) => void }
const icons: Record<Job['kind'], IconName> = {
  upload: 'upload',
  process: 'pic',
  rebuild: 'refresh-2',
  delete: 'delete-2',
}

const clock = new Intl.DateTimeFormat(locale, { timeStyle: 'medium', hour12: false })

function JobActions({ id, kind, ask }: Props & Pick<Job, 'id' | 'kind'>) {
  function discard() {
    ask({
      title: t('jobs.discard'),
      body: t(kind === 'process' ? 'jobs.discardProcess' : 'jobs.discardHelp'),
      action: t('jobs.dismiss'),
      danger: true,
      run: async () => {
        await api(`jobs/${id}`, 'DELETE')
        void update('jobs')
      },
    })
  }
  return (
    <div className="line">
      <Button icon="refresh-2" onClick={() => void sendTask(`jobs/${id}/retry`).catch(report)}>
        {t('common.retry')}
      </Button>
      <Tool label={t('jobs.discard')} icon="close" onClick={discard} />
    </div>
  )
}

function PhotoDetails({ job, ask }: Props & { job: Job }) {
  const [open, setOpen] = useState(false)
  const { data, error, refetch } = useQuery({
    queryKey: ['job-files', job.id, job.state, job.total, job.failed],
    queryFn: () => api<JobFile[]>(`jobs/${job.id}/files`),
    enabled: open,
    staleTime: 0,
    placeholderData: keepPreviousData,
    refetchInterval: active(job) ? 1000 : false,
  })
  return (
    <details className="job-files" onToggle={event => setOpen(event.currentTarget.open)}>
      <summary>{t('jobs.files')}</summary>
      {error && <Failure error={error} retry={() => void refetch()} />}
      {open && !error && !data && <Loader />}
      {open && data && (
        <ul>
          {data.map(file => {
            const { state } = file
            const label = state === 'done' || state === 'queued' || state === 'failed'
              ? t(`jobs.${state}`)
              : t(`upload.${state}`)
            return (
              <li key={file.jobId}>
                <time title={date(file.updated)} dateTime={new Date(file.updated * 1000).toISOString()}>
                  {clock.format(file.updated * 1000)}
                </time>
                <bdi title={file.name}>{file.name}</bdi>
                <span className={state === 'failed' ? 'red' : ''}>
                  {file.addedTags ? t('upload.merged', file.addedTags) : label}
                </span>
                {file.error && <span className="red">{errorText(file.error)}</span>}
                {job.total > 1 && state === 'failed' && <JobActions id={file.jobId} kind={job.kind} ask={ask} />}
              </li>
            )
          })}
        </ul>
      )}
    </details>
  )
}

export function Activity({ ask }: Props) {
  const { data, error, refetch } = useJobs()
  if (error) {
    return <Failure error={error} retry={() => void refetch()} />
  }
  if (!data) {
    return <Loader />
  }
  if (!data.length) {
    return <Empty icon="task" title={t('jobs.empty')} hint={t('jobs.hint')} />
  }
  return (
    <div className="page-scroll">
      <section className="list-page">
        {data.map((job) => {
          const failed = job.state === 'failed'
          const batch = job.batchId ?? job.id
          return (
            <article className="job" key={`${batch}-${job.kind}`}>
              <div className="list-icon">
                <SymbolIcon name={icons[job.kind]} size={20} />
              </div>
              <div className="job-details">
                <div className="line">
                  <strong>{t(`jobs.${job.kind}`)}</strong>
                  <span className={`state ${job.state}`}>{t(`jobs.${job.state}`)}</span>
                  {job.hasFiles && <small title={batch}>#{batch.slice(0, 7)}</small>}
                </div>
                <div className="small-line">
                  <time>{date(job.created)}</time>
                  {job.total > 0 ? (
                    <span>
                      {job.done}
                      {' '}
                      /
                      {job.total}
                    </span>
                  ) : (
                    job.state === 'done' && <span>{t('jobs.unchanged')}</span>
                  )}
                  {job.duplicates > 0 && <span>{t('upload.duplicates', job.duplicates)}</span>}
                  {job.addedTags > 0 && <span>{t('upload.addedTags', job.addedTags)}</span>}
                  {job.failed > 0 && <span className="red">{t('jobs.failedCount', job.failed)}</span>}
                </div>
                {active(job) && <progress max={job.total || 1} value={job.total ? job.done : undefined} />}
              </div>
              {failed && (!job.hasFiles || job.total === 1) ? (
                <JobActions id={job.id} kind={job.kind} ask={ask} />
              ) : (
                <span className="status-icon">
                  <SymbolIcon
                    name={failed ? 'alert' : job.state === 'done' ? 'check-circle' : job.state === 'queued' ? 'clock' : 'loading'}
                    size={20}
                  />
                </span>
              )}
              {job.hasFiles && <PhotoDetails job={job} ask={ask} />}
              {job.message && (
                <div className="job-error" data-files={job.message.includes('\t')}>
                  {job.message.split('\n').map((line, i) => {
                    const [code, file] = line.split('\t')
                    return (
                      <div key={i}>
                        {file && (
                          <strong>
                            {file}
                            {' '}
                            ·
                            {' '}
                          </strong>
                        )}
                        {errorText(code)}
                      </div>
                    )
                  })}
                </div>
              )}
            </article>
          )
        })}
      </section>
    </div>
  )
}

export function Discussion({ ask, enabled }: Props & { enabled: boolean }) {
  const result = useInfiniteQuery({
    queryKey: ['comments'],
    initialPageParam: '',
    queryFn: ({ pageParam }) => api<Comments>(`comments?limit=30${pageParam ? `&cursor=${pageParam}` : ''}`),
    getNextPageParam: page => page.nextCursor ?? undefined,
  })
  if (result.error) {
    return <Failure error={result.error} retry={() => void result.refetch()} />
  }
  if (!result.data) {
    return <Loader />
  }
  if (!result.data.pages[0].comments.length) {
    return (
      <Empty icon="comment" title={t('comments.empty')} hint={t(enabled ? 'comments.hint' : 'comments.disabled')} />
    )
  }
  function remove(id: string) {
    ask({
      title: t('comments.delete'),
      body: t('common.deleteAsk'),
      action: t('common.delete'),
      danger: true,
      run: async () => {
        await api(`comments/${id}`, 'DELETE')
        update('comments')
        update('library')
      },
    })
  }
  return (
    <div className="page-scroll">
      <div className="list-page">
        {result.data.pages.map(page =>
          page.comments.map((item) => {
            const user = page.users[item.userId]
            return (
              <article key={item.id} className="comment">
                <img loading="lazy" src={`/api/admin/photos/${item.photoId}/thumb`} alt={item.title} />
                <div className="job-details">
                  <div className="line">
                    <strong>{user?.name}</strong>
                    <time>{date(item.createdAt)}</time>
                  </div>
                  {item.parentId && page.relations[item.parentId] && (
                    <blockquote>{page.relations[item.parentId].content}</blockquote>
                  )}
                  <p>{item.content}</p>
                  <a href={`/photos/${item.photoId}`} target="_blank" rel="noreferrer">
                    {item.title}
                    <SymbolIcon name="arrow-right-up" size={14} />
                  </a>
                </div>
                <Tool label={t('common.delete')} icon="delete-2" onClick={() => remove(item.id)} />
              </article>
            )
          }))}
        {result.hasNextPage && (
          <Button busy={result.isFetchingNextPage} onClick={() => void result.fetchNextPage()}>
            {t('common.more')}
          </Button>
        )}
      </div>
    </div>
  )
}
