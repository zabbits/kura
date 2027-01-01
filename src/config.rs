use std::{
    env, fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sqlx::{
    SqlitePool,
    migrate::MigrateError,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
    types::Json,
};
use url::Url;

pub struct Config {
    pub bind: SocketAddr,
    pub origin: String,
    pub data: PathBuf,
    pub photos: PathBuf,
    pub web: PathBuf,
    pub max_bytes: usize,
    pub github: Option<(String, String)>,
    pub oidc: Option<OidcConfig>,
    pub password_login: Option<bool>,
    pub setup: Option<String>,
    pub exiftool: PathBuf,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OidcConfig {
    pub enabled: bool,
    pub issuer: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub name: String,
    // An optional deployment override. The dashboard never supplies a subject.
    #[serde(skip)]
    pub subject: Option<String>,
}

impl OidcConfig {
    fn from_env() -> Result<Option<Self>> {
        let issuer = secret("KURA_OIDC_ISSUER")?;
        let client_id = secret("KURA_OIDC_CLIENT_ID")?;
        let client_secret = secret("KURA_OIDC_CLIENT_SECRET")?;
        let subject = secret("KURA_OIDC_SUBJECT")?;
        if issuer.is_none() && client_id.is_none() && client_secret.is_none() && subject.is_none() {
            return Ok(None);
        }
        Ok(Some(Self {
            enabled: true,
            issuer: issuer.context("Set KURA_OIDC_ISSUER to the OIDC issuer URL")?,
            client_id: client_id.context("Set KURA_OIDC_CLIENT_ID")?,
            client_secret,
            subject,
            name: secret("KURA_OIDC_NAME")?.unwrap_or_else(|| "OIDC".into()),
        }))
    }
}

fn secret(key: &str) -> Result<Option<String>> {
    let value = match env::var_os(format!("{key}_FILE")) {
        Some(path) => {
            Some(fs::read_to_string(path).with_context(|| format!("Reading {key}_FILE"))?)
        }
        None => env::var(key).ok(),
    };
    Ok(value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()))
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let path = |name, default: &str| {
            env::var_os(name)
                .map(PathBuf::from)
                .unwrap_or_else(|| default.into())
        };
        let mb: usize = env::var("KURA_UPLOAD_MB")
            .unwrap_or_else(|_| "128".into())
            .parse()?;
        ensure!(
            (1..=2048).contains(&mb),
            "KURA_UPLOAD_MB must be between 1 and 2048"
        );
        Ok(Self {
            bind: env::var("KURA_BIND")
                .unwrap_or_else(|_| "127.0.0.1:8080".into())
                .parse()?,
            origin: env::var("KURA_ORIGIN").unwrap_or_else(|_| "http://localhost:8080".into()),
            data: path("KURA_DATA", "data"),
            photos: path("KURA_PHOTOS", "photos"),
            web: path("KURA_WEB", "dist"),
            max_bytes: mb * 1024 * 1024,
            github: secret("KURA_GITHUB_ID")?.zip(secret("KURA_GITHUB_SECRET")?),
            oidc: OidcConfig::from_env()?,
            password_login: secret("KURA_PASSWORD_LOGIN")?
                .map(|value| value.parse())
                .transpose()
                .context("KURA_PASSWORD_LOGIN must be true or false")?,
            setup: secret("KURA_SETUP_TOKEN")?,
            exiftool: path("EXIFTOOL_PATH", "exiftool"),
        })
    }

    pub fn prepare(&mut self) -> Result<fs::File> {
        let origin = Url::parse(&self.origin)?;
        ensure!(
            matches!(origin.scheme(), "http" | "https")
                && origin.origin().ascii_serialization() == self.origin.trim_end_matches('/'),
            "Use an HTTP(S) origin without a path for KURA_ORIGIN"
        );
        self.origin = origin.origin().ascii_serialization();
        let existing = self.data.exists();
        fs::create_dir_all(&self.data)?;
        self.data = self.data.canonicalize()?;
        fs::create_dir_all(&self.photos)?;
        self.photos = self.photos.canonicalize()?;
        ensure!(
            !self.photos.starts_with(&self.data) && !self.data.starts_with(&self.photos),
            "Use separate KURA_DATA and KURA_PHOTOS directories"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if !existing {
                fs::set_permissions(&self.data, fs::Permissions::from_mode(0o700))?;
            }
        }
        let lock = fs::File::create(self.data.join("server.lock"))?;
        lock.try_lock()
            .context("Another Kura process uses this data directory")?;
        fs::create_dir_all(self.data.join("staging"))?;
        Ok(lock)
    }
}

