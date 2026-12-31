use std::{
    collections::{BTreeMap, HashSet},
    convert::Infallible,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path, State},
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
use tokio::{fs, io::AsyncWriteExt};
use tokio_stream::wrappers::BroadcastStream;

use crate::{
    App, auth,
    error::{Error, Result},
    id,
    library::{self, Library, Upload},
    storage::{is_image, is_video, safe_key},
};

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Work {
    Upload {
        files: Vec<Upload>,
        tags: Vec<String>,
    },
    Sync,
    Rebuild {
        ids: Vec<String>,
    },
    Delete {
        ids: Vec<String>,
    },
}
impl Work {
    fn kind(&self) -> &'static str {
        match self {
            Self::Upload { .. } => "upload",
            Self::Sync => "sync",
            Self::Rebuild { .. } => "rebuild",
            Self::Delete { .. } => "delete",
        }
    }
    fn size(&self) -> usize {
        match self {
            Self::Upload { files, .. } => files.len(),
            Self::Sync => 0,
            Self::Rebuild { ids } | Self::Delete { ids } => ids.len(),
        }
    }
}

#[derive(FromRow, Serialize)]
struct Job {
    id: String,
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
            "SELECT id,kind,state,done,total,failed,message,created,updated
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
    let changed = sqlx::query(
        "UPDATE jobs SET state='queued',failed=0,done=0,message='',updated=unixepoch()
         WHERE id=? AND source=? AND state='failed'",
    )
    .bind(&id)
    .bind(source)
    .execute(&app.db)
    .await?
    .rows_affected();
    if changed == 0 {
        return Err(Error::MISSING);
    }
    app.work.notify_one();
    app.signal("jobs");
    Ok(Json(json!({"id":id})))
}

