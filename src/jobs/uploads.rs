use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json,
    extract::{Multipart, Path, State},
    http::StatusCode,
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqliteConnection, SqlitePool, types::Json as DbJson};

use super::{Work, reason};
use crate::{
    App,
    error::{Error, Result},
    id,
    library::{Library, Original, Upload},
    storage::{Source, is_image, is_video, original_key, safe_key},
};

// Until the entire multipart form (including any trailing fields) is valid,
// objects have private, opaque names on the selected backend. This guard also
// releases completed parts if the client disconnects in the middle of a Live Photo.
struct Incoming {
    db: SqlitePool,
    id: String,
    source: Arc<Source>,
    count: usize,
    writer: Option<opendal::Writer>,
}

impl Drop for Incoming {
    fn drop(&mut self) {
        if self.count > 0 {
            let db = self.db.clone();
            let (source, id, count) = (self.source.clone(), self.id.clone(), self.count);
            let writer = self.writer.take();
            tokio::spawn(async move {
                // A disconnected client can drop the handler mid-write,
                // including an in-progress multipart upload to object storage.
                if let Some(mut out) = writer {
                    let _ = out.abort().await;
                }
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
    remove(db, source, id, file.idx as usize).await;
    if let Some(idx) = file.video_idx {
        remove(db, source, id, idx as usize).await;
    }
}

pub(super) struct Incomplete {
    photo_id: String,
    stamps: Vec<(String, Option<String>)>,
    owned: Option<String>,
}

fn storage_failed(error: anyhow::Error) -> Error {
    tracing::warn!(%error, "Could not check interrupted upload");
    Error(StatusCode::BAD_GATEWAY, "storage_failed")
}

// A failed status update can leave a complete original. Keep it registered
// for a later upload. An incomplete pair has at most one member we own.
pub(super) async fn incomplete(app: &App, source: &Source, job: &str) -> Result<Vec<Incomplete>> {
    let originals: Vec<Original> = sqlx::query_as(
        "SELECT DISTINCT r.id AS photo_id,r.key,r.video,r.checksum,r.video_checksum,f.original_name
         FROM job_files f JOIN jobs j ON j.id=f.job_id
         JOIN retained_originals r ON r.id=f.photo_id AND r.source=j.source
         WHERE j.id=? AND j.source=? AND j.kind='upload' AND j.state='failed'
           AND f.state NOT IN ('stored','done')",
    )
    .bind(job)
    .bind(&source.id)
    .fetch_all(&app.db)
    .await?;
    let mut partials = vec![];
    for original in originals {
        let mut stamps = vec![];
        let mut owned = vec![];
        for (key, expected) in std::iter::once((original.key, original.checksum))
            .chain(original.video.map(|v| (v, original.video_checksum)))
        {
            let before = source.original_stamp(&key).await.map_err(storage_failed)?;
            if before.is_some() && source.checksum(&key).await.map_err(storage_failed)? == expected
            {
                owned.push(key.clone());
            }
            stamps.push((key, before));
        }
        if owned.len() != stamps.len() {
            partials.push(Incomplete {
                photo_id: original.photo_id,
                stamps,
                owned: owned.pop(),
            });
        }
    }
    Ok(partials)
}

impl Incomplete {
    // Called under the same lock as retry, duplicate lookup and publication.
    // Another job may have claimed or published this exact pair while we read it.
    pub(super) async fn discard(self, app: &App, source: &Source, job: &str) -> Result<()> {
        let exclusive: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM retained_originals r
             JOIN job_files f ON f.photo_id=r.id JOIN jobs j ON j.id=f.job_id AND j.source=r.source
             WHERE r.id=? AND r.source=? AND j.id=? AND j.kind='upload' AND j.state='failed'
               AND f.state NOT IN ('stored','done')
               AND NOT EXISTS(SELECT 1 FROM photos WHERE id=r.id)
               AND NOT EXISTS(SELECT 1 FROM job_files other WHERE other.photo_id=r.id
                   AND other.duplicate=0 AND other.job_id!=j.id AND other.state!='done'))",
        )
        .bind(&self.photo_id)
        .bind(&source.id)
        .bind(job)
        .fetch_one(&app.db)
        .await?;
        if !exclusive {
            return Ok(());
        }
        for (key, before) in self.stamps {
            if source.original_stamp(&key).await.map_err(storage_failed)? != before {
                return Err(Error::conflict("changed"));
            }
        }
        if let Some(key) = self.owned {
            source.op.delete(&key).await?;
        }
        sqlx::query("DELETE FROM retained_originals WHERE source=? AND id=?")
            .bind(&source.id)
            .bind(&self.photo_id)
            .execute(&app.db)
            .await?;
        Ok(())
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

#[derive(serde::Deserialize)]
struct Batch {
    id: String,
    index: u8,
    source: String,
}

struct Part {
    idx: i64,
    name: String,
    checksum: String,
}

impl Incoming {
    async fn receive(
        &mut self,
        mut field: axum::extract::multipart::Field<'_>,
        name: String,
        limit: usize,
    ) -> Result<Part> {
        let idx = self.count;
        track(&self.db, &self.source, &self.id, idx).await?;
        self.count += 1;
        let out = self.writer.insert(
            self.source
                .upload_writer(&self.id, idx, &name)
                .await
                .map_err(|e| Error(StatusCode::BAD_GATEWAY, reason(&e)))?,
        );
        let mut digest = Sha256::new();
        let mut count = 0;
        while let Some(part) = field
            .chunk()
            .await
            .map_err(|_| Error::input("bad_upload"))?
        {
            count += part.len();
            if count > limit {
                return Err(Error(StatusCode::PAYLOAD_TOO_LARGE, "file_too_large"));
            }
            digest.update(&part);
            out.write(part).await?;
        }
        if count == 0 {
            return Err(Error::input("bad_upload"));
        }
        out.close().await?;
        self.writer = None;
        Ok(Part {
            idx: idx as i64,
            name,
            checksum: hex::encode(digest.finalize()),
        })
    }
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
        writer: None,
    };
    let invalid = || Error::input("bad_upload");
    let mut image = None;
    let mut video = None;
    let mut tags = None;
    let mut batch = None;
    while let Some(mut field) = form.next_field().await.map_err(|_| invalid())? {
        match field.name() {
            Some("tags" | "batch") => {
                let mut value = Vec::new();
                while let Some(part) = field.chunk().await.map_err(|_| invalid())? {
                    if value.len() + part.len() > 32768 {
                        return Err(invalid());
                    }
                    value.extend_from_slice(&part);
                }
                match field.name() {
                    Some("tags") if tags.is_none() => {
                        let mut names = serde_json::from_slice(&value).map_err(|_| invalid())?;
                        crate::tags::normalize(&mut names)?;
                        tags = Some(names);
                    }
                    Some("batch") if batch.is_none() => {
                        let b: Batch = serde_json::from_slice(&value).map_err(|_| invalid())?;
                        if !crate::storage::valid_id(&b.id) || b.index >= 200 {
                            return Err(invalid());
                        }
                        if b.source != incoming.source.id {
                            return Err(Error::conflict("source_changed"));
                        }
                        batch = Some(b);
                    }
                    _ => return Err(invalid()),
                }
            }
            Some("files") => {
                let name = field.file_name().ok_or_else(invalid)?.to_owned();
                if !safe_key(&name) || name.contains('/') || !(is_image(&name) || is_video(&name)) {
                    return Err(Error::input("bad_filename"));
                }
                let slot = if is_video(&name) {
                    &mut video
                } else {
                    &mut image
                };
                if slot.is_some() {
                    return Err(invalid());
                }
                *slot = Some(incoming.receive(field, name, app.cfg.max_bytes).await?);
            }
            _ => return Err(invalid()),
        }
    }
    let image = image.ok_or(Error::input("unpaired_video"))?;
    if let Some(v) = &video
        && v.name.rsplit_once('.').map(|s| s.0) != image.name.rsplit_once('.').map(|s| s.0)
    {
        return Err(Error::input("unpaired_video"));
    }
    // A cancelled HTTP response must not run the guard after the queue owns
    // these objects. Finish the short handoff even if the client disconnects.
    tokio::spawn(async move {
        let _lock = app.writer.lock().await;
        let source = &incoming.source.id;
        if app.snapshot.load().source.id != *source {
            return Err(Error::conflict("source_changed"));
        }
        let video_checksum = video.as_ref().map_or("", |v| v.checksum.as_str());
        let (batch, position) = batch
            .as_ref()
            .map_or((incoming.id.as_str(), 0), |b| (b.id.as_str(), b.index));
        let mut tx = app.db.begin_with("BEGIN IMMEDIATE").await?;
        // A response can be lost after acceptance. A retry of the same slot
        // returns the original job and drops only the new staging objects.
        let existing: Option<(String, String, String)> = sqlx::query_as(
            "SELECT j.id,f.checksum,f.video_checksum FROM jobs j JOIN job_files f ON f.job_id=j.id
             WHERE j.source=? AND j.batch_id=? AND j.kind='upload' AND j.position=?",
        )
        .bind(source)
        .bind(batch)
        .bind(position)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((job, sum, movie)) = existing {
            if sum != image.checksum || movie != video_checksum {
                return Err(Error::conflict("bad_upload"));
            }
            return Ok((StatusCode::ACCEPTED, Json(json!({"id":job}))));
        }
        sqlx::query(
            "INSERT INTO jobs(id,source,kind,total,payload,batch_id,position)
                     VALUES(?,?,'upload',1,?,?,?)",
        )
        .bind(&incoming.id)
        .bind(source)
        .bind(DbJson(Work::Upload))
        .bind(batch)
        .bind(position)
        .execute(&mut *tx)
        .await?;
        let photo_id = id();
        sqlx::query(
            "INSERT INTO job_files(job_id,idx,key,video,video_idx,original_name,
             photo_id,checksum,video_checksum,tags) VALUES(?,?,?,?,?,?,?,?,?,?)",
        )
        .bind(&incoming.id)
        .bind(image.idx)
        .bind(original_key(&photo_id, &image.name))
        .bind(video.as_ref().map(|v| original_key(&photo_id, &v.name)))
        .bind(video.as_ref().map(|v| v.idx))
        .bind(&image.name)
        .bind(&photo_id)
        .bind(&image.checksum)
        .bind(video_checksum)
        .bind(DbJson(tags.unwrap_or_default()))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        incoming.count = 0;
        app.uploads.notify_one();
        app.signal("jobs");
        Ok((StatusCode::ACCEPTED, Json(json!({"id":incoming.id}))))
    })
    .await
    .map_err(Error::internal)?
}

pub(super) async fn unfinished(app: &App, id: &str) -> Result<Option<Upload>> {
    Ok(
        sqlx::query_as("SELECT * FROM job_files WHERE job_id=? AND state NOT IN ('stored','done')")
            .bind(id)
            .fetch_optional(&app.db)
            .await?,
    )
}

async fn stage(app: &App, id: &str, state: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE job_files SET state=?,updated=unixepoch() WHERE job_id=?")
        .bind(state)
        .bind(id)
        .execute(&app.db)
        .await?;
    app.signal("jobs");
    Ok(())
}

#[derive(FromRow)]
struct Pending {
    job_id: String,
    failed: bool,
    original_name: String,
    #[sqlx(flatten)]
    target: Indexed,
}

#[derive(FromRow)]
struct Indexed {
    id: String,
    key: String,
    video: Option<String>,
    #[sqlx(default)]
    stamp: Option<String>,
}

impl Indexed {
    async fn reserve(&self, app: &App, job: &str, file: &mut Upload) -> anyhow::Result<()> {
        sqlx::query("UPDATE job_files SET photo_id=?,key=?,video=? WHERE job_id=?")
            .bind(&self.id)
            .bind(&self.key)
            .bind(&self.video)
            .bind(job)
            .execute(&app.db)
            .await?;
        file.original.photo_id.clone_from(&self.id);
        file.original.key.clone_from(&self.key);
        file.original.video.clone_from(&self.video);
        Ok(())
    }
}

async fn selected_tags(db: &mut SqliteConnection, job: &str) -> anyhow::Result<Vec<String>> {
    let DbJson(names) = sqlx::query_scalar("SELECT tags FROM job_files WHERE job_id=?")
        .bind(job)
        .fetch_one(db)
        .await?;
    Ok(names)
}

async fn pending(app: &App, source: &Source, file: &Upload) -> sqlx::Result<Option<Pending>> {
    sqlx::query_as(
        "SELECT f.job_id,j.state='failed' AS failed,f.original_name,f.photo_id AS id,f.key,f.video
         FROM job_files f JOIN jobs j ON j.id=f.job_id
         WHERE j.source=? AND f.checksum=? AND f.video_checksum=? AND f.state!='done'
         AND j.kind='process' LIMIT 1",
    )
    .bind(&source.id)
    .bind(&file.original.checksum)
    .bind(&file.original.video_checksum)
    .fetch_optional(&app.db)
    .await
}

// One ordered storage worker checks both the processing queue and the
// library. Indexing moves the original between them in one transaction.
async fn duplicate(
    app: &App,
    lib: &Library<'_>,
    source: &Source,
    job: &str,
    file: &mut Upload,
) -> anyhow::Result<bool> {
    let mut writer = app.writer.lock().await;
    let mut owner = pending(app, source, file).await?;
    if let Some(other) = &owner
        && other.failed
    {
        // A replacement upload can supply a missing original or the correct
        // filename for decoding. Check both originals before releasing it.
        other.target.reserve(app, job, file).await?;
        drop(writer);
        lib.store_upload(job, file).await?;
        writer = app.writer.lock().await;
        // The owner may have been retried, published or dismissed meanwhile.
        owner = pending(app, source, file).await?;
    }
    let (target, processor, added, mut tx) = if let Some(other) = owner {
        let mut tx = app.db.begin_with("BEGIN IMMEDIATE").await?;
        let mut names = selected_tags(&mut tx, &other.job_id).await?;
        let initial = names.len();
        for name in selected_tags(&mut tx, job).await? {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        anyhow::ensure!(names.len() <= crate::tags::LIMIT, "bad_tags");
        let added = names.len() - initial;
        if added > 0 {
            sqlx::query("UPDATE job_files SET tags=? WHERE job_id=?")
                .bind(DbJson(names))
                .bind(&other.job_id)
                .execute(&mut *tx)
                .await?;
        }
        if other.failed {
            let name = if crate::storage::extension(&other.original_name)
                != crate::storage::extension(&file.original.original_name)
            {
                &file.original.original_name
            } else {
                &other.original_name
            };
            sqlx::query(
                "UPDATE job_files SET original_name=coalesce((SELECT original_name FROM photos
                 WHERE id=job_files.photo_id),?) WHERE job_id=?",
            )
            .bind(name)
            .bind(&other.job_id)
            .execute(&mut *tx)
            .await?;
            super::requeue(&mut tx, &source.id, &other.job_id).await?;
        }
        (other.target.id, Some(other.job_id), added as i64, tx)
    } else {
        let matched: Option<Indexed> = sqlx::query_as(
            "SELECT id,key,video,CASE WHEN status!='missing' THEN stamp END AS stamp
             FROM photos WHERE source=?1 AND checksum=?2 AND video_checksum=?3
             UNION ALL
             SELECT id,key,video,NULL FROM retained_originals
             WHERE source=?1 AND checksum=?2 AND video_checksum=?3 LIMIT 1",
        )
        .bind(&source.id)
        .bind(&file.original.checksum)
        .bind(&file.original.video_checksum)
        .fetch_optional(&app.db)
        .await?;
        let Some(old) = matched else { return Ok(false) };
        let Some(previous) = &old.stamp else {
            old.reserve(app, job, file).await?;
            return Ok(false);
        };
        drop(writer);
        let (stamp, _) = lib.metadata(&old.key, old.video.as_deref()).await?;
        anyhow::ensure!(stamp == *previous, "Object changed since indexing");
        writer = app.writer.lock().await;
        let mut tx = app.db.begin_with("BEGIN IMMEDIATE").await?;
        let current: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM photos WHERE id=? AND stamp=?)")
                .bind(&old.id)
                .bind(stamp)
                .fetch_one(&mut *tx)
                .await?;
        anyhow::ensure!(current, "Object changed since indexing");
        let names = selected_tags(&mut tx, job).await?;
        let added =
            crate::tags::add(&mut tx, &source.id, std::slice::from_ref(&old.id), &names).await?;
        (old.id, None, added as i64, tx)
    };
    sqlx::query(
        "UPDATE job_files SET photo_id=?,processor_id=?,duplicate=1,added_tags=?,state='done',
         error=NULL,updated=unixepoch() WHERE job_id=?",
    )
    .bind(&target)
    .bind(&processor)
    .bind(added)
    .bind(job)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if processor.is_none() && added > 0 {
        writer.changed.insert(target);
    }
    Ok(true)
}

