use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, ensure};
use futures_util::TryStreamExt;
use opendal::{Metadata, Operator, services};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
};
use tokio_util::io::StreamReader;
use url::Url;

use crate::config::Config;

const UPLOADS: &str = "uploads";

#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Driver {
    #[default]
    Local,
    S3,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Storage {
    pub driver: Driver,
    pub prefix: String,
    pub bucket: String,
    pub region: String,
    pub endpoint: String,
    pub access_key: String,
    pub secret_key: String,
    pub virtual_host: bool,
}

impl Storage {
    pub fn for_browser(&self) -> Self {
        Self {
            secret_key: String::new(),
            ..self.clone()
        }
    }

    pub fn normalized(mut self, previous: &Self) -> anyhow::Result<Self> {
        self.prefix = self.prefix.trim().trim_matches('/').to_string();
        ensure!(
            self.prefix.is_empty() || safe_key(&self.prefix),
            "Invalid prefix"
        );
        if self.driver == Driver::Local {
            return Ok(Self {
                prefix: self.prefix,
                ..Default::default()
            });
        }
        self.endpoint = self.endpoint.trim_end_matches('/').to_string();
        if !self.endpoint.is_empty() {
            let url = Url::parse(&self.endpoint)?;
            ensure!(
                matches!(url.scheme(), "https" | "http")
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "Invalid endpoint"
            );
        }
        ensure!(
            !self.bucket.is_empty()
                && self
                    .bucket
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)),
            "Invalid bucket"
        );
        ensure!(
            !self.region.is_empty()
                && self
                    .region
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "Invalid region"
        );
        if self.secret_key.is_empty()
            && self.endpoint == previous.endpoint
            && self.access_key == previous.access_key
            && self.bucket == previous.bucket
            && self.region == previous.region
            && self.virtual_host == previous.virtual_host
        {
            self.secret_key.clone_from(&previous.secret_key);
        }
        ensure!(
            !self.access_key.is_empty() && !self.secret_key.is_empty(),
            "S3 credentials required"
        );
        Ok(self)
    }
}

pub fn safe_key(key: &str) -> bool {
    key.len() <= 1024
        && !key.contains(['\\', ':'])
        && !key.chars().any(char::is_control)
        && key.split('/').all(|part| {
            !part.is_empty() && !part.starts_with('.') && part.trim() == part && part.len() <= 255
        })
}

pub fn extension(key: &str) -> String {
    key.rsplit_once('.')
        .map_or_else(String::new, |(_, ext)| ext.to_ascii_lowercase())
}

pub fn is_image(key: &str) -> bool {
    mime(key).starts_with("image/")
}

pub fn is_video(key: &str) -> bool {
    mime(key).starts_with("video/")
}

pub fn mime(key: &str) -> &'static str {
    match extension(key).as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "heic" => "image/heic",
        "heif" | "hif" => "image/heif",
        "avif" => "image/avif",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        "tif" | "tiff" => "image/tiff",
        "mov" => "video/quicktime",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    }
}

pub struct Source {
    pub op: Operator,
    incoming: Operator,
    pub id: String,
    pub config: Storage,
    local: Option<PathBuf>,
}