async fn discard(State(app): State<App>, Path(id): Path<String>) -> Result<StatusCode> {
    let _lock = app.writer.lock().await;
    let source = app.snapshot.load().source.id.clone();
    let changed = sqlx::query("DELETE FROM jobs WHERE id=? AND source=? AND state='failed'")
        .bind(&id)
        .bind(source)
        .execute(&app.db)
        .await?
        .rows_affected();
    if changed == 0 {
        return Err(Error::MISSING);
    }
    let _ = fs::remove_dir_all(app.cfg.data.join("staging").join(id)).await;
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

async fn upload(State(app): State<App>, mut form: Multipart) -> Result<(StatusCode, Json<Value>)> {
    let source = app.snapshot.load().source.id.clone();
    let staging = app.cfg.data.join("staging");
    let temp = tempfile::tempdir_in(&staging)?;
    let invalid = || Error::input("bad_upload");
    let mut names = vec![];
    let mut folder = String::new();
    let mut tags = Vec::<String>::new();
    while let Some(mut field) = form.next_field().await.map_err(|_| invalid())? {
        match field.name() {
            Some("folder") | Some("tags") => {
                let is_folder = field.name() == Some("folder");
                let mut value = Vec::new();
                while let Some(part) = field.chunk().await.map_err(|_| invalid())? {
                    if value.len() + part.len() > 32768 {
                        return Err(invalid());
                    }
                    value.extend_from_slice(&part);
                }
                if is_folder {
                    folder = String::from_utf8(value).map_err(|_| invalid())?;
                    if !folder.is_empty() && !safe_key(&folder) {
                        return Err(Error::input("bad_path"));
                    }
                } else {
                    tags = serde_json::from_slice(&value).map_err(|_| invalid())?;
                    if !tags_ok(&tags) {
                        return Err(Error::input("bad_tags"));
                    }
                }
            }
            Some("files") => {
                let name = field.file_name().ok_or_else(invalid)?.to_owned();
                if names.len() >= 200
                    || names.contains(&name)
                    || !safe_key(&name)
                    || name.contains('/')
                    || !(is_image(&name) || is_video(&name))
                {
                    return Err(Error::input("bad_filename"));
                }
                let mut out = fs::File::create(temp.path().join(names.len().to_string())).await?;
                let mut count = 0;
                while let Some(part) = field.chunk().await.map_err(|_| invalid())? {
                    count += part.len();
                    if count > app.cfg.max_bytes {
                        return Err(Error(StatusCode::PAYLOAD_TOO_LARGE, "file_too_large"));
                    }
                    out.write_all(&part).await?;
                }
                if count == 0 {
                    return Err(invalid());
                }
                out.flush().await?;
                out.sync_all().await?;
                names.push(name);
            }
            _ => return Err(invalid()),
        }
    }
    if !folder.is_empty() {
        for name in &mut names {
            *name = format!("{folder}/{name}");
            if !safe_key(name) {
                return Err(Error::input("bad_path"));
            }
        }
    }
    let files = library::pair_uploads(names).map_err(|_| Error::input("unpaired_video"))?;
    let id = id();
    let dest = staging.join(&id);
    fs::rename(temp.path(), &dest).await?;
    match enqueue(&app, &source, &id, Work::Upload { files, tags }).await {
        Ok(data) => Ok((StatusCode::ACCEPTED, data)),
        Err(e) => {
            let _ = fs::remove_dir_all(dest).await;
            Err(e)
        }
    }
}

// The single worker can prepare one photo while saving another. Track those
// stages by the original multipart index, which survives retries and pairing.
#[derive(Default)]
pub struct ActiveUpload {
    id: String,
    photos: BTreeMap<usize, PhotoStage>,
}

#[derive(Clone, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
enum PhotoStage {
    Queued,
    Processing,
    Saving,
    Failed { error: Option<String> },
}

#[derive(Serialize)]
struct UploadStatus {
    state: String,
    pending: BTreeMap<usize, PhotoStage>,
}

impl App {
    async fn upload_stage(&self, index: usize, stage: PhotoStage) {
        self.upload.lock().await.photos.insert(index, stage);
    }
}

async fn upload_status(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<Json<UploadStatus>> {
    let source = app.snapshot.load().source.id.clone();
    let (state, DbJson(work), message): (String, DbJson<Work>, String) = sqlx::query_as(
        "SELECT state,payload,message FROM jobs WHERE id=? AND source=? AND kind='upload'",
    )
    .bind(&id)
    .bind(source)
    .fetch_one(&app.db)
    .await?;
    let Work::Upload { files, .. } = work else {
        return Err(Error::MISSING);
    };
    if state == "running" {
        let active = app.upload.lock().await;
        if active.id == id {
            return Ok(Json(UploadStatus {
                state,
                pending: active.photos.clone(),
            }));
        }
    }
    // Successful photos have already been removed from the durable retry
    // payload. This also works after a restart or a retry of a partial batch.
    let pending = files
        .into_iter()
        .map(|file| {
            let stage = if state == "failed" {
                let error = message
                    .lines()
                    .find_map(|line| match line.split_once('\t') {
                        Some((code, key)) if key == file.key => Some(code.to_owned()),
                        None => Some(line.to_owned()),
                        _ => None,
                    });
                PhotoStage::Failed { error }
            } else {
                PhotoStage::Queued
            };
            (file.index, stage)
        })
        .collect();
    Ok(Json(UploadStatus { state, pending }))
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
            app,
            id,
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

async fn run(app: &App, id: &str, work: Work) -> anyhow::Result<()> {
    let lib = &Library::new(app, app.snapshot.load().source.clone());
    // Prepare at most one file ahead. Only the ordered consumer writes to
    // storage and SQLite, preserving the upload retry cursor and row order.
    const IN_FLIGHT: usize = 2;
    match work {
        Work::Upload { files, tags } => {
            let dir = &app.cfg.data.join("staging").join(id);
            let mut progress = Progress::start(app, id, files.len()).await?;
            let mut prepared = stream::iter(files)
                .map(|item| async move {
                    app.upload_stage(item.index, PhotoStage::Processing).await;
                    let result = lib.prepare_upload(dir, &item).await;
                    (item, result)
                })
                .buffered(IN_FLIGHT);
            while let Some((item, photo)) = prepared.next().await {
                let result = match photo {
                    Ok(photo) => {
                        app.upload_stage(item.index, PhotoStage::Saving).await;
                        lib.upload(dir, &item, photo, &tags).await
                    }
                    Err(e) => Err(e),
                };
                if let Err(e) = &result {
                    app.upload_stage(
                        item.index,
                        PhotoStage::Failed {
                            error: Some(reason(e).to_owned()),
                        },
                    )
                    .await;
                } else {
                    // Completed entries are removed in order. At this point
                    // only earlier failures precede this item in the payload.
                    sqlx::query("UPDATE jobs SET payload=json_remove(payload, ?) WHERE id=?")
                        .bind(format!("$.files[{}]", progress.failed))
                        .bind(id)
                        .execute(&app.db)
                        .await?;
                    app.upload.lock().await.photos.remove(&item.index);
                    let _ = fs::remove_file(dir.join(item.index.to_string())).await;
                    if let Some((_, index)) = &item.video {
                        let _ = fs::remove_file(dir.join(index.to_string())).await;
                    }
                }
                progress.tick(&item.key, result).await?;
            }
        }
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

async fn next(app: &App) -> anyhow::Result<bool> {
    let source = app.snapshot.load().source.id.clone();
    let pending: Option<(String, DbJson<Work>)> = sqlx::query_as(
        "UPDATE jobs SET state='running',updated=unixepoch()
         WHERE rowid=(SELECT rowid FROM jobs WHERE state='queued' AND source=? ORDER BY rowid LIMIT 1)
         RETURNING id,payload",
    )
    .bind(source)
    .fetch_optional(&app.db)
    .await?;
    let Some((id, DbJson(work))) = pending else {
        return Ok(false);
    };
    if let Work::Upload { files, .. } = &work {
        *app.upload.lock().await = ActiveUpload {
            id: id.clone(),
            photos: files
                .iter()
                .map(|file| (file.index, PhotoStage::Queued))
                .collect(),
        };
    }
    app.signal("jobs");
    let result = run(app, &id, work).await;
    library::publish(app).await?;
    let message = if let Err(e) = result {
        let reason = reason(&e);
        tracing::warn!(job = id, reason, "Job failed");
        reason
    } else {
        ""
    };
    let state: String = sqlx::query_scalar(
        "UPDATE jobs SET state=CASE WHEN failed=0 AND ?1='' THEN 'done' ELSE 'failed' END,
         message=CASE WHEN ?1='' THEN message ELSE ?1 END,updated=unixepoch()
         WHERE id=?2 RETURNING state",
    )
    .bind(message)
    .bind(&id)
    .fetch_one(&app.db)
    .await?;
    app.signal("jobs");
    if state == "done" {
        let _ = fs::remove_dir_all(app.cfg.data.join("staging").join(&id)).await;
    }
    sqlx::query("DELETE FROM jobs WHERE state='done' AND updated<unixepoch()-2592000")
        .execute(&app.db)
        .await?;
    Ok(true)
}

pub async fn recover(app: &App) -> anyhow::Result<()> {
    library::sweep(app).await?;
    sqlx::query("UPDATE jobs SET state='queued',done=0,failed=0,message='' WHERE state='running'")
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
    let mut last = Instant::now();
    let mut startup = true;
    loop {
        match next(&app).await {
            Ok(true) => continue,
            Ok(false) => {}
            Err(e) => {
                tracing::error!(%e,"Job runner error");
                let _ = sqlx::query(
                    "UPDATE jobs SET state='failed',message='internal' WHERE state='running'",
                )
                .execute(&app.db)
                .await;
                app.signal("jobs");
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
        let interval = app.snapshot.load().site.scan_minutes;
        if interval > 0
            && (startup || last.elapsed() >= Duration::from_secs(u64::from(interval) * 60))
            && auth::initialized(&app.db).await.unwrap_or(false)
        {
            let _ = sync(State(app.clone())).await;
            last = Instant::now();
        }
        startup = false;
        tokio::select! {
            _ = app.work.notified() => {},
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
            post(upload).layer(DefaultBodyLimit::max(
                max_bytes.saturating_mul(8).saturating_add(1024 * 1024),
            )),
        )
        .route("/uploads/{id}", get(upload_status))
        .route("/sync", post(sync))
        .route("/jobs", get(list))
        .route("/jobs/{id}/retry", post(retry))
        .route("/jobs/{id}", delete(discard))
        .route("/events", get(events))
}