pub(super) async fn store(app: &App, lib: &Library<'_>, id: &str) -> anyhow::Result<()> {
    let source = app.snapshot.load().source.clone();
    let Some(mut file) = unfinished(app, id).await? else {
        // A restart can land between committing a duplicate and publication.
        app.writer.lock().await.flush(app).await?;
        return Ok(());
    };
    stage(app, id, "storing").await?;
    let duplicate = duplicate(app, lib, &source, id, &mut file).await?;
    if !duplicate {
        lib.store_upload(id, &file).await?;
        stage(app, id, "stored").await?;
    }
    cleanup(&app.db, &source, id, &file).await;
    if duplicate {
        app.writer.lock().await.flush(app).await?;
    }
    Ok(())
}

// A crash can leave a stored original waiting for this atomic handoff.
pub(super) async fn schedule(tx: &mut SqliteConnection, upload: &str) -> Result<()> {
    let process = id();
    let stored = sqlx::query(
        "UPDATE job_files SET state='done',processor_id=? WHERE job_id=? AND state='stored'",
    )
    .bind(&process)
    .bind(upload)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if stored == 0 {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO jobs(id,source,kind,total,payload,upload_id,batch_id,position)
         SELECT ?,source,'process',1,?,id,batch_id,position FROM jobs WHERE id=?",
    )
    .bind(&process)
    .bind(DbJson(Work::Process))
    .bind(upload)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO job_files(job_id,idx,key,video,video_idx,original_name,photo_id,checksum,video_checksum,tags)
        SELECT ?,idx,key,video,video_idx,
               coalesce((SELECT original_name FROM photos WHERE id=f.photo_id), f.original_name),
               photo_id,checksum,video_checksum,tags
        FROM job_files f WHERE job_id=?",
    )
    .bind(process)
    .bind(upload)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

