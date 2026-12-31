mod uploads;

use std::{
    collections::HashSet,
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
    App, auth,
    error::{Error, Result},
    id,
    library::{self, Library},
};

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Work {
    Upload { tags: Vec<String> },
    Process { tags: Vec<String> },
    Sync,
    Rebuild { ids: Vec<String> },
    Delete { ids: Vec<String> },
}
impl Work {
    fn kind(&self) -> &'static str {
        match self {
            Self::Upload { .. } => "upload",
            Self::Process { .. } => "process",
            Self::Sync => "sync",
            Self::Rebuild { .. } => "rebuild",
            Self::Delete { .. } => "delete",
        }
    }
    fn size(&self) -> usize {
        match self {
            Self::Upload { .. } | Self::Process { .. } | Self::Sync => 0,
            Self::Rebuild { ids } | Self::Delete { ids } => ids.len(),
        }
    }
}

#[derive(FromRow, Serialize)]
struct Job {
    id: String,
    #[serde(rename = "uploadId", skip_serializing_if = "Option::is_none")]
    upload_id: Option<String>,
    #[serde(rename = "hasFiles")]
    has_files: bool,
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
    if matches!(work, Work::Sync)
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE kind='sync' AND state IN ('queued','running'))",
        )
        .fetch_one(&app.db)
        .await?
    {
        return Err(Error::conflict("sync_pending"));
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
    Ok(Json(
        sqlx::query_as(
            "SELECT id,upload_id,kind,state,done,total,failed,message,created,updated,
                    EXISTS(SELECT 1 FROM job_files WHERE job_id=jobs.id) AS has_files
             FROM jobs WHERE source=? ORDER BY CASE state
             WHEN 'running' THEN 0 WHEN 'queued' THEN 1 WHEN 'failed' THEN 2 ELSE 3 END,
             updated DESC,rowid DESC LIMIT 100",
        )
        .bind(source)
        .fetch_all(&app.db)
        .await?,
    ))
}

async fn retry(State(app): State<App>, Path(id): Path<String>) -> Result<Json<Value>> {
    let _lock = app.writer.lock().await;
    let source = app.snapshot.load().source.id.clone();
    let mut tx = app.db.begin().await?;
    let changed = sqlx::query(
        "UPDATE jobs SET state='queued',failed=0,message='',updated=unixepoch(),
         done=(SELECT count(*) FROM job_files WHERE job_id=jobs.id AND state IN ('stored','done'))
         WHERE id=? AND source=? AND state='failed'",
    )
    .bind(&id)
    .bind(source)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed == 0 {
        return Err(Error::MISSING);
    }
    sqlx::query(
        "UPDATE job_files SET state='queued',error=NULL,updated=unixepoch()
                 WHERE job_id=? AND state NOT IN ('stored','done')",
    )
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    app.uploads.notify_one();
    app.work.notify_one();
    app.signal("jobs");
    Ok(Json(json!({"id":id})))
}

async fn discard(State(app): State<App>, Path(id): Path<String>) -> Result<StatusCode> {
    let lock = app.writer.lock().await;
    let source = app.snapshot.load().source.clone();
    let pending = uploads::unfinished(&app, &id).await?;
    let kind: String = sqlx::query_scalar(
        "DELETE FROM jobs WHERE id=? AND source=? AND state='failed' RETURNING kind",
    )
    .bind(&id)
    .bind(&source.id)
    .fetch_one(&app.db)
    .await?;
    drop(lock);
    if kind == "upload" {
        for file in &pending {
            uploads::cleanup(&app.db, &source, &id, file).await;
        }
        let _ = fs::remove_dir_all(app.cfg.data.join("staging").join(id)).await;
    }
    app.signal("jobs");
    Ok(StatusCode::NO_CONTENT)
}

async fn sync(State(app): State<App>) -> Result<Json<Value>> {
    let source = app.snapshot.load().source.id.clone();
    enqueue(&app, &source, &id(), Work::Sync).await
}

pub fn tags_ok(tags: &[String]) -> bool {
    tags.len() <= 100
        && tags
            .iter()
            .all(|s| !s.trim().is_empty() && s.len() <= 255 && !s.chars().any(char::is_control))
}

struct Progress<'a> {
    app: &'a App,
    id: &'a str,
    total: i64,
    done: i64,
    failed: i64,
    errors: Vec<String>,
    last_update: Instant,
    last_publish: Option<Instant>,
}

impl<'a> Progress<'a> {
    async fn start(app: &'a App, id: &'a str, total: usize) -> Result<Self> {
        Self::new(app, id, total as i64, 0).await
    }

