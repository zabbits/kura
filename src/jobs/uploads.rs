use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json,
    extract::{Multipart, Path, State},
    http::StatusCode,
};
use futures_util::{StreamExt, stream};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, SqliteConnection, SqlitePool, types::Json as DbJson};

use super::{IN_FLIGHT, Progress, Work, reason, tags_ok};
use crate::{
    App,
    error::{Error, Result},
    id,
    library::{self, Library, Upload},
    storage::{Source, is_image, is_video, safe_key},
};

// Until the entire multipart form (including any trailing fields) is valid,
// objects have private, opaque names on the selected backend. This guard also
// releases completed parts if the client disconnects in the middle of a batch.
struct Incoming {
    db: SqlitePool,
    id: String,
    source: Arc<Source>,
    count: usize,
}

impl Drop for Incoming {
    fn drop(&mut self) {
        if self.count > 0 {
            let db = self.db.clone();
            let (source, id, count) = (self.source.clone(), self.id.clone(), self.count);
            tokio::spawn(async move {
                for idx in 0..count {
                    remove(&db, &source, &id, idx).await;
                }
            });
        }
    }
}

async fn track(db: &SqlitePool, source: &Source, id: &str, idx: usize) -> Result<()> {
    sqlx::query("INSERT OR IGNORE INTO incoming_files(source,batch,idx) VALUES(?,?,?)")
        .bind(&source.id)
        .bind(id)
        .bind(idx as i64)
        .execute(db)
        .await?;
    Ok(())
}

async fn remove(db: &SqlitePool, source: &Source, id: &str, idx: usize) {
    if let Err(error) = source.remove_upload(id, idx).await {
        tracing::warn!(job=id, idx, %error, "Could not remove incoming file");
        return;
    }
    if let Err(error) =
        sqlx::query("DELETE FROM incoming_files WHERE source=? AND batch=? AND idx=?")
            .bind(&source.id)
            .bind(id)
            .bind(idx as i64)
            .execute(db)
            .await
    {
        tracing::warn!(job=id, idx, %error, "Could not clear incoming file record");
    }
}

pub(super) async fn cleanup(db: &SqlitePool, source: &Source, id: &str, file: &Upload) {
    remove(db, source, id, file.index).await;
    if let Some((_, idx)) = file.video {
        remove(db, source, id, idx).await;
    }
}

// Run before opening the listener so no requests are between receipt and enqueue.
pub(super) async fn sweep(app: &App) -> Result<()> {
    let source = app.snapshot.load().source.clone();
    let stale: Vec<(String, i64)> = sqlx::query_as(
        "SELECT batch,idx FROM incoming_files i WHERE source=? AND NOT EXISTS(
            SELECT 1 FROM job_files f WHERE f.job_id=i.batch AND (f.idx=i.idx OR f.video_idx=i.idx)
                AND f.state NOT IN ('stored','done'))",
    )
    .bind(&source.id)
    .fetch_all(&app.db)
    .await?;
    for (id, idx) in stale {
        remove(&app.db, &source, &id, idx as usize).await;
    }
    Ok(())
}

