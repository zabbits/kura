use std::{collections::HashMap, net::SocketAddr, time::Duration};

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use axum::{
    Json, Router,
    extract::{ConnectInfo, Query, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use tokio::sync::Mutex;
use url::Url;

use crate::{
    App,
    config::{Config, Site},
    error::{Error, Result},
    id,
};

pub mod oidc;

const SESSION_AGE: i64 = 30 * 24 * 3600;
const SESSION: &str = "kura_session";
const OAUTH: &str = "kura_oauth";

fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}
fn token() -> String {
    format!("{}{}", id(), id())
}

pub async fn initialized(db: &SqlitePool) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM people WHERE id='owner')")
        .fetch_one(db)
        .await
}

async fn password_allowed(cfg: &Config, db: &SqlitePool) -> sqlx::Result<bool> {
    if let Some(enabled) = cfg.password_login {
        return Ok(enabled);
    }
    Ok(crate::config::get::<Option<bool>>(db, "password_login")
        .await?
        .unwrap_or(true))
}

pub async fn prepare_login(
    cfg: &Config,
    db: &SqlitePool,
    oidc: Option<&oidc::Provider>,
) -> anyhow::Result<()> {
    let allowed = password_allowed(cfg, db).await?;
    let password_missing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM people WHERE id='owner' AND password IS NULL)",
    )
    .fetch_one(db)
    .await?;
    anyhow::ensure!(
        oidc.is_some() || (allowed && !password_missing),
        "No owner login available. Restore the OIDC configuration or enable an existing password with KURA_PASSWORD_LOGIN=true"
    );
    let binding = match oidc {
        Some(provider) => provider.current_binding(db).await?,
        None => None,
    };
    // A change of login policy must also apply to existing sessions.
    sqlx::query(
        "DELETE FROM sessions WHERE user_id='owner' AND
         ((oidc_binding IS NULL AND NOT ?) OR (oidc_binding IS NOT NULL AND oidc_binding IS NOT ?))",
    )
    .bind(allowed && !password_missing)
    .bind(binding)
    .execute(db)
    .await?;
    Ok(())
}

async fn require_password(app: &App) -> Result<()> {
    if !password_allowed(&app.cfg, &app.db).await? {
        return Err(Error(StatusCode::FORBIDDEN, "password_disabled"));
    }
    Ok(())
}

pub async fn setup_secret(cfg: &mut Config, db: &SqlitePool) -> anyhow::Result<()> {
    use std::{fs, io::Write};
    if initialized(db).await? {
        let _ = fs::remove_file(cfg.data.join("setup-token"));
        cfg.setup = None;
        return Ok(());
    }
    let raw = match cfg.setup.take() {
        Some(value) => value,
        None => {
            let file = cfg.data.join("setup-token");
            tracing::info!(path=?file, "Open /platform/ and use the one-time token in this file to set up Kura");
            if file.exists() {
                fs::read_to_string(file)?.trim().to_owned()
            } else {
                let mut options = fs::OpenOptions::new();
                options.create_new(true).write(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let raw = token();
                writeln!(options.open(file)?, "{raw}")?;
                raw
            }
        }
    };
    anyhow::ensure!(
        raw.len() >= 16,
        "Use at least 16 characters for KURA_SETUP_TOKEN"
    );
    cfg.setup = Some(hash(&raw));
    Ok(())
}

type Buckets = HashMap<(Option<std::net::IpAddr>, u8), (i64, u32)>;
#[derive(Default)]
pub struct Limits(Mutex<Buckets>);

pub async fn protect(State(app): State<App>, req: Request, next: Next) -> Result<Response> {
    if !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS) {
        let h = req.headers();
        if h.get(header::ORIGIN)
            .is_some_and(|v| v != app.cfg.origin.as_str())
            || h.get("sec-fetch-site").is_some_and(|v| v == "cross-site")
        {
            return Err(Error(StatusCode::FORBIDDEN, "wrong_origin"));
        }
        let ip = req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|a| a.0.ip());
        let (group, budget) = match req.uri().path() {
            "/api/admin/login"
            | "/api/admin/setup"
            | "/api/admin/password"
            | "/api/admin/password-login"
            | "/api/admin/settings/oidc"
            | "/api/admin/oidc"
            | "/api/auth/social" => (1, 15),
            "/api/comments" => (2, 30),
            _ => (3, 600),
        };
        let now = Timestamp::now().as_second();
        let mut rates = app.limits.0.lock().await;
        if rates.len() >= 4096 {
            rates.retain(|_, (end, _)| *end > now);
            if rates.len() >= 4096 && !rates.contains_key(&(ip, group)) {
                return Err(Error::LIMIT);
            }
        }
        let bucket = rates.entry((ip, group)).or_default();
        if now >= bucket.0 {
            *bucket = (now + 60, 0);
        }
        bucket.1 += 1;
        if bucket.1 > budget {
            return Err(Error::LIMIT);
        }
    }
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    Ok(response)
}

