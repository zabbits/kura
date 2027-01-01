mod uploads;

use std::{
    convert::Infallible,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    response::{
        Sse,
        sse::{Event, KeepAlive},
    },
    routing::{delete, get, post},
};
use futures_util::{Stream, StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, types::Json as DbJson};
use tokio::fs;
use tokio_stream::wrappers::BroadcastStream;

use crate::{
    App,
    error::{Error, Result},
    library::{self, Library},
};

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Work {
    Upload,
    Process,
    Rebuild { ids: Vec<String> },
    Delete { ids: Vec<String> },
}
impl Work {
    fn kind(&self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Process => "process",
            Self::Rebuild { .. } => "rebuild",
            Self::Delete { .. } => "delete",
        }
    }
    fn size(&self) -> usize {
        match self {
            Self::Upload | Self::Process => 0,
            Self::Rebuild { ids } | Self::Delete { ids } => ids.len(),
        }
    }
}

#[derive(FromRow, Serialize)]
struct Job {
    id: String,
    #[serde(rename = "uploadId", skip_serializing_if = "Option::is_none")]
    upload_id: Option<String>,
    #[serde(rename = "batchId", skip_serializing_if = "Option::is_none")]
    batch_id: Option<String>,
    #[serde(rename = "hasFiles")]
    has_files: bool,
    duplicates: i64,
    #[serde(rename = "addedTags")]
    added_tags: i64,
    kind: String,
    state: String,
    done: i64,
    total: i64,
    failed: i64,
    message: String,
    created: i64,
    updated: i64,
}

pub async fn busy(app: &App) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM jobs WHERE state IN ('queued','running'))")
            .fetch_one(&app.db)
            .await?,
    )
}

pub async fn enqueue(app: &App, source: &str, id: &str, work: Work) -> Result<Json<Value>> {
    let _lock = app.writer.lock().await;
    if app.snapshot.load().source.id != source {
        return Err(Error::conflict("source_changed"));
    }
    sqlx::query("INSERT INTO jobs(id,source,kind,total,payload) VALUES(?,?,?,?,?)")
        .bind(id)
        .bind(source)
        .bind(work.kind())
        .bind(work.size() as i64)
        .bind(DbJson(work))
        .execute(&app.db)
        .await?;
    app.work.notify_one();
    app.signal("jobs");
    Ok(Json(json!({"id":id})))
}

async fn list(State(app): State<App>) -> Result<Json<Vec<Job>>> {
    let source = app.snapshot.load().source.id.clone();
    let jobs: Vec<Job> = sqlx::query_as(
        "WITH activity AS (
            SELECT min(j.id) AS id,j.batch_id,j.kind,
                CASE WHEN count(*)=1 THEN j.upload_id END AS upload_id,
                min(CASE j.state WHEN 'running' THEN 0 WHEN 'queued' THEN 1
                    WHEN 'failed' THEN 2 ELSE 3 END) AS priority,
                sum(j.done) AS done,sum(j.total) AS total,
                sum(max(j.failed,j.state='failed')) AS failed,
                CASE WHEN count(*)=1 THEN j.message ELSE '' END AS message,
                min(j.created) AS created,max(j.updated) AS updated,max(j.rowid) AS sequence,
                count(f.job_id)>0 AS has_files,coalesce(sum(f.duplicate),0) AS duplicates,
                coalesce(sum(CASE WHEN f.processor_id IS NULL OR p.state='done'
                    THEN f.added_tags END),0) AS added_tags
            FROM jobs j LEFT JOIN job_files f ON f.job_id=j.id
            LEFT JOIN jobs p ON f.duplicate AND p.id=f.processor_id
            WHERE j.source=? GROUP BY coalesce(j.batch_id,j.id),j.kind
         )
         SELECT *,CASE priority WHEN 0 THEN 'running' WHEN 1 THEN 'queued'
            WHEN 2 THEN 'failed' ELSE 'done' END AS state
         FROM activity ORDER BY priority,updated DESC,sequence DESC LIMIT 100",
    )
    .bind(source)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(jobs))
}

