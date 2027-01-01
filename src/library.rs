use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use opendal::Metadata;
use sqlx::{FromRow, types::Json};
use tokio::sync::Mutex;

use crate::{
    App,
    processor::{self, Input, Photo, Processed},
    storage::{Source, extension, stamp},
    tags,
};

#[derive(FromRow)]
pub struct Original {
    pub photo_id: String,
    pub original_name: String,
    pub key: String,
    pub video: Option<String>,
    pub checksum: String,
    pub video_checksum: String,
    #[sqlx(default)]
    stamp: Option<String>,
}

#[derive(FromRow)]
pub struct Upload {
    #[sqlx(flatten)]
    pub original: Original,
    pub idx: i64,
    pub video_idx: Option<i64>,
}

#[derive(FromRow)]
struct Existing {
    id: String,
    key: String,
    video: Option<String>,
    stamp: String,
    status: String,
    revision: String,
}

fn fingerprint(image: &Metadata, video: Option<(&str, &Metadata)>) -> String {
    match video {
        Some((name, m)) => format!("{}|{name}|{}", stamp(image), stamp(m)),
        None => stamp(image),
    }
}

pub struct Library<'a> {
    app: &'a App,
    source: Arc<Source>,
    decoder: Mutex<()>,
}

pub struct Prepared {
    processed: Processed,
    original_stamp: String,
}

impl<'a> Library<'a> {
    pub fn new(app: &'a App, source: Arc<Source>) -> Self {
        Self {
            app,
            source,
            decoder: Mutex::new(()),
        }
    }

    pub async fn originals(&self, ids: &[String]) -> Result<Vec<Original>> {
        Ok(sqlx::query_as(
            "SELECT id AS photo_id,original_name,key,video,checksum,video_checksum,stamp FROM photos
             WHERE source=? AND status!='removed'
             AND (? OR id IN (SELECT value FROM json_each(?))) ORDER BY rowid",
        )
        .bind(&self.source.id)
        .bind(ids.is_empty())
        .bind(Json(ids))
        .fetch_all(&self.app.db)
        .await?)
    }

    pub async fn mark_missing(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut writer = self.app.writer.lock().await;
        sqlx::query(
            "UPDATE photos SET status='missing'
             WHERE source=? AND status='visible' AND id IN (SELECT value FROM json_each(?))",
        )
        .bind(&self.source.id)
        .bind(Json(ids))
        .execute(&self.app.db)
        .await?;
        writer.changed.extend(ids.iter().cloned());
        Ok(())
    }

    async fn existing(&self, key: &str) -> Result<Option<Existing>> {
        Ok(sqlx::query_as(
            "SELECT id,key,video,status,stamp,revision FROM photos WHERE source=? AND key=?",
        )
        .bind(&self.source.id)
        .bind(key)
        .fetch_optional(&self.app.db)
        .await?)
    }

    pub async fn metadata(&self, key: &str, live: Option<&str>) -> Result<(String, String)> {
        self.source.guard(key).await?;
        let meta = self.source.op.stat(key).await?;
        let video = if let Some(v) = live {
            self.source.guard(v).await?;
            Some((v, self.source.op.stat(v).await?))
        } else {
            None
        };
        let changed = meta
            .last_modified()
            .map(|t| t.to_string())
            .unwrap_or_else(|| Timestamp::now().to_string());
        Ok((
            fingerprint(&meta, video.as_ref().map(|(k, m)| (*k, m))),
            changed,
        ))
    }

    pub async fn save(
        &self,
        original: &Original,
        prepared: Prepared,
        job: Option<&str>,
    ) -> Result<()> {
        let Prepared {
            processed:
                Processed {
                    photo,
                    revision: rev,
                    thumb,
                    card,
                },
            original_stamp,
        } = prepared;
        sqlx::query("INSERT INTO preview_revisions(source,revision) VALUES(?,?)")
            .bind(&self.source.id)
            .bind(&rev)
            .execute(&self.app.db)
            .await?;
        // Never hold the library write lock across object uploads. Publish
        // only after both objects are available and the original is unchanged.
        let result = async {
            self.source.put_derivative(&rev, "thumb.jpg", thumb).await?;
            self.source.put_derivative(&rev, "og.jpg", card).await?;
            self.index(original, photo, &rev, &original_stamp, job)
                .await
        }
        .await;
        if result.is_err() {
            remove_derivatives(self.app, &self.source, &rev).await;
        }
        result
    }

