use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use jiff::Timestamp;
use opendal::Metadata;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{FromRow, types::Json};
use tokio::{fs, sync::Mutex};

use crate::{
    App, id,
    processor::{self, Input, Photo},
    storage::{self, Source, extension, is_image, is_video, stamp},
};

#[derive(Serialize, Deserialize, Clone)]
pub struct Upload {
    pub key: String,
    pub index: usize,
    pub video: Option<(String, usize)>,
}

pub fn pair_uploads(files: Vec<String>) -> Result<Vec<Upload>> {
    let mut videos = HashMap::new();
    let mut photos = vec![];
    for (index, key) in files.into_iter().enumerate() {
        if is_video(&key) {
            ensure!(
                videos
                    .insert(stem(&key).to_string(), (key, index))
                    .is_none(),
                "Duplicate video"
            );
        } else {
            photos.push(Upload {
                key,
                index,
                video: None,
            });
        }
    }
    for photo in &mut photos {
        photo.video = videos.remove(stem(&photo.key));
    }
    ensure!(!photos.is_empty() && videos.is_empty(), "Missing photo");
    Ok(photos)
}

fn stem(key: &str) -> &str {
    key.rsplit_once('.').map_or(key, |(s, _)| s)
}

#[derive(FromRow)]
struct Existing {
    id: String,
    key: String,
    stamp: String,
    status: String,
    #[sqlx(json)]
    item: Photo,
}

pub struct Plan {
    pub imports: Vec<(String, Option<String>)>,
    pub missing: Vec<String>,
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
    photo: Photo,
    cache: tempfile::TempDir,
    original_stamp: Option<String>,
}

impl<'a> Library<'a> {
    pub fn new(app: &'a App, source: Arc<Source>) -> Self {
        Self {
            app,
            source,
            decoder: Mutex::new(()),
        }
    }