async fn requeue(db: &mut sqlx::SqliteConnection, source: &str, id: &str) -> Result<()> {
    let changed = sqlx::query(
        "UPDATE jobs SET state='queued',failed=0,message='',updated=unixepoch(),
         done=(SELECT count(*) FROM job_files WHERE job_id=jobs.id AND state IN ('stored','done'))
         WHERE id=? AND source=? AND state='failed'",
    )
    .bind(id)
    .bind(source)
    .execute(&mut *db)
    .await?
    .rows_affected();
    if changed == 0 {
        return Err(Error::MISSING);
    }
    sqlx::query(
        "UPDATE job_files SET state='queued',error=NULL,updated=unixepoch()
                 WHERE job_id=? AND state NOT IN ('stored','done')",
    )
    .bind(id)
    .execute(&mut *db)
    .await?;
    Ok(())
}

async fn retry(State(app): State<App>, Path(id): Path<String>) -> Result<Json<Value>> {
    let _lock = app.writer.lock().await;
    let source = app.snapshot.load().source.id.clone();
    let mut tx = app.db.begin().await?;
    requeue(&mut tx, &source, &id).await?;
    tx.commit().await?;
    app.uploads.notify_one();
    app.work.notify_one();
    app.signal("jobs");
    Ok(Json(json!({"id":id})))
}

async fn discard(State(app): State<App>, Path(id): Path<String>) -> Result<StatusCode> {
    let source = app.snapshot.load().source.clone();
    // Read back potentially large objects without blocking the gallery writer.
    let partials = uploads::incomplete(&app, &source, &id).await?;
    let lock = app.writer.lock().await;
    if app.snapshot.load().source.id != source.id {
        return Err(Error::conflict("source_changed"));
    }
    let pending = uploads::unfinished(&app, &id).await?;
    for partial in partials {
        partial.discard(&app, &source, &id).await?;
    }
    let kind: String = sqlx::query_scalar(
        "DELETE FROM jobs WHERE id=? AND source=? AND state='failed' RETURNING kind",
    )
    .bind(&id)
    .bind(&source.id)
    .fetch_one(&app.db)
    .await?;
    drop(lock);
    if kind == "upload"
        && let Some(file) = pending
    {
        uploads::cleanup(&app.db, &source, &id, &file).await;
    }
    app.signal("jobs");
    Ok(StatusCode::NO_CONTENT)
}

struct Progress<'a> {
    app: &'a App,
    id: &'a str,
    total: i64,
    done: i64,
    failed: i64,
    errors: Vec<String>,
    last_update: Instant,
    last_publish: Instant,
}

impl<'a> Progress<'a> {
    async fn start(app: &'a App, id: &'a str, total: usize) -> Result<Self> {
        let progress = Self {
            id,
            app,
            total: total as i64,
            done: 0,
            failed: 0,
            errors: vec![],
            last_update: Instant::now(),
            last_publish: Instant::now(),
        };
        progress.record().await?;
        Ok(progress)
    }

    async fn record(&self) -> Result<()> {
        sqlx::query(
            "UPDATE jobs SET total=?,done=?,failed=?,message=?,updated=unixepoch() WHERE id=?",
        )
        .bind(self.total)
        .bind(self.done)
        .bind(self.failed)
        .bind(self.errors.join("\n"))
        .bind(self.id)
        .execute(&self.app.db)
        .await?;
        self.app.signal("jobs");
        Ok(())
    }