pub(super) async fn upload(
    State(app): State<App>,
    mut form: Multipart,
) -> Result<(StatusCode, Json<Value>)> {
    let mut incoming = Incoming {
        db: app.db.clone(),
        id: id(),
        source: app.snapshot.load().source.clone(),
        count: 0,
    };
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
                track(&app.db, &incoming.source, &incoming.id, names.len()).await?;
                incoming.count += 1;
                let mut out = incoming
                    .source
                    .upload_writer(&incoming.id, names.len(), &name)
                    .await
                    .map_err(|e| Error(StatusCode::BAD_GATEWAY, reason(&e)))?;
                let result = async {
                    let mut count = 0;
                    while let Some(part) = field.chunk().await.map_err(|_| invalid())? {
                        count += part.len();
                        if count > app.cfg.max_bytes {
                            return Err(Error(StatusCode::PAYLOAD_TOO_LARGE, "file_too_large"));
                        }
                        out.write(part).await?;
                    }
                    if count == 0 {
                        return Err(invalid());
                    }
                    out.close().await?;
                    Ok(())
                }
                .await;
                if let Err(e) = result {
                    let _ = out.abort().await;
                    return Err(e);
                }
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
    // A cancelled HTTP response must not run the guard after the queue owns
    // these objects. Finish the short handoff even if the client disconnects.
    tokio::spawn(async move {
        let _lock = app.writer.lock().await;
        if app.snapshot.load().source.id != incoming.source.id {
            return Err(Error::conflict("source_changed"));
        }
        let mut tx = app.db.begin().await?;
        sqlx::query("INSERT INTO jobs(id,source,kind,total,payload) VALUES(?,?,'upload',?,?)")
            .bind(&incoming.id)
            .bind(&incoming.source.id)
            .bind(files.len() as i64)
            .bind(DbJson(Work::Upload { tags }))
            .execute(&mut *tx)
            .await?;
        for file in files {
            sqlx::query("INSERT INTO job_files(job_id,idx,key,video,video_idx) VALUES(?,?,?,?,?)")
                .bind(&incoming.id)
                .bind(file.index as i64)
                .bind(file.key)
                .bind(file.video.as_ref().map(|(key, _)| key))
                .bind(file.video.as_ref().map(|(_, i)| *i as i64))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        incoming.count = 0;
        app.uploads.notify_one();
        app.signal("jobs");
        Ok((StatusCode::ACCEPTED, Json(json!({"id":incoming.id}))))
    })
    .await
    .map_err(Error::internal)?
}

pub(super) async fn unfinished(app: &App, id: &str) -> Result<Vec<Upload>> {
    let rows = sqlx::query_as::<_, (String, i64, Option<String>, Option<i64>)>(
        "SELECT key,idx,video,video_idx FROM job_files
         WHERE job_id=? AND state NOT IN ('stored','done') ORDER BY idx",
    )
    .bind(id)
    .fetch_all(&app.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(key, idx, video, video_idx)| Upload {
            key,
            index: idx as usize,
            video: video.zip(video_idx).map(|(key, i)| (key, i as usize)),
        })
        .collect())
}

async fn stage(app: &App, id: &str, file: &Upload, state: &str, error: Option<&str>) -> Result<()> {
    sqlx::query(
        "UPDATE job_files SET state=?,error=?,updated=unixepoch() WHERE job_id=? AND idx=?",
    )
    .bind(state)
    .bind(error)
    .bind(id)
    .bind(file.index as i64)
    .execute(&app.db)
    .await?;
    Ok(())
}

async fn finish(
    progress: &mut Progress<'_>,
    file: &Upload,
    state: &str,
    result: anyhow::Result<()>,
) -> Result<()> {
    let error = result.as_ref().err().map(reason);
    let state = if error.is_some() { "failed" } else { state };
    stage(progress.app, progress.id, file, state, error).await?;
    if error.is_none() {
        tracing::info!(job=progress.id, file=%file.key, state, "Photo operation completed");
    }
    progress.tick(&file.key, result).await
}

pub(super) async fn store(app: &App, lib: &Library<'_>, id: &str) -> anyhow::Result<()> {
    let source = app.snapshot.load().source.clone();
    let dir = app.cfg.data.join("staging").join(id);
    let legacy = tokio::fs::try_exists(&dir).await?.then_some(dir.as_path());
    let files = unfinished(app, id).await?;
    let mut progress = Progress::resume(app, id, files.len()).await?;
    // The storage queue must never publish the processor's partial snapshot.
    progress.last_publish = None;
    for file in files {
        stage(app, id, &file, "storing", None).await?;
        if legacy.is_some() {
            track(&app.db, &source, id, file.index).await?;
            if let Some((_, idx)) = file.video {
                track(&app.db, &source, id, idx).await?;
            }
        }
        let result = lib.store_upload(id, &file, legacy).await;
        let stored = result.is_ok();
        finish(&mut progress, &file, "stored", result).await?;
        if stored {
            cleanup(&app.db, &source, id, &file).await;
        }
    }
    Ok(())
}