    async fn resume(app: &'a App, id: &'a str, pending: usize) -> Result<Self> {
        // Include successful files from earlier attempts in the batch counts.
        let total: i64 = sqlx::query_scalar("SELECT count(*) FROM job_files WHERE job_id=?")
            .bind(id)
            .fetch_one(&app.db)
            .await?;
        Self::new(app, id, total, total - pending as i64).await
    }

    async fn new(app: &'a App, id: &'a str, total: i64, done: i64) -> Result<Self> {
        let progress = Self {
            app,
            id,
            total,
            done,
            failed: 0,
            errors: vec![],
            last_update: Instant::now(),
            last_publish: Some(Instant::now()),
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
        if self.done < self.total
            && let Some(last) = &mut self.last_publish
            && last.elapsed() >= Duration::from_secs(5)
        {
            library::publish(self.app).await?;
            *last = Instant::now();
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
        "File already exists" => "duplicate",
        "Photo was removed" => "removed",
        "Photo is published" => "published",
        "Object changed since last sync"
        | "Video changed since last sync"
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
        Work::Upload { .. } => uploads::store(app, lib, id).await?,
        Work::Process { tags } => uploads::process(app, lib, id, &tags).await?,
        Work::Sync | Work::Rebuild { .. } => {
            let filter = match &work {
                Work::Rebuild { ids } => Some(ids.as_slice()),
                _ => None,
            };
            let plan = lib.plan(filter).await?;
            let mut progress = Progress::start(app, id, plan.imports.len()).await?;
            let mut prepared = stream::iter(plan.imports)
                .map(|(key, video)| async move {
                    let result = lib.prepare_import(&key, video.as_deref()).await;
                    (key, result)
                })
                .buffered(IN_FLIGHT);
            while let Some((key, photo)) = prepared.next().await {
                let result = match photo {
                    Ok(photo) => lib.save(photo, &[]).await,
                    Err(e) => Err(e),
                };
                progress.tick(&key, result).await?;
            }
            lib.mark_missing(&plan.missing).await?;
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
    let state: String = sqlx::query_scalar(
        "UPDATE jobs SET state=CASE WHEN failed=0 AND ?1='' THEN 'done' ELSE 'failed' END,
         message=CASE WHEN ?1='' THEN message ELSE ?1 END,updated=unixepoch()
         WHERE id=?2 RETURNING state",
    )
    .bind(message)
    .bind(&id)
    .fetch_one(&mut *tx)
    .await?;
    if uploads {
        uploads::schedule(&mut tx, &id).await?;
    }
    tx.commit().await?;
    app.signal("jobs");
    if uploads {
        app.work.notify_one();
    }
    if uploads && state == "done" {
        let _ = fs::remove_dir_all(app.cfg.data.join("staging").join(&id)).await;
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
    let ids: Vec<String> =
        sqlx::query_scalar("SELECT id FROM jobs WHERE state!='done' AND kind='upload'")
            .fetch_all(&app.db)
            .await?;
    let ids: HashSet<_> = ids.into_iter().collect();
    let mut dir = fs::read_dir(app.cfg.data.join("staging")).await?;
    while let Some(entry) = dir.next_entry().await? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !ids.contains(&name)
            && (name.starts_with(".tmp")
                || (name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit())))
            && entry.file_type().await?.is_dir()
        {
            fs::remove_dir_all(entry.path()).await?;
        }
    }
    Ok(())
}

pub async fn worker(app: App) {
    // Storage commits can proceed while ExifTool and the decoder are busy.
    // Keep a single ordered publisher for processing, sync, rebuild and delete.
    tokio::join!(queue(&app, true), queue(&app, false));
}

async fn queue(app: &App, uploads: bool) {
    let wake = if uploads { &app.uploads } else { &app.work };
    let mut last = Instant::now();
    let mut startup = true;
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
        let interval = app.snapshot.load().site.scan_minutes;
        if !uploads
            && interval > 0
            && (startup || last.elapsed() >= Duration::from_secs(u64::from(interval) * 60))
            && auth::initialized(&app.db).await.unwrap_or(false)
        {
            let _ = sync(State(app.clone())).await;
            last = Instant::now();
        }
        startup = false;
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
                max_bytes.saturating_mul(8).saturating_add(1024 * 1024),
            )),
        )
        .route("/uploads/{id}", get(uploads::status))
        .route("/sync", post(sync))
        .route("/jobs", get(list))
        .route("/jobs/{id}/files", get(uploads::details))
        .route("/jobs/{id}/retry", post(retry))
        .route("/jobs/{id}", delete(discard))
        .route("/events", get(events))
}