fn read_cookie<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .filter_map(|v| v.trim().split_once('='))
        .find_map(|(k, v)| (k == key).then_some(v))
}

fn cookie(app: &App, key: &str, value: &str, age: i64) -> String {
    let secure = if app.cfg.origin.starts_with("https:") {
        "; Secure"
    } else {
        ""
    };
    format!("{key}={value}; HttpOnly; SameSite=Lax; Path=/; Max-Age={age}{secure}")
}

async fn session_cookie(app: &App, user: &str, binding: Option<&str>) -> Result<String> {
    let mut db = app.db.acquire().await?;
    issue_session(app, &mut db, user, binding).await
}

async fn issue_session(
    app: &App,
    db: &mut SqliteConnection,
    user: &str,
    binding: Option<&str>,
) -> Result<String> {
    let raw = token();
    sqlx::query("DELETE FROM sessions WHERE expires_at<=unixepoch()")
        .execute(&mut *db)
        .await?;
    sqlx::query("INSERT INTO sessions(token_hash,user_id,expires_at,oidc_binding) VALUES(?,?,unixepoch()+?,?)")
        .bind(hash(&raw))
        .bind(user)
        .bind(SESSION_AGE)
        .bind(binding)
        .execute(db)
        .await?;
    Ok(cookie(app, SESSION, &raw, SESSION_AGE))
}

async fn identity(app: &App, headers: &HeaderMap) -> Result<Option<(String, Option<String>)>> {
    let Some(token) = read_cookie(headers, SESSION) else {
        return Ok(None);
    };
    Ok(sqlx::query_as(
        "SELECT user_id,oidc_binding FROM sessions WHERE token_hash=? AND expires_at>unixepoch()",
    )
    .bind(hash(token))
    .fetch_optional(&app.db)
    .await?)
}

pub async fn viewer(app: &App, headers: &HeaderMap) -> Result<Option<String>> {
    Ok(identity(app, headers).await?.map(|(id, _)| id))
}

pub async fn owner(State(app): State<App>, req: Request, next: Next) -> Result<Response> {
    if viewer(&app, req.headers()).await?.as_deref() != Some("owner") {
        return Err(Error::AUTH);
    }
    Ok(next.run(req).await)
}

async fn status(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>> {
    let (user, binding) = identity(&app, &headers).await?.unwrap_or_default();
    let via_oidc = binding.is_some();
    let owner = user == "owner";
    let account: Option<(String, bool)> =
        sqlx::query_as("SELECT name,password IS NOT NULL FROM people WHERE id='owner'")
            .fetch_optional(&app.db)
            .await?;
    let setup = account.is_none();
    let has_password = account.as_ref().is_some_and(|(_, has)| *has);
    let allowed = password_allowed(&app.cfg, &app.db).await?;
    Ok(Json(json!({
        "setup": setup, "owner": owner, "email": account.filter(|_| owner).map(|(email, _)| email),
        "maxBytes": app.cfg.max_bytes, "github": app.cfg.github.is_some(),
        "oidc": app.oidc.load().as_ref().map(|provider| &provider.name),
        "oidcSession": owner && via_oidc,
        "passwordLogin": allowed && (setup || has_password),
        "passwordManaged": owner && app.cfg.password_login.is_some(),
        "canSetPassword": owner && via_oidc && allowed && !has_password,
    })))
}

#[derive(Deserialize)]
struct Credentials {
    email: String,
    password: String,
}

#[derive(Deserialize)]
struct Setup {
    token: String,
    title: String,
    email: String,
}

#[derive(Deserialize)]
struct PasswordSetup {
    #[serde(flatten)]
    setup: Setup,
    password: String,
}

struct NewOwner {
    email: String,
    site: Site,
    password: Option<String>,
}

async fn encode(password: String) -> Result<String> {
    if password.len() > 512 || password.chars().count() < 10 {
        return Err(Error::input("bad_password"));
    }
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|s| s.to_string())
            .map_err(Error::internal)
    })
    .await
    .map_err(Error::internal)?
}