    pub async fn plan(&self, rebuild: Option<&[String]>) -> Result<Plan> {
        let inventory = self.source.inventory().await.context("Listing storage")?;
        let videos: BTreeMap<_, _> = inventory
            .iter()
            .filter(|(k, _)| is_video(k))
            .map(|(k, v)| (stem(k), (k.as_str(), v)))
            .collect();
        let rows: Vec<(String, String, String, String)> =
            sqlx::query_as("SELECT id,key,status,stamp FROM photos WHERE source=?")
                .bind(&self.source.id)
                .fetch_all(&self.app.db)
                .await?;
        let existing: HashMap<_, _> = rows
            .into_iter()
            .map(|(id, key, status, stamp)| (key, (id, status, stamp)))
            .collect();
        let mut imports = vec![];
        let mut missing = vec![];
        let filter: HashSet<&String> = rebuild.unwrap_or_default().iter().collect();
        for (key, meta) in &inventory {
            if !is_image(key) {
                continue;
            }
            let video = videos.get(stem(key)).copied();
            if let Some((id, status, old)) = existing.get(key) {
                if status == "removed" {
                    continue;
                }
                if rebuild.is_some() {
                    if !filter.is_empty() && !filter.contains(id) {
                        continue;
                    }
                } else if status == "visible" && *old == fingerprint(meta, video) {
                    continue;
                }
            } else if rebuild.is_some() {
                continue;
            }
            imports.push((key.clone(), video.map(|(k, _)| k.to_owned())));
        }
        // Only reconcile missing files after a *complete* listing. Rebuilding a
        // selection must never modify photos outside that selection.
        if rebuild.is_none() {
            for (key, (id, status, _)) in existing {
                if status == "visible" && !inventory.contains_key(&key) {
                    missing.push(id);
                }
            }
        }
        Ok(Plan { imports, missing })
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
        Ok(
            sqlx::query_as("SELECT id,key,status,stamp,item FROM photos WHERE source=? AND key=?")
                .bind(&self.source.id)
                .bind(key)
                .fetch_optional(&self.app.db)
                .await?,
        )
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

    pub async fn save(&self, prepared: Prepared, tags: &[String]) -> Result<()> {
        let Prepared {
            mut photo,
            cache,
            original_stamp,
        } = prepared;
        let (fingerprint, modified) = self.metadata(&photo.s3_key, photo.live_key()).await?;
        if let Some(before) = original_stamp {
            ensure!(before == fingerprint, "Object changed during processing");
        }
        if photo.date_taken == photo.last_modified {
            photo.date_taken.clone_from(&modified);
        }
        photo.last_modified = modified;
        let dest = self.app.cfg.data.join("cache").join(photo.revision());
        let mut writer = self.app.writer.lock().await;
        let previous = self.existing(&photo.s3_key).await?;
        if previous.as_ref().is_some_and(|p| p.status == "removed") {
            bail!("Photo was removed");
        }
        let mut edits = json!({});
        if !tags.is_empty() {
            let mut combined = if let Some(ref old) = previous {
                sqlx::query_scalar::<_, Json<Vec<String>>>(
                    "SELECT json_extract(json_patch(item,edits),'$.tags') FROM photos WHERE id=?",
                )
                .bind(&old.id)
                .fetch_one(&self.app.db)
                .await?
                .0
            } else {
                photo.tags.clone()
            };
            for name in tags {
                if !combined.contains(name) {
                    combined.push(name.clone());
                }
            }
            edits["tags"] = json!(combined);
        }
        fs::rename(cache.path(), &dest).await?;
        let result = sqlx::query(
            "INSERT INTO photos(id,source,key,stamp,item,edits) VALUES(?,?,?,?,?,?)
             ON CONFLICT(source,key) DO UPDATE SET
               stamp=excluded.stamp,item=excluded.item,
               edits=json_patch(photos.edits,excluded.edits),status='visible'",
        )
        .bind(&photo.id)
        .bind(&self.source.id)
        .bind(&photo.s3_key)
        .bind(fingerprint)
        .bind(Json(&photo))
        .bind(Json(edits))
        .execute(&self.app.db)
        .await;
        if let Err(e) = result {
            let _ = fs::remove_dir_all(dest).await;
            return Err(e.into());
        }
        if let Some(old) = previous {
            writer.retired.push(old.item.revision().to_owned());
        }
        writer.changed.insert(photo.id);
        Ok(())
    }

    pub async fn prepare_import(&self, key: &str, live: Option<&str>) -> Result<Prepared> {
        let (stamp, modified) = self.metadata(key, live).await?;
        let id = sqlx::query_scalar("SELECT id FROM photos WHERE source=? AND key=?")
            .bind(&self.source.id)
            .bind(key)
            .fetch_optional(&self.app.db)
            .await?
            .unwrap_or_else(id);
        let tmp = tempfile::tempdir_in(self.app.cfg.data.join("staging"))?;
        let file = tmp.path().join(format!("image.{}", extension(key)));
        self.source
            .download(key, &file, self.app.cfg.max_bytes)
            .await?;
        let cache = tempfile::tempdir_in(self.app.cfg.data.join("cache"))?;
        let site = self.app.snapshot.load().site.clone();
        let photo = processor::process(
            &self.app.cfg,
            &site,
            &self.decoder,
            Input {
                file: &file,
                key,
                id: &id,
                modified: &modified,
                live_key: live,
                cache: cache.path(),
            },
        )
        .await?;
        Ok(Prepared {
            photo,
            cache,
            original_stamp: Some(stamp),
        })
    }

    pub async fn prepare_upload(&self, dir: &Path, entry: &Upload) -> Result<Prepared> {
        let key = &entry.key;
        let existing = self.existing(key).await?;
        ensure!(
            !existing.as_ref().is_some_and(|p| p.status == "removed"),
            "Photo was removed"
        );
        let id = existing.as_ref().map(|p| p.id.clone()).unwrap_or_else(id);
        let live = entry
            .video
            .as_ref()
            .map(|(k, _)| k.as_str())
            .or_else(|| existing.as_ref()?.item.live_key());
        let file = dir.join(entry.index.to_string());
        let cache = tempfile::tempdir_in(self.app.cfg.data.join("cache"))?;
        let site = self.app.snapshot.load().site.clone();
        let photo = processor::process(
            &self.app.cfg,
            &site,
            &self.decoder,
            Input {
                file: &file,
                key,
                id: &id,
                modified: &Timestamp::now().to_string(),
                live_key: live,
                cache: cache.path(),
            },
        )
        .await?;
        Ok(Prepared {
            photo,
            cache,
            original_stamp: None,
        })
    }

    pub async fn upload(
        &self,
        dir: &Path,
        entry: &Upload,
        prepared: Prepared,
        tags: &[String],
    ) -> Result<()> {
        let file = dir.join(entry.index.to_string());
        let companion = if let Some((video, index)) = &entry.video {
            let path = dir.join(index.to_string());
            ensure!(
                processor::valid_video(&path, 0).await,
                "Invalid companion video"
            );
            // Check for a conflicting movie before making the new photo visible
            // to the next storage scan.
            let digest = storage::digest_file(&path).await?;
            let present = self.source.matches_existing(video, &path, &digest).await?;
            (!present).then_some((video, path, digest))
        } else {
            None
        };
        self.source
            .put_new(&entry.key, &file, &prepared.photo.digest)
            .await?;
        if let Some((video, path, digest)) = companion {
            self.source.put_new(video, &path, &digest).await?;
        }
        self.save(prepared, tags).await
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        // A failed job may be retried after the owner has restored the photo.
        // Serialize the final status check and deletion with restore operations.
        let mut writer = self.app.writer.lock().await;
        let Some(old): Option<Existing> =
            sqlx::query_as("SELECT id,key,stamp,status,item FROM photos WHERE source=? AND id=?")
                .bind(&self.source.id)
                .bind(id)
                .fetch_optional(&self.app.db)
                .await?
        else {
            return Ok(());
        };
        ensure!(old.status != "visible", "Photo is published");
        self.source.guard(&old.key).await?;
        if self.source.op.exists(&old.key).await? {
            let (stamp, _) = self.metadata(&old.key, old.item.live_key()).await?;
            ensure!(stamp == old.stamp, "Object changed since last sync");
            self.source.op.delete(&old.key).await?;
        }
        if let Some(video) = old.item.live_key() {
            self.source.guard(video).await?;
            let shared: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM photos WHERE source=? AND id!=?
                 AND json_extract(item,'$.video.s3Key')=?)",
            )
            .bind(&self.source.id)
            .bind(id)
            .bind(video)
            .fetch_one(&self.app.db)
            .await?;
            if !shared && self.source.op.exists(video).await? {
                let meta = self.source.op.stat(video).await?;
                ensure!(
                    old.stamp.ends_with(&format!("|{video}|{}", stamp(&meta))),
                    "Video changed since last sync"
                );
                self.source.op.delete(video).await?;
            }
        }
        sqlx::query("DELETE FROM photos WHERE id=?")
            .bind(id)
            .execute(&self.app.db)
            .await?;
        writer.retired.push(old.item.revision().to_owned());
        writer.changed.insert(id.to_owned());
        Ok(())
    }
}