    async fn index(
        &self,
        original: &Original,
        mut photo: Photo,
        revision: &str,
        before: &str,
        job: Option<&str>,
    ) -> Result<()> {
        let (fingerprint, modified) = self
            .metadata(&original.key, original.video.as_deref())
            .await?;
        ensure!(before == fingerprint, "Object changed during processing");
        if photo.date_taken == photo.last_modified {
            photo.date_taken.clone_from(&modified);
        }
        photo.last_modified = modified;
        let mut writer = self.app.writer.lock().await;
        let previous = self.existing(&original.key).await?;
        if let Some(p) = &previous {
            ensure!(p.status != "removed", "Photo was removed");
            ensure!(p.id == photo.id, "File already exists");
        }
        let mut tx = self.app.db.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "INSERT INTO photos(id,source,key,original_name,video,video_checksum,stamp,revision,item)
             VALUES(?,?,?,?,?,?,?,?,json_remove(?,'$.tags'))
             ON CONFLICT(source,key) DO UPDATE SET
               stamp=excluded.stamp,revision=excluded.revision,item=excluded.item,status='visible'",
        )
        .bind(&photo.id)
        .bind(&self.source.id)
        .bind(&original.key)
        .bind(&original.original_name)
        .bind(&original.video)
        .bind(&original.video_checksum)
        .bind(fingerprint)
        .bind(revision)
        .bind(Json(&photo))
        .execute(&mut *tx)
        .await?;
        if let Some(job) = job {
            sqlx::query("DELETE FROM retained_originals WHERE id=?")
                .bind(&photo.id)
                .execute(&mut *tx)
                .await?;
            // A second upload may have added tags while the decoder was busy.
            // Read them at publication, and finish this file in the same commit.
            let Json(mut names): Json<Vec<String>> = sqlx::query_scalar(
                "UPDATE job_files SET state='done',error=NULL,updated=unixepoch(),photo_id=?
                 WHERE job_id=? RETURNING tags",
            )
            .bind(&photo.id)
            .bind(job)
            .fetch_one(&mut *tx)
            .await?;
            if previous.is_none() {
                let mut keywords: Vec<_> = photo
                    .keywords
                    .iter()
                    .filter(|s| tags::valid(s) && !names.contains(s))
                    .take(tags::LIMIT.saturating_sub(names.len()))
                    .cloned()
                    .collect();
                keywords.append(&mut names);
                names = keywords;
            }
            tags::add(
                &mut tx,
                &self.source.id,
                std::slice::from_ref(&photo.id),
                &names,
            )
            .await?;
        }
        tx.commit().await?;
        if let Some(old) = previous {
            writer.retired.push(old.revision);
        }
        writer.changed.insert(photo.id);
        Ok(())
    }

    pub async fn prepare(&self, original: &Original) -> Result<Prepared> {
        let key = &original.key;
        let live = original.video.as_deref();
        let (stamp, modified) = self.metadata(key, live).await?;
        // Only a previously indexed, unchanged companion is trusted. Processing
        // jobs (including retries) have the upload digest but no trusted stamp.
        if let Some(video) = live
            && original.stamp.as_deref().is_none_or(|previous| {
                previous.split_once('|').map(|p| p.1) != stamp.split_once('|').map(|p| p.1)
            })
        {
            let digest = self.source.checksum(video).await?;
            ensure!(
                original.video_checksum == digest,
                "Video changed since indexing"
            );
        }
        // A remote source needs a seekable input only while the decoders
        // and ExifTool are running. Retrying always reopens the original.
        let tmp;
        let file = if let Some(path) = self.source.local_path(key) {
            path
        } else {
            tmp = tempfile::tempdir_in(self.app.cfg.data.join("staging"))?;
            let path = tmp
                .path()
                .join(format!("image.{}", extension(&original.original_name)));
            self.source
                .download(key, &path, self.app.cfg.max_bytes)
                .await?;
            path
        };
        let site = self.app.snapshot.load().site.clone();
        let processed = processor::process(
            &self.app.cfg,
            &site,
            &self.decoder,
            Input {
                file: &file,
                name: &original.original_name,
                expected_digest: &original.checksum,
                id: &original.photo_id,
                modified: &modified,
                live_key: live,
            },
        )
        .await?;
        Ok(Prepared {
            processed,
            original_stamp: stamp,
        })
    }

    pub async fn store_upload(&self, job: &str, entry: &Upload) -> Result<()> {
        let original = &entry.original;
        let existing = self.existing(&original.key).await?;
        ensure!(
            !existing.as_ref().is_some_and(|p| p.status == "removed"),
            "Photo was removed"
        );
        let mut missing = vec![];
        for (key, idx) in std::iter::once((&original.key, entry.idx))
            .chain(original.video.as_ref().zip(entry.video_idx))
        {
            let idx = idx as usize;
            if !self.source.check_upload(job, idx, key).await? {
                missing.push((key, idx));
            }
        }
        // Reserve the pair before the first write. The reservation outlives
        // the job and is retired in the same transaction that indexes it.
        // A repair already has a durable owner in photos.
        if existing.is_none() {
            sqlx::query(
                "INSERT INTO retained_originals(id,source,checksum,video_checksum,key,video)
                 VALUES(?,?,?,?,?,?) ON CONFLICT(id) DO NOTHING",
            )
            .bind(&original.photo_id)
            .bind(&self.source.id)
            .bind(&original.checksum)
            .bind(&original.video_checksum)
            .bind(&original.key)
            .bind(&original.video)
            .execute(&self.app.db)
            .await?;
        }
        for (key, idx) in missing {
            self.source.commit_upload(job, idx, key).await?;
        }
        Ok(())
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        // A failed job may be retried after the owner has restored the photo.
        // Serialize the final status check and deletion with restore operations.
        let mut writer = self.app.writer.lock().await;
        let Some(old): Option<Existing> = sqlx::query_as(
            "SELECT id,key,video,stamp,status,revision FROM photos WHERE source=? AND id=?",
        )
        .bind(&self.source.id)
        .bind(id)
        .fetch_optional(&self.app.db)
        .await?
        else {
            return Ok(());
        };
        ensure!(old.status != "visible", "Photo is published");
        // Repairs use this row as the owner of their destination. The upload
        // worker releases the writer lock between choosing it and writing it.
        let repairing: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM job_files f JOIN jobs j ON j.id=f.job_id
             WHERE f.photo_id=? AND f.duplicate=0 AND f.state!='done'
               AND j.state IN ('queued','running') AND j.kind IN ('upload','process'))",
        )
        .bind(id)
        .fetch_one(&self.app.db)
        .await?;
        ensure!(!repairing, "Upload pending");
        // Either member of a Live Photo may already be missing. Check every
        // remaining object before deleting either one.
        let mut image_stamp = old.stamp.as_str();
        let mut delete_video = None;
        if let Some(video) = old.video.as_deref() {
            let (image, movie) = old
                .stamp
                .split_once(&format!("|{video}|"))
                .context("Object changed since indexing")?;
            image_stamp = image;
            let shared: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM photos WHERE source=? AND id!=?
                 AND video=?)",
            )
            .bind(&self.source.id)
            .bind(id)
            .bind(video)
            .fetch_one(&self.app.db)
            .await?;
            if !shared && let Some(current) = self.source.original_stamp(video).await? {
                ensure!(current == movie, "Video changed since indexing");
                delete_video = Some(video);
            }
        }
        if let Some(current) = self.source.original_stamp(&old.key).await? {
            ensure!(current == image_stamp, "Object changed since indexing");
            self.source.op.delete(&old.key).await?;
        }
        if let Some(video) = delete_video {
            self.source.op.delete(video).await?;
        }
        sqlx::query("DELETE FROM photos WHERE id=?")
            .bind(id)
            .execute(&self.app.db)
            .await?;
        writer.retired.push(old.revision);
        writer.changed.insert(id.to_owned());
        Ok(())
    }
}