fn check_components(root: &Path, relative: &Path) -> anyhow::Result<()> {
    ensure!(
        !std::fs::symlink_metadata(root)?.is_symlink(),
        "Symbolic links aren't supported"
    );
    let mut path = root.to_owned();
    for segment in relative {
        path.push(segment);
        match std::fs::symlink_metadata(&path) {
            Ok(m) => ensure!(!m.is_symlink(), "Symbolic links aren't supported"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

async fn check_path(root: &Path, key: &str) -> anyhow::Result<()> {
    let root = root.to_owned();
    let relative = PathBuf::from(key);
    tokio::task::spawn_blocking(move || check_components(&root, &relative)).await?
}

fn media_key(dir: &str, stem: &str, ext: &str) -> String {
    format!("{dir}/{}/{stem}.{ext}", &stem[..2])
}

pub fn original_key(stem: &str, name: &str) -> String {
    media_key("originals", stem, &extension(name))
}

impl Source {
    pub async fn open(cfg: &Config, config: Storage) -> anyhow::Result<Self> {
        let (op, incoming, local) = match config.driver {
            Driver::Local => {
                check_path(&cfg.photos, &config.prefix).await?;
                let root = cfg.photos.join(&config.prefix);
                let path = root.to_str().context("KURA_PHOTOS must be UTF-8")?;
                if fs::try_exists(&root).await? {
                    check_path(&root, UPLOADS).await?;
                }
                let atomic = root.join(UPLOADS);
                let builder = services::Fs::default()
                    .root(path)
                    .atomic_write_dir(atomic.to_str().unwrap());
                // An incoming key is already private, unique and tracked in
                // SQLite. Write it directly so a disconnect cannot leave an
                // untracked atomic-write temporary file behind.
                let incoming = Operator::new(services::Fs::default().root(path))?;
                (Operator::new(builder)?, incoming, Some(cfg.photos.clone()))
            }
            Driver::S3 => {
                let mut builder = services::S3::default()
                    .root(&config.prefix)
                    .bucket(&config.bucket)
                    .region(&config.region)
                    .access_key_id(&config.access_key)
                    .secret_access_key(&config.secret_key)
                    .disable_config_load()
                    .disable_ec2_metadata();
                if !config.endpoint.is_empty() {
                    builder = builder.endpoint(&config.endpoint);
                }
                if config.virtual_host {
                    builder = builder.enable_virtual_host_style();
                }
                let op = Operator::new(builder)?;
                (op.clone(), op, None)
            }
        };
        // Scope indexes to a physical library. Credential rotations keep the same IDs.
        let identity = (
            &config.driver,
            &config.endpoint,
            &config.bucket,
            &config.prefix,
        );
        let id = hex::encode(Sha256::digest(serde_json::to_vec(&identity)?));
        Ok(Self {
            op,
            incoming,
            id,
            config,
            local,
        })
    }

    pub async fn test(&self) -> anyhow::Result<()> {
        let key = format!("{UPLOADS}/{}-test", crate::id());
        self.guard(&key).await?;
        let timeout = Duration::from_secs(10);
        tokio::time::timeout(
            timeout,
            self.op.write_with(&key, "Kura").if_not_exists(true),
        )
        .await??;
        let result = tokio::time::timeout(timeout, self.op.read(&key)).await;
        tokio::time::timeout(timeout, self.op.delete(&key)).await??;
        ensure!(result??.to_bytes() == "Kura", "Storage check failed");
        Ok(())
    }

    pub async fn guard(&self, key: &str) -> anyhow::Result<()> {
        ensure!(safe_key(key), "Invalid key");
        self.check_local(key).await
    }

    // A directory in a mounted library can change between operations. Always start
    // from the configured root, including when the selected prefix is replaced.
    async fn check_local(&self, key: &str) -> anyhow::Result<()> {
        if let Some(root) = &self.local {
            if self.config.prefix.is_empty() {
                check_path(root, key).await?;
            } else {
                check_path(root, &format!("{}/{key}", self.config.prefix)).await?;
            }
        }
        Ok(())
    }

    pub fn local_path(&self, key: &str) -> Option<PathBuf> {
        self.local
            .as_ref()
            .map(|root| root.join(&self.config.prefix).join(key))
    }

    pub async fn download(&self, key: &str, path: &Path, max: usize) -> anyhow::Result<()> {
        self.guard(key).await?;
        let mut stream = self.op.reader(key).await?.into_bytes_stream(..).await?;
        let mut out = fs::File::create(path).await?;
        let mut count = 0;
        while let Some(chunk) = stream.try_next().await? {
            count += chunk.len();
            ensure!(count <= max, "File exceeds size limit");
            out.write_all(&chunk).await?;
        }
        out.flush().await?;
        Ok(())
    }

    pub async fn derivative_key(&self, revision: &str, file: &str) -> anyhow::Result<String> {
        ensure!(valid_id(revision), "Invalid revision");
        let dir = match file {
            "thumb.jpg" => "thumbnails",
            "og.jpg" => "previews",
            _ => anyhow::bail!("Invalid derivative"),
        };
        let key = media_key(dir, revision, "jpg");
        self.guard(&key).await?;
        Ok(key)
    }

    pub async fn put_derivative(
        &self,
        rev: &str,
        file: &str,
        bytes: Vec<u8>,
    ) -> anyhow::Result<()> {
        let key = self.derivative_key(rev, file).await?;
        self.check_local(UPLOADS).await?;
        self.op
            .write_with(&key, bytes)
            .content_type("image/jpeg")
            .if_not_exists(true)
            .await?;
        Ok(())
    }

    async fn incoming(&self, id: &str, idx: usize) -> anyhow::Result<String> {
        ensure!(valid_id(id), "Invalid upload id");
        let key = format!("{UPLOADS}/{id}-{idx}");
        self.guard(&key).await?;
        Ok(key)
    }

    pub async fn upload_writer(
        &self,
        id: &str,
        idx: usize,
        name: &str,
    ) -> anyhow::Result<opendal::Writer> {
        let key = self.incoming(id, idx).await?;
        Ok(self
            .incoming
            .writer_with(&key)
            .content_type(mime(name))
            .if_not_exists(true)
            .await?)
    }

    pub async fn remove_upload(&self, id: &str, idx: usize) -> anyhow::Result<()> {
        let key = self.incoming(id, idx).await?;
        self.op.delete(&key).await?;
        Ok(())
    }

    async fn transfer(
        mut input: impl AsyncRead + Unpin,
        mut writer: opendal::Writer,
    ) -> anyhow::Result<()> {
        let result = async {
            loop {
                let mut chunk = Vec::with_capacity(1024 * 1024);
                if input.read_buf(&mut chunk).await? == 0 {
                    break;
                }
                writer.write(chunk).await?;
            }
            writer.close().await?;
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = writer.abort().await;
        }
        result
    }

    pub async fn checksum(&self, key: &str) -> anyhow::Result<String> {
        self.guard(key).await?;
        Ok(hex::encode(self.digest(key).await?))
    }

    pub async fn original_stamp(&self, key: &str) -> anyhow::Result<Option<String>> {
        self.guard(key).await?;
        match self.op.stat(key).await {
            Ok(meta) => Ok(Some(stamp(&meta))),
            Err(e) if e.kind() == opendal::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    async fn digest(&self, key: &str) -> anyhow::Result<sha2::digest::Output<Sha256>> {
        let mut stream = self.op.reader(key).await?.into_bytes_stream(..).await?;
        let mut hasher = Sha256::new();
        while let Some(chunk) = stream.try_next().await? {
            hasher.update(chunk);
        }
        Ok(hasher.finalize())
    }

    // Check both members of a Live Photo before publishing either of them.
    // Retries may find a destination written just before an interruption.
    pub async fn check_upload(&self, id: &str, idx: usize, key: &str) -> anyhow::Result<bool> {
        self.guard(key).await?;
        let incoming = self.incoming(id, idx).await?;
        if is_video(key) {
            ensure!(
                self.op.stat(&incoming).await?.content_length() >= 32,
                "Invalid companion video"
            );
            let head = self.op.read_with(&incoming).range(0..32).await?.to_bytes();
            ensure!(
                crate::processor::video_header(&head),
                "Invalid companion video"
            );
        }
        let existing = match self.op.stat(key).await {
            Ok(meta) => meta,
            Err(e) if e.kind() == opendal::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        ensure!(
            existing.content_length() == self.op.stat(&incoming).await?.content_length()
                && self.digest(key).await? == self.digest(&incoming).await?,
            "File already exists"
        );
        Ok(true)
    }

    pub async fn commit_upload(&self, id: &str, idx: usize, key: &str) -> anyhow::Result<()> {
        self.guard(key).await?;
        let incoming = self.incoming(id, idx).await?;
        if let Some(root) = &self.local {
            let root = root.join(&self.config.prefix);
            let dest = root.join(key);
            fs::create_dir_all(dest.parent().unwrap()).await?;
            // Atomically publish without overwriting a concurrent writer.
            match fs::hard_link(root.join(&incoming), dest).await {
                Ok(()) => return Ok(()),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::PermissionDenied
                            | std::io::ErrorKind::Unsupported
                            | std::io::ErrorKind::CrossesDevices
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        } else if self.op.info().capability().copy_with_if_not_exists() {
            // Keep the transfer inside the bucket, including for large objects.
            self.op
                .copy_with(&incoming, key)
                .if_not_exists(true)
                .await?;
            return Ok(());
        }
        // Backends without conditional copy and mounts without hard links
        // can still commit through OpenDAL's conditional writer.
        let stream = self
            .op
            .reader(&incoming)
            .await?
            .into_bytes_stream(..)
            .await?;
        let writer = self
            .op
            .writer_with(key)
            .if_not_exists(true)
            .content_type(mime(key))
            .await?;
        Self::transfer(StreamReader::new(stream), writer).await
    }
}

pub fn valid_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn stamp(meta: &Metadata) -> String {
    // RustFS ListObjectsV2 returns fractional seconds, while HeadObject uses
    // whole seconds and may also return a version ID. Compare the common
    // metadata only. Local files have no ETag, so retain their full precision.
    let modified = meta.last_modified().map(|time| match meta.etag() {
        Some(_) => time.format_http_date(),
        None => time.to_string(),
    });
    format!(
        "{}:{}:{}",
        meta.content_length(),
        modified.unwrap_or_default(),
        meta.etag().unwrap_or("")
    )
}

pub async fn digest_file(path: &Path) -> anyhow::Result<String> {
    let mut file = fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 128 * 1024];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::{Source, UPLOADS, original_key, stamp};
    use opendal::MetadataBuilder;

    #[tokio::test]
    async fn operator_without_conditional_copy_streams_without_clobbering() {
        let dir = tempfile::tempdir().unwrap();
        let fs = opendal::services::Fs::default()
            .root(dir.path().to_str().unwrap())
            .atomic_write_dir(dir.path().join(UPLOADS).to_str().unwrap());
        let op = opendal::Operator::new(fs).unwrap();
        let source = Source {
            incoming: op.clone(),
            op,
            id: crate::id(),
            config: Default::default(),
            // Use only the operator, as a non-local service would.
            local: None,
        };
        assert!(!source.op.info().capability().copy_with_if_not_exists());
        let batch = crate::id();
        let key = original_key(&crate::id(), "test.jpg");
        let bytes = vec![7; 2 * 1024 * 1024 + 3];
        for (i, contents) in [bytes.clone(), vec![8; 34]].into_iter().enumerate() {
            let mut writer = source.upload_writer(&batch, i, "test.jpg").await.unwrap();
            writer.write(contents).await.unwrap();
            writer.close().await.unwrap();
            assert_eq!(source.commit_upload(&batch, i, &key).await.is_ok(), i == 0);
            assert_eq!(source.op.read(&key).await.unwrap().to_bytes(), bytes);
        }
    }

    #[test]
    fn compare_list_and_head_timestamps_without_losing_local_precision() {
        let modified = |time: &str, etag: Option<&str>| {
            let mut builder = MetadataBuilder::file(42);
            builder.last_modified(time.parse().unwrap());
            if let Some(value) = etag {
                builder.etag(value);
            }
            stamp(&builder.build())
        };
        let list = "2026-01-01T12:00:00.719Z";
        let head = "2026-01-01T12:00:00Z";
        assert_eq!(modified(list, Some("a")), modified(head, Some("a")));
        assert_ne!(modified(list, Some("a")), modified(head, Some("b")));
        assert_ne!(modified(list, None), modified(head, None));
    }
}