    async fn tick(&mut self, key: &str, outcome: anyhow::Result<()>) -> Result<()> {
        self.done += 1;
        if let Err(e) = outcome {
            self.failed += 1;
            let reason = reason(&e);
            tracing::warn!(job=self.id, file=%key, reason, "Photo operation failed");
            if self.errors.len() < 12 {
                self.errors.push(format!("{reason}\t{key}"));
            }
        }
        if self.done == self.total || self.last_update.elapsed() >= Duration::from_millis(300) {
            self.record().await?;
            self.last_update = Instant::now();
        }
        if self.done < self.total && self.last_publish.elapsed() >= Duration::from_secs(5) {
            library::publish(self.app).await?;
            self.last_publish = Instant::now();
        }
        Ok(())
    }
}

fn reason(error: &anyhow::Error) -> &'static str {
    if error.is::<opendal::Error>() {
        return "storage_failed";
    }
    if error.is::<std::io::Error>() {
        return "io_failed";
    }
    if error.is::<sqlx::Error>() {
        return "database_failed";
    }
    match error.to_string().as_str() {
        "File already exists" => "storage_conflict",
        "bad_tags" => "bad_tags",
        "Upload pending" => "upload_pending",
        "Photo was removed" => "removed",
        "Photo is published" => "published",
        "Object changed since indexing"
        | "Video changed since indexing"
        | "Object changed during processing" => "changed",
        "File exceeds size limit" | "Too many pixels" => "file_too_large",
        "Symbolic links aren't supported" => "bad_path",
        "Invalid companion video" => "bad_video",
        "Conflicting video sources" => "video_conflict",
        _ => "bad_image",
    }
}

const IN_FLIGHT: usize = 2;

async fn run(app: &App, id: &str, work: Work) -> anyhow::Result<()> {
    let lib = &Library::new(app, app.snapshot.load().source.clone());
    match work {
        Work::Upload => uploads::store(app, lib, id).await?,
        Work::Process => uploads::process(app, lib, id).await?,
        Work::Rebuild { ids } => {
            let files = lib.originals(&ids).await?;
            let mut progress = Progress::start(app, id, files.len()).await?;
            let mut prepared = stream::iter(files)
                .map(|original| async move {
                    let result = lib.prepare(&original).await;
                    (original, result)
                })
                .buffered(IN_FLIGHT);
            while let Some((original, photo)) = prepared.next().await {
                let result = match photo {
                    Ok(photo) => lib.save(&original, photo, None).await,
                    Err(e) => Err(e),
                };
                if let Err(e) = &result
                    && (e
                        .downcast_ref::<opendal::Error>()
                        .is_some_and(|e| e.kind() == opendal::ErrorKind::NotFound)
                        || reason(e) == "changed")
                {
                    lib.mark_missing(&[original.photo_id]).await?;
                }
                progress.tick(&original.original_name, result).await?;
            }
        }
        Work::Delete { ids } => {
            let mut progress = Progress::start(app, id, ids.len()).await?;
            for id in &ids {
                progress.tick(id, lib.delete(id).await).await?;
            }
        }
    }
    Ok(())
}

