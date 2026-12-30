use std::{
    collections::HashMap,
    io,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, ensure};
use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use futures_util::future::BoxFuture;
use jiff::Timestamp;
use openidconnect::{
    AccessTokenHash, AsyncHttpClient, AuthType, AuthorizationCode, ClientId, ClientSecret,
    CsrfToken, EndpointMaybeSet, EndpointNotSet, EndpointSet, HttpRequest, HttpResponse, IssuerUrl,
    Nonce, OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, TokenResponse,
    core::{CoreAuthenticationFlow, CoreClient, CoreClientAuthMethod, CoreProviderMetadata},
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;
use url::{Host, Url};

use super::{
    NewOwner, Setup, cookie, hash, initialized, owner_session, read_cookie, token, validate_setup,
};
use crate::{
    App,
    config::OidcConfig,
    error::{Error, Result},
};

mod settings;
pub use settings::{for_browser, load, save};

pub const CALLBACK: &str = "/api/admin/oidc/callback";
const COOKIE: &str = "kura_oidc";
const TTL: i64 = 600;
const FAILED: Error = Error(StatusCode::BAD_GATEWAY, "oidc_failed");
type Client = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

pub struct Provider {
    pub name: String,
    issuer: IssuerUrl,
    client_id: ClientId,
    secret: Option<ClientSecret>,
    redirect: RedirectUrl,
    http: reqwest::Client,
    discovery: Mutex<Option<(Instant, Arc<Client>)>>,
    pending: Mutex<HashMap<String, Pending>>,
}

struct Pending {
    created: Instant,
    client: Arc<Client>,
    verifier: PkceCodeVerifier,
    nonce: Nonce,
    setup: Option<NewOwner>,
    from_account: bool,
}

impl Pending {
    fn valid(&self) -> bool {
        self.created.elapsed().as_secs() < TTL as u64
    }
}

// Provider errors can contain tokens or response bodies. Log only the stage.
fn failure(stage: &'static str) -> Error {
    tracing::warn!(stage, "OIDC sign-in failed");
    FAILED
}

fn secure_url(url: &Url) -> bool {
    let local = match url.host() {
        Some(Host::Domain("localhost")) => true,
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    (url.scheme() == "https" || (local && url.scheme() == "http"))
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

impl<'a> AsyncHttpClient<'a> for Provider {
    type Error = io::Error;
    type Future = BoxFuture<'a, io::Result<HttpResponse>>;

    fn call(&'a self, request: HttpRequest) -> Self::Future {
        Box::pin(self.request(request))
    }
}

impl Provider {
    fn new(cfg: &OidcConfig, origin: &str) -> anyhow::Result<Self> {
        let issuer = IssuerUrl::new(cfg.issuer.clone()).context("Invalid KURA_OIDC_ISSUER")?;
        ensure!(
            secure_url(issuer.url()) && issuer.url().query().is_none(),
            "KURA_OIDC_ISSUER must be an HTTPS issuer URL without credentials, query or fragment (HTTP only on loopback)"
        );
        ensure!(
            secure_url(&Url::parse(origin)?),
            "OIDC requires HTTPS for KURA_ORIGIN except on loopback"
        );
        ensure!(
            !cfg.client_id.trim().is_empty()
                && !cfg.client_id.chars().any(char::is_control)
                && !cfg.name.trim().is_empty()
                && cfg.name.chars().count() <= 64
                && !cfg.name.chars().any(char::is_control),
            "Invalid OIDC client ID or name"
        );
        Ok(Self {
            name: cfg.name.clone(),
            issuer,
            client_id: ClientId::new(cfg.client_id.clone()),
            secret: cfg.client_secret.clone().map(ClientSecret::new),
            redirect: RedirectUrl::new(format!("{origin}{CALLBACK}"))?,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()?,
            discovery: Mutex::default(),
            pending: Mutex::default(),
        })
    }

    // Use Kura's reqwest version for discovery, JWKS and token exchange.
    async fn request(&self, req: HttpRequest) -> io::Result<HttpResponse> {
        let req: reqwest::Request = req.try_into().map_err(io::Error::other)?;
        if !self.valid_endpoint(req.url()) {
            return Err(io::Error::other("Invalid OIDC endpoint"));
        }
        let mut response = self.http.execute(req).await.map_err(io::Error::other)?;
        let mut reply = HttpResponse::new(Vec::new());
        *reply.status_mut() = response.status();
        *reply.headers_mut() = std::mem::take(response.headers_mut());
        while let Some(chunk) = response.chunk().await.map_err(io::Error::other)? {
            if reply.body().len() + chunk.len() > 1024 * 1024 {
                return Err(io::Error::other("OIDC response too large"));
            }
            reply.body_mut().extend_from_slice(&chunk);
        }
        Ok(reply)
    }

    fn valid_endpoint(&self, url: &Url) -> bool {
        secure_url(url) && (url.scheme() == "https" || self.issuer.url().scheme() == "http")
    }

    // Discover on demand so an unavailable IdP never blocks startup or password login.
    async fn client(&self) -> Result<Arc<Client>> {
        let mut cached = self.discovery.lock().await;
        if let Some((at, client)) = cached.as_ref()
            && at.elapsed() < Duration::from_secs(60)
        {
            return Ok(client.clone());
        }
        let metadata = CoreProviderMetadata::discover_async(self.issuer.clone(), self)
            .await
            .map_err(|_| failure("discovery or signing keys"))?;
        if !self.valid_endpoint(metadata.authorization_endpoint().url())
            || !metadata
                .token_endpoint()
                .is_some_and(|endpoint| self.valid_endpoint(endpoint.url()))
        {
            return Err(failure("provider endpoints"));
        }
        let use_body = self.secret.is_none()
            || metadata
                .token_endpoint_auth_methods_supported()
                .is_some_and(|methods| {
                    !methods.contains(&CoreClientAuthMethod::ClientSecretBasic)
                        && methods.contains(&CoreClientAuthMethod::ClientSecretPost)
                });
        let mut client = CoreClient::from_provider_metadata(
            metadata,
            self.client_id.clone(),
            self.secret.clone(),
        )
        .set_redirect_uri(self.redirect.clone());
        if use_body {
            client = client.set_auth_type(AuthType::RequestBody);
        }
        let client = Arc::new(client);
        *cached = Some((Instant::now(), client.clone()));
        Ok(client)
    }

    async fn verify(
        &self,
        pending: Pending,
        query: Callback,
    ) -> Result<(String, Option<NewOwner>)> {
        if query.iss.is_some_and(|iss| iss != self.issuer.as_str()) {
            return Err(FAILED);
        }
        if let Some(error) = query.error {
            return Err(if error == "access_denied" {
                Error::input("oidc_cancelled")
            } else {
                failure("authorization")
            });
        }
        let code = query.code.filter(|code| !code.is_empty()).ok_or(FAILED)?;
        let tokens = pending
            .client
            .exchange_code(AuthorizationCode::new(code))
            .map_err(|_| FAILED)?
            .set_pkce_verifier(pending.verifier)
            .request_async(self)
            .await
            .map_err(|_| failure("token exchange"))?;
        let id = tokens
            .id_token()
            .ok_or_else(|| failure("missing ID token"))?;
        let verifier = pending.client.id_token_verifier();
        let claims = id
            .claims(&verifier, &pending.nonce)
            .map_err(|_| failure("ID token validation"))?;
        if claims
            .authorized_party()
            .is_some_and(|azp| azp != &self.client_id)
            || claims.issue_time().timestamp() > Timestamp::now().as_second() + 60
        {
            return Err(FAILED);
        }
        if let Some(expected) = claims.access_token_hash() {
            let actual = AccessTokenHash::from_token(
                tokens.access_token(),
                id.signing_alg().map_err(|_| FAILED)?,
                id.signing_key(&verifier).map_err(|_| FAILED)?,
            )
            .map_err(|_| FAILED)?;
            if &actual != expected {
                return Err(FAILED);
            }
        }
        let subject = claims.subject().as_str();
        if !settings::valid_subject(subject) {
            return Err(failure("invalid subject"));
        }
        Ok((subject.to_owned(), pending.setup))
    }
}

#[derive(Deserialize)]
pub struct Start {
    setup: Option<Setup>,
    #[serde(default, rename = "fromAccount")]
    from_account: bool,
}

pub async fn start(State(app): State<App>, Json(body): Json<Start>) -> Result<Response> {
    let provider = app.oidc.load_full().ok_or(Error::MISSING)?;
    let setup = match (initialized(&app.db).await?, body.setup) {
        (false, Some(data)) => Some(validate_setup(&app, data)?),
        (false, None) => return Err(Error::input("bad_token")),
        (true, Some(_)) => return Err(Error::conflict("already_set_up")),
        (true, None) => None,
    };
    let client = provider.client().await?;
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let (url, state, nonce) = client
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .set_pkce_challenge(challenge)
        .url();
    // Keep the browser secret out of the redirect URL and never send the
    // setup token, PKCE verifier or owner details to the identity provider.
    let browser = token();
    let key = hash(&format!("{browser}:{}", state.secret()));
    let mut pending = provider.pending.lock().await;
    pending.retain(|_, p| p.valid());
    if pending.len() >= 256 {
        return Err(Error::LIMIT);
    }
    pending.insert(
        key,
        Pending {
            created: Instant::now(),
            client,
            verifier,
            nonce,
            setup,
            from_account: body.from_account,
        },
    );
    Ok((
        [(header::SET_COOKIE, cookie(&app, COOKIE, &browser, TTL))],
        Json(json!({"url":url.as_str()})),
    )
        .into_response())
}

#[derive(Default, Deserialize)]
pub struct Callback {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
    iss: Option<String>,
}

async fn finish(
    app: &App,
    provider: &Arc<Provider>,
    pending: Pending,
    query: Callback,
) -> Result<String> {
    let (subject, setup) = provider.verify(pending, query).await?;
    let _credentials = app.credentials.lock().await;
    // A settings change may have happened during the exchange with the IdP.
    if !app
        .oidc
        .load()
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, provider))
    {
        return Err(Error::input("oidc_expired"));
    }
    let session = owner_session(app, setup, Some((provider, &subject))).await?;
    app.signal("oidc");
    Ok(session)
}

fn redirect(path: &str) -> Response {
    (
        [(header::REFERRER_POLICY, "no-referrer")],
        Redirect::to(path),
    )
        .into_response()
}

pub async fn callback(
    State(app): State<App>,
    headers: HeaderMap,
    query: std::result::Result<Query<Callback>, QueryRejection>,
) -> Result<Response> {
    let Some(provider) = app.oidc.load_full() else {
        return Ok(redirect("/platform/?oidc=expired"));
    };
    let query = query.map(|Query(query)| query).unwrap_or_default();
    let key = read_cookie(&headers, COOKIE)
        .zip(query.state.as_deref())
        .map(|(browser, state)| hash(&format!("{browser}:{state}")));
    let pending = match key {
        Some(key) => provider.pending.lock().await.remove(&key),
        None => None,
    };
    let Some(pending) = pending.filter(Pending::valid) else {
        return Ok(redirect("/platform/?oidc=expired"));
    };
    let back = move |path: &str| {
        if pending.from_account {
            redirect(&format!("{path}#settings/account"))
        } else {
            redirect(path)
        }
    };
    let mut response = match finish(&app, &provider, pending, query).await {
        Ok(session) => {
            let mut response = back("/platform/");
            response
                .headers_mut()
                .append(header::SET_COOKIE, session.parse().unwrap());
            response
        }
        Err(Error(_, "oidc_denied")) => back("/platform/?oidc=denied"),
        Err(Error(_, "oidc_cancelled")) => back("/platform/?oidc=cancelled"),
        Err(Error(_, "already_set_up" | "oidc_expired")) => back("/platform/?oidc=expired"),
        Err(_) => back("/platform/?oidc=failed"),
    };
    let clear = cookie(&app, COOKIE, "", 0);
    response
        .headers_mut()
        .append(header::SET_COOKIE, clear.parse().unwrap());
    Ok(response)
}