// Committing an upload and scheduling its successfully stored originals is one
// SQLite transaction. "stored" survives a crash before the handoff. "done"
// entries already have a processing job and must never be scheduled twice.
pub(super) async fn schedule(tx: &mut SqliteConnection, upload: &str) -> Result<()> {
    let process = id();
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM job_files WHERE job_id=? AND state='stored'")
            .bind(upload)
            .fetch_one(&mut *tx)
            .await?;
    if count == 0 {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO jobs(id,source,kind,total,payload,upload_id)
        SELECT ?,source,'process',?,json_set(payload,'$.kind','process'),id FROM jobs WHERE id=?",
    )
    .bind(&process)
    .bind(count)
    .bind(upload)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO job_files(job_id,idx,key,video,video_idx)
        SELECT ?,idx,key,video,video_idx FROM job_files WHERE job_id=? AND state='stored'",
    )
    .bind(process)
    .bind(upload)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE job_files SET state='done' WHERE job_id=? AND state='stored'")
        .bind(upload)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

pub(super) async fn process(
    app: &App,
    lib: &Library<'_>,
    id: &str,
    tags: &[String],
) -> anyhow::Result<()> {
    let files = unfinished(app, id).await?;
    let mut progress = Progress::resume(app, id, files.len()).await?;
    let mut prepared = stream::iter(files)
        .map(|file| async move {
            stage(app, id, &file, "processing", None).await?;
            let photo = lib.prepare_uploaded(&file).await;
            Ok::<_, Error>((file, photo))
        })
        .buffered(IN_FLIGHT);
    while let Some(next) = prepared.next().await {
        let (file, photo) = next?;
        let result = match photo {
            Ok(photo) => {
                stage(app, id, &file, "saving", None).await?;
                lib.save(photo, tags).await
            }
            Err(e) => Err(e),
        };
        finish(&mut progress, &file, "done", result).await?;
    }
    Ok(())
}

#[derive(FromRow, Serialize)]
pub(super) struct FileStatus {
    idx: i64,
    key: String,
    state: String,
    error: Option<String>,
    updated: i64,
}

pub(super) async fn details(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<Json<Vec<FileStatus>>> {
    let source = app.snapshot.load().source.id.clone();
    Ok(Json(
        sqlx::query_as(
            "SELECT idx,key,f.state,error,f.updated FROM job_files f JOIN jobs j ON j.id=f.job_id
             WHERE j.source=? AND j.id=? ORDER BY idx",
        )
        .bind(source)
        .bind(id)
        .fetch_all(&app.db)
        .await?,
    ))
}

#[derive(FromRow)]
struct Stage {
    job_id: String,
    kind: String,
    job_state: String,
    message: String,
    idx: Option<i64>,
    state: Option<String>,
    error: Option<String>,
}

// Keep the transfer panel keyed by the original multipart positions, even
// when retries of a partially stored batch have produced several jobs.
pub(super) async fn status(State(app): State<App>, Path(id): Path<String>) -> Result<Json<Value>> {
    let source = app.snapshot.load().source.id.clone();
    let files: Vec<Stage> = sqlx::query_as(
        "SELECT j.id job_id,j.kind,j.state job_state,j.message,f.idx,f.state,f.error
         FROM jobs j LEFT JOIN job_files f ON f.job_id=j.id AND f.state!='done'
         WHERE j.source=? AND ((j.id=? AND j.kind='upload') OR j.upload_id=?)",
    )
    .bind(source)
    .bind(&id)
    .bind(&id)
    .fetch_all(&app.db)
    .await?;
    if files.is_empty() {
        return Err(Error::MISSING);
    }
    let state = ["running", "queued", "failed"]
        .into_iter()
        .find(|s| files.iter().any(|f| f.job_state == *s))
        .unwrap_or("done");
    let mut pending = BTreeMap::new();
    for file in files {
        let Some(idx) = file.idx else { continue };
        let mut stage = file.state.as_deref().unwrap_or("queued");
        let mut error = file.error;
        if file.job_state == "failed" && stage != "stored" {
            stage = "failed";
            if error.is_none() && !file.message.contains('\t') {
                error = Some(file.message);
            }
        }
        pending.insert(
            idx,
            json!({"state":stage,"error":error,"phase":file.kind,"jobId":file.job_id}),
        );
    }
    Ok(Json(json!({"state":state,"pending":pending})))
}