async fn next(app: &App, uploads: bool) -> anyhow::Result<bool> {
    let source = app.snapshot.load().source.id.clone();
    let pending: Option<(String, DbJson<Work>)> = sqlx::query_as(
        "UPDATE jobs SET state='running',updated=unixepoch()
         WHERE rowid=(SELECT rowid FROM jobs WHERE state='queued' AND source=? AND (kind='upload')=? ORDER BY rowid LIMIT 1)
         RETURNING id,payload",
    )
    .bind(source)
    .bind(uploads)
    .fetch_optional(&app.db)
    .await?;
    let Some((id, DbJson(work))) = pending else {
        return Ok(false);
    };
    app.signal("jobs");
    let result = run(app, &id, work).await;
    if !uploads {
        library::publish(app).await?;
    }
    let message = if let Err(e) = result {
        let reason = reason(&e);
        tracing::warn!(job = id, reason, "Job failed");
        reason
    } else {
        ""
    };
    let mut tx = app.db.begin().await?;
    sqlx::query(
        "UPDATE jobs SET state=CASE WHEN failed=0 AND ?1='' THEN 'done' ELSE 'failed' END,
         message=CASE WHEN ?1='' THEN message ELSE ?1 END,updated=unixepoch(),
         done=CASE WHEN kind IN ('upload','process') THEN 1 ELSE done END,
         failed=CASE WHEN kind IN ('upload','process') THEN ?1!='' ELSE failed END
         WHERE id=?2",
    )
    .bind(message)
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    if !message.is_empty() {
        // Expose the failure and its retry action in the same transaction.
        sqlx::query(
            "UPDATE job_files SET state='failed',error=?,updated=unixepoch()
             WHERE job_id=? AND state NOT IN ('stored','done')",
        )
        .bind(message)
        .bind(&id)
        .execute(&mut *tx)
        .await?;
    }
    if uploads {
        uploads::schedule(&mut tx, &id).await?;
    }
    tx.commit().await?;
    app.signal("jobs");
    if uploads {
        app.work.notify_one();
    }
    sqlx::query("DELETE FROM jobs WHERE state='done' AND updated<unixepoch()-2592000")
        .execute(&app.db)
        .await?;
    Ok(true)
}

pub async fn recover(app: &App) -> anyhow::Result<()> {
    library::sweep(app).await?;
    uploads::sweep(app).await?;
    sqlx::query("UPDATE jobs SET state='queued',done=0,failed=0,message='' WHERE state='running'")
        .execute(&app.db)
        .await?;
    sqlx::query(
        "UPDATE job_files SET state='queued' WHERE state IN ('storing','processing','saving')",
    )
    .execute(&app.db)
    .await?;
    // Remote decoders use a temporary local file only while processing.
    let mut dir = fs::read_dir(app.cfg.data.join("staging")).await?;
    while let Some(entry) = dir.next_entry().await? {
        if entry.file_name().to_string_lossy().starts_with(".tmp")
            && entry.file_type().await?.is_dir()
        {
            fs::remove_dir_all(entry.path()).await?;
        }
    }
    Ok(())
}

pub async fn worker(app: App) {
    // Storage commits can proceed while ExifTool and the decoder are busy.
    // Keep a single ordered publisher for processing, rebuild and delete.
    tokio::join!(queue(&app, true), queue(&app, false));
}

async fn queue(app: &App, uploads: bool) {
    let wake = if uploads { &app.uploads } else { &app.work };
    loop {
        match next(app, uploads).await {
            Ok(true) => continue,
            Ok(false) => {}
            Err(e) => {
                tracing::error!(%e,"Job runner error");
                let _ = sqlx::query(
                    "UPDATE jobs SET state='failed',message='internal' WHERE state='running' AND (kind='upload')=?",
                )
                .bind(uploads).execute(&app.db)
                .await;
                app.signal("jobs");
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
        tokio::select! {
            _ = wake.notified() => {},
            _ = tokio::time::sleep(Duration::from_secs(15)) => {},
        }
    }
}

async fn events(
    State(app): State<App>,
) -> Sse<impl Stream<Item = std::result::Result<Event, Infallible>>> {
    let events = BroadcastStream::new(app.updates.subscribe())
        .map(|event| Ok(Event::default().data(event.unwrap_or("all"))));
    Sse::new(events).keep_alive(KeepAlive::default())
}

pub fn routes(max_bytes: usize) -> Router<App> {
    Router::new()
        .route(
            "/uploads",
            post(uploads::upload).layer(DefaultBodyLimit::max(
                max_bytes.saturating_mul(2).saturating_add(1024 * 1024),
            )),
        )
        .route("/uploads/{id}", get(uploads::status))
        .route("/jobs", get(list))
        .route("/jobs/{id}/files", get(uploads::details))
        .route("/jobs/{id}/retry", post(retry))
        .route("/jobs/{id}", delete(discard))
        .route("/events", get(events))
}