pub(super) async fn process(app: &App, lib: &Library<'_>, id: &str) -> anyhow::Result<()> {
    let Some(file) = unfinished(app, id).await? else {
        return Ok(());
    };
    stage(app, id, "processing").await?;
    let photo = lib.prepare(&file.original).await?;
    stage(app, id, "saving").await?;
    lib.save(&file.original, photo, Some(id)).await
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FileStatus {
    idx: i64,
    job_id: String,
    name: String,
    photo_id: String,
    added_tags: i64,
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
            "SELECT j.position AS idx,j.id AS job_id,f.original_name AS name,f.photo_id,
             CASE WHEN f.processor_id IS NULL OR p.state='done' THEN f.added_tags ELSE 0 END AS added_tags,
             CASE WHEN j.state='failed' THEN 'failed' WHEN f.duplicate THEN 'duplicate' ELSE f.state END AS state,
             coalesce(f.error,nullif(j.message,'')) AS error,f.updated
             FROM jobs anchor JOIN jobs j ON j.source=anchor.source AND j.kind=anchor.kind
               AND (j.batch_id=anchor.batch_id OR j.id=anchor.id)
             JOIN job_files f ON f.job_id=j.id
             LEFT JOIN jobs p ON f.duplicate AND p.id=f.processor_id
             WHERE anchor.source=? AND anchor.id=? ORDER BY j.position",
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
    idx: i64,
    state: String,
    error: Option<String>,
    photo_id: String,
    duplicate: bool,
    added_tags: i64,
    discarded: bool,
}

// One row per accepted request, following only the exact processor that
// owns it. A later repair of the same photo cannot change a past result.
pub(super) async fn status(State(app): State<App>, Path(id): Path<String>) -> Result<Json<Value>> {
    let source = app.snapshot.load().source.id.clone();
    let files: Vec<Stage> = sqlx::query_as(
        "SELECT j.id AS job_id,j.kind,j.state AS job_state,u.position AS idx,f.state,
                coalesce(f.error,nullif(j.message,'')) AS error,
                d.photo_id,d.duplicate,d.added_tags,
                d.processor_id IS NOT NULL AND p.id IS NULL AS discarded
         FROM jobs u JOIN job_files d ON d.job_id=u.id
         LEFT JOIN jobs p ON p.id=d.processor_id AND p.source=u.source
         JOIN jobs j ON j.id=coalesce(p.id,u.id)
         JOIN job_files f ON f.job_id=j.id
         WHERE u.source=? AND u.batch_id=? AND u.kind='upload'",
    )
    .bind(source)
    .bind(&id)
    .fetch_all(&app.db)
    .await?;
    if files.is_empty() {
        return Err(Error::MISSING);
    }
    let total = files.len();
    let snapshot = app.snapshot.load();
    let state = ["running", "queued", "failed"]
        .into_iter()
        .find(|s| files.iter().any(|f| f.job_state == *s))
        .unwrap_or("done");
    let mut pending = BTreeMap::new();
    let mut results = BTreeMap::new();
    let mut discarded = vec![];
    let mut duplicates = 0;
    let mut added_tags = 0;
    for file in files {
        if file.discarded {
            discarded.push(file.idx);
            continue;
        }
        // Indexing commits before the public snapshot swap.
        let stage = match (file.job_state.as_str(), file.state.as_str()) {
            ("failed", _) => "failed",
            ("running", "done")
                if file.kind == "upload" || snapshot.photo(&file.photo_id).is_err() =>
            {
                "publishing"
            }
            (_, other) => other,
        };
        if stage != "done" {
            pending.insert(
                file.idx,
                json!({"state":stage,"error":file.error,"phase":file.kind,"jobId":file.job_id}),
            );
            continue;
        }
        if file.duplicate {
            duplicates += 1;
            added_tags += file.added_tags;
        }
        results.insert(
            file.idx,
            json!({
                "state": if file.duplicate {"duplicate"} else {"done"},
                "photoId":file.photo_id,"addedTags":file.added_tags
            }),
        );
    }
    Ok(Json(
        json!({"state":state,"discarded":discarded,"pending":pending,"results":results,
        "total":total,"duplicates":duplicates,"addedTags":added_tags}),
    ))
}
