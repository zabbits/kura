use std::{fs::File, ops::Deref, sync::Arc};

use arc_swap::{ArcSwap, ArcSwapOption};
use sqlx::SqlitePool;
use tokio::sync::{Mutex, Notify, broadcast};

mod admin;
mod auth;
pub mod config;
mod error;
mod gallery;
mod jobs;
mod library;
mod media;
mod processor;
mod snapshot;
mod social;
mod storage;

use config::Config;
use snapshot::Snapshot;

fn id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

#[derive(Clone)]
struct App(Arc<Inner>);
struct Inner {
    cfg: Config,
    oidc: ArcSwapOption<auth::oidc::Provider>,
    limits: auth::Limits,
    _lock: File,
    db: SqlitePool,
    snapshot: ArcSwap<Snapshot>,
    writer: Mutex<snapshot::Writer>,
    credentials: Mutex<()>,
    template: [String; 2],
    work: Notify,
    upload: Mutex<jobs::ActiveUpload>,
    updates: broadcast::Sender<&'static str>,
}

impl Deref for App {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl App {
    fn signal(&self, domain: &'static str) {
        let _ = self.updates.send(domain);
    }
}

use anyhow::{Context, ensure};
use axum::{Router, http::header, middleware, response::Redirect, routing::get};
use tower_http::{
    compression::CompressionLayer,
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeaderLayer,
};

pub struct Server {
    pub router: Router,
    _worker: tokio_util::task::AbortOnDropHandle<()>,
}

pub async fn build(mut cfg: Config) -> anyhow::Result<Server> {
    let lock = cfg.prepare()?;
    let gallery = cfg.web.join("gallery");
    let dashboard = cfg.web.join("dashboard");
    tokio::fs::metadata(dashboard.join("index.html"))
        .await
        .with_context(|| format!("Cannot find the dashboard build at {}", dashboard.display()))?;
    let template = tokio::fs::read_to_string(gallery.join("index.html"))
        .await
        .with_context(|| format!("Cannot read the gallery build at {}", gallery.display()))?;
    let (before, after) = template
        .split_once("/*KURA_MANIFEST*/")
        .context("Missing gallery manifest placeholder")?;
    ensure!(
        before.ends_with("window.__MANIFEST__=")
            && !after.contains("/*KURA_MANIFEST*/")
            && template.contains("/*KURA_CONFIG*/"),
        "Incorrect Kura gallery template"
    );
    let template = [before.to_owned(), after.to_owned()];
    processor::check_exiftool(&cfg).await?;
    let db = config::database(&cfg.data).await?;
    let oidc = auth::oidc::load(&cfg, &db).await?;
    auth::prepare_login(&cfg, &db, oidc.as_ref()).await?;
    auth::setup_secret(&mut cfg, &db).await?;
    let store = config::get(&db, "storage").await?;
    let source = Arc::new(storage::Source::open(&cfg, store).await?);
    let snapshot = ArcSwap::from_pointee(Snapshot::load(&db, source).await?);
    let app = App(Arc::new(Inner {
        cfg,
        oidc: ArcSwapOption::from(oidc.map(Arc::new)),
        db,
        _lock: lock,
        snapshot,
        template,
        limits: auth::Limits::default(),
        writer: Mutex::default(),
        credentials: Mutex::new(()),
        work: Notify::new(),
        upload: Mutex::default(),
        updates: broadcast::channel(64).0,
    }));
    jobs::recover(&app).await?;
    let api = auth::routes()
        .merge(social::routes())
        .nest("/api/admin", admin::routes(&app))
        .layer(middleware::from_fn_with_state(app.clone(), auth::protect));
    let studio = Router::new()
        .route(
            "/platform",
            get(|| async { Redirect::permanent("/platform/") }),
        )
        .nest_service(
            "/platform/",
            ServeDir::new(&dashboard).fallback(ServeFile::new(dashboard.join("index.html"))),
        )
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; img-src 'self' blob: data: https:; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'".parse::<header::HeaderValue>()?,
        ));
    let web = api
        .merge(studio)
        .nest_service("/static/web/assets", ServeDir::new(gallery.join("assets")))
        .nest_service("/static/web/vendor", ServeDir::new(gallery.join("vendor")))
        .route_service("/share/embed.js", ServeFile::new(gallery.join("embed.js")))
        .route_service("/favicon.ico", ServeFile::new(gallery.join("favicon.ico")))
        .route_service(
            "/apple-touch-icon.png",
            ServeFile::new(gallery.join("apple-touch-icon.png")),
        )
        .route_service(
            "/android-chrome-192x192.png",
            ServeFile::new(gallery.join("android-chrome-192x192.png")),
        )
        .layer(CompressionLayer::new());
    let router = web
        .merge(gallery::routes())
        .merge(media::routes())
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_CONTENT_TYPE_OPTIONS,
            "nosniff".parse::<header::HeaderValue>()?,
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::REFERRER_POLICY,
            "strict-origin-when-cross-origin".parse::<header::HeaderValue>()?,
        ))
        .with_state(app.clone());
    let worker = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(jobs::worker(app)));
    Ok(Server {
        router,
        _worker: worker,
    })
}
