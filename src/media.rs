use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use http_range_header::parse_range_header;

use crate::{
    App,
    error::{Error, Result},
    storage::{Source, extension, mime},
};

async fn derivative(
    source: &Source,
    revision: &str,
    file: &str,
    headers: &HeaderMap,
) -> Result<Response> {
    let key = source
        .derivative_key(revision, file)
        .await
        .map_err(|_| Error::MISSING)?;
    let etag = format!("\"{revision}-{file}\"");
    if headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|tag| tag == etag.as_str())
    {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response());
    }
    let body = Body::from(source.op.read(&key).await?.to_bytes());
    Response::builder()
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::ETAG, etag)
        .header(header::CACHE_CONTROL, "public, no-cache")
        .body(body)
        .map_err(Error::internal)
}

pub async fn private_thumb(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    let source = app.snapshot.load().source.clone();
    let revision: String =
        sqlx::query_scalar("SELECT revision FROM photos WHERE id=? AND source=?")
            .bind(id)
            .bind(&source.id)
            .fetch_one(&app.db)
            .await?;
    derivative(&source, &revision, "thumb.jpg", &headers).await
}

async fn og(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    let snap = app.snapshot.load_full();
    derivative(&snap.source, &snap.entry(&id)?.revision, "og.jpg", &headers).await
}

async fn original(
    source: &Source,
    key: &str,
    filename: &str,
    headers: &HeaderMap,
    method: Method,
) -> Result<Response> {
    source.guard(key).await.map_err(|_| Error::MISSING)?;
    let stat = source.op.stat(key).await?;
    let size = stat.content_length();
    if size == 0 {
        return Err(Error::MISSING);
    }
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, mime(filename))
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "public, no-cache")
        .header("content-security-policy", "default-src 'none'; sandbox");
    let (start, end) = if let Some(value) = headers.get(header::RANGE) {
        let range = value
            .to_str()
            .ok()
            .and_then(|s| parse_range_header(s).ok())
            .and_then(|p| p.validate(size).ok());
        let Some([range]) = range.as_deref() else {
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{size}"))],
            )
                .into_response());
        };
        let (start, end) = (*range.start(), *range.end());
        builder = builder
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
        (start, end + 1)
    } else {
        (0, size)
    };
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        let stream = source
            .op
            .reader(key)
            .await?
            .into_bytes_stream(start..end)
            .await?;
        Body::from_stream(stream)
    };
    builder
        .header(header::CONTENT_LENGTH, end - start)
        .body(body)
        .map_err(Error::internal)
}

async fn media(
    State(app): State<App>,
    Path((id, file)): Path<(String, String)>,
    headers: HeaderMap,
    method: Method,
) -> Result<Response> {
    let snap = app.snapshot.load_full();
    let entry = snap.entry(&id)?;
    if file == "thumb.jpg" {
        return derivative(&snap.source, &entry.revision, "thumb.jpg", &headers).await;
    }
    let key = if file == format!("original.{}", entry.photo.format.to_ascii_lowercase()) {
        entry.key.as_str()
    } else if let Some(live) = entry.video.as_deref()
        && file == format!("video.{}", extension(live))
    {
        live
    } else {
        return Err(Error::MISSING);
    };
    original(&snap.source, key, &file, &headers, method).await
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/media/{id}/{file}", get(media))
        .route("/og/{id}", get(og))
}
