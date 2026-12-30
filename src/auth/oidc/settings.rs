use std::sync::Arc;

use anyhow::ensure;
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{SqliteConnection, SqlitePool};

use super::{CALLBACK, Provider};
use crate::{
    App,
    auth::{hash, password_allowed, viewer},
    config::{self, Config, OidcConfig},
    error::{Error, Result},
};

pub(super) fn valid_subject(subject: &str) -> bool {
    !subject.trim().is_empty()
        && subject.len() <= 255
        && subject.is_ascii()
        && !subject.chars().any(char::is_control)
}

async fn configuration(cfg: &Config, db: &SqlitePool) -> sqlx::Result<OidcConfig> {
    match &cfg.oidc {
        Some(settings) => Ok(settings.clone()),
        None => config::get(db, "oidc").await,
    }
}

async fn subject(db: &SqlitePool, issuer: &str) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar("SELECT subject FROM oidc_owners WHERE issuer=?")
        .bind(issuer)
        .fetch_optional(db)
        .await
}

pub async fn load(cfg: &Config, db: &SqlitePool) -> anyhow::Result<Option<Provider>> {
    let settings = configuration(cfg, db).await?;
    if !settings.enabled {
        return Ok(None);
    }
    let provider = Provider::new(&settings, &cfg.origin)?;
    // Keep explicit deployments pinned even if they later remove the override.
    if let Some(owner) = &settings.subject {
        ensure!(valid_subject(owner), "Invalid KURA_OIDC_SUBJECT");
        sqlx::query(
            "INSERT INTO oidc_owners(issuer,subject) VALUES(?,?)
             ON CONFLICT(issuer) DO UPDATE SET subject=excluded.subject",
        )
        .bind(provider.issuer.as_str())
        .bind(owner)
        .execute(db)
        .await?;
    }
    Ok(Some(provider))
}

impl Provider {
    fn binding(&self, subject: &str) -> String {
        hash(&json!([self.issuer.as_str(), self.client_id.as_str(), subject]).to_string())
    }

    pub(crate) async fn current_binding(&self, db: &SqlitePool) -> sqlx::Result<Option<String>> {
        Ok(subject(db, self.issuer.as_str())
            .await?
            .map(|sub| self.binding(&sub)))
    }

    // The unique issuer and the transaction shared with session creation
    // ensure that the first successful sign-in wins, even for concurrent callbacks.
    pub(crate) async fn bind_owner(&self, db: &mut SqliteConnection, sub: &str) -> Result<String> {
        let inserted = sqlx::query(
            "INSERT INTO oidc_owners(issuer,subject) VALUES(?,?) ON CONFLICT(issuer) DO NOTHING",
        )
        .bind(self.issuer.as_str())
        .bind(sub)
        .execute(&mut *db)
        .await?;
        if inserted.rows_affected() == 0 {
            let owner: String =
                sqlx::query_scalar("SELECT subject FROM oidc_owners WHERE issuer=?")
                    .bind(self.issuer.as_str())
                    .fetch_one(db)
                    .await?;
            if owner != sub {
                return Err(Error(StatusCode::FORBIDDEN, "oidc_denied"));
            }
        }
        Ok(self.binding(sub))
    }
}

pub async fn for_browser(app: &App) -> Result<Value> {
    let settings = configuration(&app.cfg, &app.db).await?;
    Ok(json!({
        "managed": app.cfg.oidc.is_some(),
        "enabled": settings.enabled,
        "name": settings.name,
        "issuer": settings.issuer,
        "clientId": settings.client_id,
        "hasSecret": settings.client_secret.is_some(),
        "callbackUrl": format!("{}{CALLBACK}", app.cfg.origin),
        "subject": subject(&app.db, &settings.issuer).await?,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Edit {
    enabled: bool,
    name: String,
    issuer: String,
    client_id: String,
    #[serde(default)]
    client_secret: String,
    #[serde(default)]
    public_client: bool,
}

pub async fn save(
    State(app): State<App>,
    headers: HeaderMap,
    Json(edit): Json<Edit>,
) -> Result<StatusCode> {
    let _credentials = app.credentials.lock().await;
    if app.cfg.oidc.is_some() {
        return Err(Error(StatusCode::FORBIDDEN, "oidc_managed"));
    }
    if viewer(&app, &headers).await?.as_deref() != Some("owner") {
        return Err(Error::AUTH);
    }
    let previous = configuration(&app.cfg, &app.db).await?;
    let issuer = edit.issuer.trim().to_owned();
    let client_id = edit.client_id.trim().to_owned();
    let same_client = previous.issuer == issuer && previous.client_id == client_id;
    let secret = edit.client_secret.trim();
    // A stored secret must never be forwarded to a different issuer or client.
    let client_secret = if edit.public_client {
        None
    } else if !secret.is_empty() {
        Some(secret.to_owned())
    } else if same_client {
        previous.client_secret.clone()
    } else if previous.client_secret.is_some() {
        return Err(Error::input("oidc_secret_required"));
    } else {
        None
    };
    let settings = OidcConfig {
        enabled: edit.enabled,
        name: edit.name.trim().to_owned(),
        issuer,
        client_id,
        client_secret,
        subject: None,
    };
    let provider =
        Provider::new(&settings, &app.cfg.origin).map_err(|_| Error::input("invalid_oidc"))?;
    // Only a session established with the current credentials may disable
    // password login. A display name change does not affect that proof.
    let revoke = previous.enabled
        && (!settings.enabled || !same_client || previous.client_secret != settings.client_secret);
    if revoke {
        let has_password: bool =
            sqlx::query_scalar("SELECT password IS NOT NULL FROM people WHERE id='owner'")
                .fetch_one(&app.db)
                .await?;
        if !has_password || !password_allowed(&app.cfg, &app.db).await? {
            return Err(Error::conflict("password_required"));
        }
    }
    let mut tx = app.db.begin().await?;
    sqlx::query(
        "INSERT INTO settings VALUES('oidc',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
    )
    .bind(sqlx::types::Json(&settings))
    .execute(&mut *tx)
    .await?;
    if revoke {
        sqlx::query("DELETE FROM sessions WHERE user_id='owner' AND oidc_binding IS NOT NULL")
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    app.oidc.store(settings.enabled.then(|| Arc::new(provider)));
    app.signal("oidc");
    app.signal("session");
    Ok(StatusCode::NO_CONTENT)
}