pub async fn database(root: &Path) -> Result<SqlitePool> {
    let options = SqliteConnectOptions::new()
        .filename(root.join("kura.db"))
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(10));
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await?;
    if let Err(error) = sqlx::migrate!().run(&pool).await {
        if matches!(error, MigrateError::VersionMismatch(6))
            || (matches!(error, MigrateError::ExecuteMigration(_, 6))
                && sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM photos) OR EXISTS(SELECT 1 FROM job_files)",
                )
                .fetch_one(&pool)
                .await
                .unwrap_or(false))
        {
            return Err(error).context(
                "This storage layout cannot upgrade an existing photo library. To start a new library, point KURA_DATA to a fresh directory and keep the old one intact.",
            );
        }
        return Err(error.into());
    }
    Ok(pool)
}

pub async fn get<T: DeserializeOwned + Default + Send + Unpin + 'static>(
    db: &SqlitePool,
    key: &str,
) -> sqlx::Result<T> {
    let result: Option<Json<T>> = sqlx::query_scalar("SELECT value FROM settings WHERE key=?")
        .bind(key)
        .fetch_optional(db)
        .await?;
    Ok(result.map(|json| json.0).unwrap_or_default())
}

pub async fn set<T: Serialize + Send + Sync>(
    db: &SqlitePool,
    key: &str,
    data: &T,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO settings VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
    )
    .bind(key)
    .bind(Json(data))
    .execute(db)
    .await?;
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Site {
    pub title: String,
    pub author: String,
    pub description: String,
    pub accent_color: String,
    pub avatar: String,
    pub author_url: String,
    pub github: String,
    pub twitter: String,
    pub map_projection: String,
    pub map_style: String,
    pub region_accent: String,
    pub region_labels: String,
    pub icp: String,
    pub police: String,
    pub comments: bool,
    pub thumb_size: u32,
    pub quality: u8,
}

impl Default for Site {
    fn default() -> Self {
        Self {
            title: "Kura".into(),
            author: "Kura".into(),
            description: String::new(),
            accent_color: "#86c9ae".into(),
            avatar: String::new(),
            author_url: String::new(),
            github: String::new(),
            twitter: String::new(),
            map_projection: "mercator".into(),
            map_style: String::new(),
            region_accent: "system".into(),
            region_labels: "edge".into(),
            icp: String::new(),
            police: String::new(),
            comments: true,
            thumb_size: 960,
            quality: 85,
        }
    }
}

impl Site {
    pub fn valid(&self) -> bool {
        !self.title.trim().is_empty()
            && self.title.len() <= 300
            && !self.author.trim().is_empty()
            && self.author.len() <= 200
            && self.description.len() <= 2000
            && self.accent_color.len() == 7
            && self.accent_color.starts_with('#')
            && self.accent_color[1..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
            && [&self.author_url, &self.avatar, &self.map_style]
                .iter()
                .all(|s| {
                    s.is_empty()
                        || (s.len() <= 2048
                            && Url::parse(s).is_ok_and(|u| matches!(u.scheme(), "http" | "https")))
                })
            && [&self.github, &self.twitter].iter().all(|s| {
                s.len() <= 80
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            })
            && matches!(self.map_projection.as_str(), "mercator" | "globe")
            && matches!(self.region_accent.as_str(), "system" | "photo")
            && matches!(self.region_labels.as_str(), "edge" | "floating")
            && [&self.icp, &self.police]
                .iter()
                .all(|s| s.len() <= 200 && !s.chars().any(char::is_control))
            && (320..=2560).contains(&self.thumb_size)
            && (40..=100).contains(&self.quality)
    }
}