fn is_revision(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

// Each processing pass creates a unique immutable revision. Publish the new
// snapshot before removing superseded files, and release the lock before I/O.
pub async fn publish(app: &App) -> crate::error::Result<()> {
    let retired = {
        let mut writer = app.writer.lock().await;
        writer.flush(app).await?;
        std::mem::take(&mut writer.retired)
    };
    let cache = app.cfg.data.join("cache");
    for rev in retired {
        if is_revision(&rev)
            && let Err(e) = fs::remove_dir_all(cache.join(&rev)).await
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%e, "Cache cleanup failed");
        }
    }
    Ok(())
}

// Only startup needs a full scan to catch interrupted operations.
pub async fn sweep(app: &App) -> Result<()> {
    let keep: Vec<String> =
        sqlx::query_scalar("SELECT substr(json_extract(item,'$.thumbnailUrl'),-32) FROM photos")
            .fetch_all(&app.db)
            .await?;
    let revisions: HashSet<_> = keep.into_iter().collect();
    let mut entries = fs::read_dir(app.cfg.data.join("cache")).await?;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if (name.starts_with(".tmp") || is_revision(&name))
            && !revisions.contains(name.as_str())
            && entry.file_type().await?.is_dir()
        {
            fs::remove_dir_all(entry.path()).await?;
        }
    }
    Ok(())
}