async fn verify(db: &SqlitePool, email: Option<String>, password: String) -> Result<()> {
    let Some((name, encoded)): Option<(String, String)> = sqlx::query_as(
        "SELECT name,password FROM people WHERE id='owner' AND password IS NOT NULL",
    )
    .fetch_optional(db)
    .await?
    else {
        return Err(Error::AUTH);
    };
    if password.len() > 512 {
        return Err(Error::AUTH);
    }
    let valid = tokio::task::spawn_blocking(move || {
        PasswordHash::new(&encoded).is_ok_and(|parsed| {
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        })
    })
    .await
    .map_err(Error::internal)?;
    if !valid || email.is_some_and(|s| !s.trim().eq_ignore_ascii_case(&name)) {
        return Err(Error::AUTH);
    }
    Ok(())
}

fn success(session: String) -> Response {
    ([(header::SET_COOKIE, session)], Json(json!({"ok":true}))).into_response()
}

fn validate_setup(app: &App, body: Setup) -> Result<NewOwner> {
    if app.cfg.setup.as_deref() != Some(hash(body.token.trim()).as_str()) {
        return Err(Error::input("bad_token"));
    }
    let email = body.email.trim().to_lowercase();
    let title = body.title.trim().to_owned();
    let site = Site {
        author: title.clone(),
        title,
        ..Default::default()
    };
    if !site.valid()
        || !email
            .split_once('@')
            .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty())
        || email.len() > 254
        || email.chars().any(char::is_whitespace)
    {
        return Err(Error::input("invalid_form"));
    }
    Ok(NewOwner {
        email,
        site,
        password: None,
    })
}

// Callers hold the credentials lock. Commit the first verified identity,
// optional gallery setup and the actual sign-in together.
async fn owner_session(
    app: &App,
    setup: Option<NewOwner>,
    oidc: Option<(&oidc::Provider, &str)>,
) -> Result<String> {
    let writer = if setup.is_some() {
        if initialized(&app.db).await? {
            return Err(Error::conflict("already_set_up"));
        }
        Some(app.writer.lock().await)
    } else {
        None
    };
    let mut tx = app.db.begin().await?;
    let binding = match oidc {
        Some((provider, subject)) => Some(provider.bind_owner(&mut tx, subject).await?),
        None => None,
    };
    if let Some(owner) = &setup {
        sqlx::query("INSERT INTO people(id,name,password) VALUES('owner',?,?)")
            .bind(&owner.email)
            .bind(&owner.password)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO settings VALUES('site',?)")
            .bind(sqlx::types::Json(&owner.site))
            .execute(&mut *tx)
            .await?;
    }
    let session = issue_session(app, &mut tx, "owner", binding.as_deref()).await?;
    tx.commit().await?;
    if let Some((owner, writer)) = setup.zip(writer) {
        writer.set_site(app, owner.site);
        let _ = tokio::fs::remove_file(app.cfg.data.join("setup-token")).await;
    }
    Ok(session)
}

async fn setup(State(app): State<App>, Json(body): Json<PasswordSetup>) -> Result<Response> {
    let _credentials = app.credentials.lock().await;
    require_password(&app).await?;
    if initialized(&app.db).await? {
        return Err(Error::conflict("already_set_up"));
    }
    let mut owner = validate_setup(&app, body.setup)?;
    owner.password = Some(encode(body.password).await?);
    Ok(success(owner_session(&app, Some(owner), None).await?))
}

