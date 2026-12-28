import { useInfiniteQuery } from '@tanstack/react-query'

import { active, api, report, sendTask, update, useJobs } from './api'
import { date, errorText, t } from './i18n'
import type { IconName } from './icons'
import type { Comments, Job } from './types'
import type { Question } from './ui'
import { Button, Empty, Failure, Loader, SymbolIcon, Tool } from './ui'

type Props = { ask: (q: Question) => void }
const icons: Record<Job['kind'], IconName> = { upload: 'upload', sync: 'refresh-2', rebuild: 'pic', delete: 'delete-2' }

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
  function discard(job: Job) {
    ask({
      title: t('jobs.discard'),
      body: t('jobs.discardHelp'),
      action: t('jobs.dismiss'),
      danger: true,
      run: async () => {
        await api(`jobs/${job.id}`, 'DELETE')
        update('jobs')
      },
    })
  }
  return (
    <div className="page-scroll">
      <section className="list-page">
        {data.map((job) => {
          const failed = job.state === 'failed'
          return (
            <article className="job" key={job.id}>
              <div className="list-icon">
                <SymbolIcon name={icons[job.kind]} size={20} />
              </div>
              <div className="job-details">
                <div className="line">
                  <strong>{t(`jobs.${job.kind}`)}</strong>
                  <span className={`state ${job.state}`}>{t(`jobs.${job.state}`)}</span>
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
                  {job.failed > 0 && <span className="red">{t('jobs.failedCount', job.failed)}</span>}
                </div>
                {active(job) && <progress max={job.total || 1} value={job.total ? job.done : undefined} />}
                {job.message && (
                  <div className="job-error">
                    {job.message.split('\n').map((line) => {
                      const [code, file] = line.split('\t')
                      return (
                        <div key={line}>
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
              </div>
              {failed ? (
                <div className="line">
                  <Button icon="refresh-2" onClick={() => void sendTask(`jobs/${job.id}/retry`).catch(report)}>
                    {t('common.retry')}
                  </Button>
                  <Tool label={t('jobs.discard')} icon="close" onClick={() => discard(job)} />
                </div>
              ) : (
                <span className="status-icon">
                  <SymbolIcon
                    name={job.state === 'done' ? 'check-circle' : job.state === 'queued' ? 'clock' : 'loading'}
                    size={20}
                  />
                </span>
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