async fn remove_derivatives(app: &App, source: &Source, rev: &str) {
    let mut removed = true;
    for file in ["thumb.jpg", "og.jpg"] {
        let cleanup = async {
            let key = source.derivative_key(rev, file).await?;
            source.op.delete(&key).await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(e) = cleanup {
            removed = false;
            tracing::warn!(%e, "Derivative cleanup failed");
        }
    }
    if removed
        && let Err(error) =
            sqlx::query("DELETE FROM preview_revisions WHERE source=? AND revision=?")
                .bind(&source.id)
                .bind(rev)
                .execute(&app.db)
                .await
    {
        tracing::warn!(%error, "Could not clear preview record");
    }
}

// Each processing pass creates a unique immutable revision. Publish the new
// snapshot before removing superseded files, and release the lock before I/O.
pub async fn publish(app: &App) -> crate::error::Result<()> {
    let (source, retired) = {
        let mut writer = app.writer.lock().await;
        writer.flush(app).await?;
        (
            app.snapshot.load().source.clone(),
            std::mem::take(&mut writer.retired),
        )
    };
    for rev in retired {
        remove_derivatives(app, &source, &rev).await;
    }
    Ok(())
}

// Recover interrupted publications without listing the storage backend.
pub async fn sweep(app: &App) -> Result<()> {
    let source = app.snapshot.load().source.clone();
    let stale: Vec<String> = sqlx::query_scalar(
        "SELECT revision FROM preview_revisions WHERE source=?1
         EXCEPT SELECT revision FROM photos WHERE source=?1",
    )
    .bind(&source.id)
    .fetch_all(&app.db)
    .await?;
    for rev in stale {
        remove_derivatives(app, &source, &rev).await;
    }
    Ok(())
}