async fn login(State(app): State<App>, Json(body): Json<Credentials>) -> Result<Response> {
    // Bound Argon2 memory and serialize session creation with password changes.
    let _credentials = app.credentials.lock().await;
    require_password(&app).await?;
    verify(&app.db, Some(body.email), body.password).await?;
    Ok(success(session_cookie(&app, "owner", None).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    #[serde(default)]
    old_password: String,
    password: String,
}

pub async fn password(
    State(app): State<App>,
    headers: HeaderMap,
    Json(body): Json<Change>,
) -> Result<Response> {
    let _credentials = app.credentials.lock().await;
    require_password(&app).await?;
    let (user, binding) = identity(&app, &headers).await?.ok_or(Error::AUTH)?;
    if user != "owner" {
        return Err(Error::AUTH);
    }
    let has_password: bool =
        sqlx::query_scalar("SELECT password IS NOT NULL FROM people WHERE id='owner'")
            .fetch_one(&app.db)
            .await?;
    if has_password || binding.is_none() {
        verify(&app.db, None, body.old_password).await?;
    }
    let password = encode(body.password).await?;
    let mut tx = app.db.begin().await?;
    sqlx::query("UPDATE people SET password=? WHERE id='owner'")
        .bind(password)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id='owner'")
        .execute(&mut *tx)
        .await?;
    let session = issue_session(&app, &mut tx, "owner", binding.as_deref()).await?;
    tx.commit().await?;
    Ok(success(session))
}

#[derive(Deserialize)]
pub struct PasswordLogin {
    enabled: bool,
}

pub async fn password_login(
    State(app): State<App>,
    headers: HeaderMap,
    Json(body): Json<PasswordLogin>,
) -> Result<Json<Value>> {
    let _credentials = app.credentials.lock().await;
    if app.cfg.password_login.is_some() {
        return Err(Error(StatusCode::FORBIDDEN, "password_managed"));
    }
    // Require an actual OIDC sign-in before relying on it for future access.
    if !matches!(identity(&app, &headers).await?, Some((id, Some(_))) if id == "owner") {
        return Err(Error(StatusCode::FORBIDDEN, "oidc_required"));
    }
    let mut tx = app.db.begin().await?;
    if !body.enabled {
        sqlx::query("DELETE FROM sessions WHERE user_id='owner' AND oidc_binding IS NULL")
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO settings VALUES('password_login',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value")
        .bind(sqlx::types::Json(body.enabled))
        .execute(&mut *tx).await?;
    tx.commit().await?;
    app.signal("session");
    Ok(Json(json!({"ok":true})))
}

async fn logout(State(app): State<App>, headers: HeaderMap) -> Result<Response> {
    if let Some(raw) = read_cookie(&headers, SESSION) {
        sqlx::query("DELETE FROM sessions WHERE token_hash=?")
            .bind(hash(raw))
            .execute(&app.db)
            .await?;
    }
    Ok((
        [(header::SET_COOKIE, cookie(&app, SESSION, "", 0))],
        Json(json!({"ok":true})),
    )
        .into_response())
}

pub fn public_profile(site: &Site, id: &str, name: &str, image: Option<&str>) -> Value {
    if id == "owner" {
        json!({"id":id,"name":site.author,"image":if site.avatar.is_empty(){"/apple-touch-icon.png"}else{&site.avatar},"role":"owner"})
    } else {
        json!({"id":id,"name":name,"image":image,"role":"user"})
    }
}

async fn session(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>> {
    let Some(id) = viewer(&app, &headers).await? else {
        return Ok(Json(Value::Null));
    };
    let (name, image): (String, Option<String>) =
        sqlx::query_as("SELECT name,avatar FROM people WHERE id=?")
            .bind(&id)
            .fetch_one(&app.db)
            .await?;
    let user = public_profile(&app.snapshot.load().site, &id, &name, image.as_deref());
    let role = (id == "owner").then(|| json!({"id":"owner","role":"owner","status":"active"}));
    Ok(Json(
        json!({"user":user,"session":{"userId":id},"requestedMembership":role}),
    ))
}

const CALLBACK: &str = "/api/auth/callback/github";
async fn providers(State(app): State<App>) -> Json<Value> {
    let mut providers = vec![];
    if app.cfg.github.is_some() && app.snapshot.load().site.comments {
        providers
            .push(json!({"id":"github","name":"GitHub","icon":"github","callbackPath":CALLBACK}));
    }
    Json(json!({"providers":providers}))
}

#[derive(Deserialize)]
struct Social {
    provider: String,
    #[serde(rename = "callbackURL")]
    target: String,
}

async fn social(State(app): State<App>, Json(body): Json<Social>) -> Result<Response> {
    let (client, _) = app.cfg.github.as_ref().ok_or(Error::MISSING)?;
    if !app.snapshot.load().site.comments
        || body.provider != "github"
        || !initialized(&app.db).await?
    {
        return Err(Error::MISSING);
    }
    let redirect = Url::parse(&body.target).map_err(|_| Error::input("bad_redirect"))?;
    if redirect.origin().ascii_serialization() != app.cfg.origin
        || !redirect.username().is_empty()
        || redirect.password().is_some()
        || redirect.as_str().len() > 4096
    {
        return Err(Error::input("bad_redirect"));
    }
    let state = token();
    sqlx::query("DELETE FROM oauth_pending WHERE expires_at<=unixepoch()")
        .execute(&app.db)
        .await?;
    sqlx::query("INSERT INTO oauth_pending VALUES(?,?,unixepoch()+600)")
        .bind(hash(&state))
        .bind(redirect.as_str())
        .execute(&app.db)
        .await?;
    let mut url = Url::parse("https://github.com/login/oauth/authorize").unwrap();
    url.query_pairs_mut()
        .append_pair("client_id", client)
        .append_pair("redirect_uri", &format!("{}{CALLBACK}", app.cfg.origin))
        .append_pair("state", &state);
    Ok((
        [(header::SET_COOKIE, cookie(&app, OAUTH, &state, 600))],
        Json(json!({"url":url.as_str()})),
    )
        .into_response())
}

#[derive(Deserialize)]
struct Callback {
    code: String,
    state: String,
}
#[derive(Deserialize)]
struct Token {
    access_token: String,
}
#[derive(Deserialize)]
struct Profile {
    id: u64,
    login: String,
    avatar_url: String,
}

async fn github(app: &App, code: String) -> reqwest::Result<Profile> {
    let (client, secret) = app.cfg.github.as_ref().unwrap();
    let http = reqwest::Client::builder()
        .user_agent("Kura")
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let Token { access_token } = http
        .post("https://github.com/login/oauth/access_token")
        .header(header::ACCEPT, "application/json")
        .form(&[
            ("client_id", client),
            ("client_secret", secret),
            ("code", &code),
            ("redirect_uri", &format!("{}{CALLBACK}", app.cfg.origin)),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    http.get("https://api.github.com/user")
        .bearer_auth(access_token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await
}

async fn callback(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<Callback>,
) -> Result<Response> {
    if app.cfg.github.is_none() || !app.snapshot.load().site.comments {
        return Err(Error::MISSING);
    }
    if read_cookie(&headers, OAUTH) != Some(&query.state) {
        return Err(Error::AUTH);
    }
    let target: String = sqlx::query_scalar(
        "DELETE FROM oauth_pending WHERE state_hash=? AND expires_at>unixepoch() RETURNING redirect",
    )
    .bind(hash(&query.state))
    .fetch_optional(&app.db)
    .await?
    .ok_or(Error::AUTH)?;
    let user = github(&app, query.code)
        .await
        .map_err(|_| Error(StatusCode::BAD_GATEWAY, "github_failed"))?;
    let id = format!("github{}", user.id);
    sqlx::query(
        "INSERT INTO people(id,name,avatar) VALUES(?,?,?)
         ON CONFLICT(id) DO UPDATE SET name=excluded.name,avatar=excluded.avatar",
    )
    .bind(&id)
    .bind(user.login)
    .bind(user.avatar_url)
    .execute(&app.db)
    .await?;
    let mut response = Redirect::to(&target).into_response();
    for value in [
        cookie(&app, OAUTH, "", 0),
        session_cookie(&app, &id, None).await?,
    ] {
        response
            .headers_mut()
            .append(header::SET_COOKIE, value.parse().unwrap());
    }
    Ok(response)
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/admin/session", get(status))
        .route("/api/admin/setup", post(setup))
        .route("/api/admin/login", post(login))
        .route("/api/admin/oidc", post(oidc::start))
        .route(oidc::CALLBACK, get(oidc::callback))
        .route("/api/auth/session", get(session))
        .route("/api/auth/sign-out", post(logout))
        .route("/api/auth/social/providers", get(providers))
        .route("/api/auth/social", post(social))
        .route(CALLBACK, get(callback))
}
