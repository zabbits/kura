use std::{convert::Infallible, fmt::Write as _, io::Write as _, sync::LazyLock};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{OriginalUri, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use flate2::{Compression, write::GzEncoder};
use jiff::{Timestamp, fmt::rfc2822, tz::TimeZone};
use regex::{Captures, Regex};
use serde::Deserialize;
use serde_json::json;
use tower_http::compression::{CompressionLayer, CompressionLevel};

use crate::{
    App, auth,
    config::Site,
    error::{Error, Result},
    processor::Photo,
    snapshot::{Snapshot, inline_json},
    storage::mime,
};

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn settings(site: &Site, origin: &str, social: bool) -> String {
    let config = json!({"useApi":true,"useCloud":social,"useNext":true,"showBadge":false});
    let site = json!({
        "name":site.title,"title":site.title,"description":site.description,"url":origin,"accentColor":site.accent_color,
        "author":{"name":site.author,"avatar":if site.avatar.is_empty(){"/apple-touch-icon.png"}else{&site.avatar},"url":if site.author_url.is_empty(){origin}else{&site.author_url}},
        "social":{"github":site.github,"twitter":site.twitter},
        "map":["maplibre"],"mapStyle":if site.map_style.is_empty(){"builtin"}else{&site.map_style},
        "mapProjection":site.map_projection,"telemetry":{"vibeloft":false},
        "viewer":{"regions":{"accentSource":site.region_accent,"labelPlacement":site.region_labels}},
        "beian":{
            "icp":{"enabled":!site.icp.is_empty(),"number":site.icp},
            "police":{"enabled":!site.police.is_empty(),"number":site.police,
                "code":site.police.chars().filter(char::is_ascii_digit).collect::<String>()}
        }
    });
    format!(
        "window.__CONFIG__={config};window.__SITE_CONFIG__={};",
        inline_json(site.to_string(), false)
    )
}

// Use the same level for cached pages and streamed gallery responses.
const GZIP_LEVEL: u32 = 4;

async fn gzip(parts: [Bytes; 3]) -> Result<Bytes> {
    tokio::task::spawn_blocking(move || {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::new(GZIP_LEVEL));
        for part in parts {
            encoder.write_all(&part)?;
        }
        Ok(encoder.finish()?.into())
    })
    .await
    .map_err(Error::internal)?
}

fn render(
    app: &App,
    snap: &Snapshot,
    path: &str,
    photo: Option<&Photo>,
    social: bool,
    manifest: Bytes,
) -> [Bytes; 3] {
    static SLOTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"/\*KURA_CONFIG\*/|KURA_PAGE_TITLE|KURA_SITE_TITLE|KURA_DESCRIPTION|</head>")
            .unwrap()
    });
    let site = &snap.site;
    let config = settings(site, &app.cfg.origin, social);
    let name = escape(&site.title);
    let title = photo.map_or_else(
        || name.clone(),
        |p| format!("{} · {name}", escape(&p.title)),
    );
    let description = escape(
        photo
            .map(|p| p.description.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&site.description),
    );
    let url = escape(&format!("{}{}", app.cfg.origin, path));
    let mut head = format!(
        r#"<link rel="canonical" href="{url}"><link rel="alternate" type="application/rss+xml" href="/feed.xml" title="{name}"><meta property="og:site_name" content="{name}"><meta property="og:title" content="{title}"><meta property="og:description" content="{description}"><meta property="og:url" content="{url}"><meta property="og:type" content="website">"#
    );
    if let Some(item) = photo.or_else(|| snap.photos.iter().next()) {
        write!(&mut head,r#"<meta property="og:image" content="{}{}"><meta property="og:image:width" content="1200"><meta property="og:image:height" content="628"><meta name="twitter:card" content="summary_large_image">"#,app.cfg.origin,escape(&item.og_image_url)).unwrap();
    }
    head.push_str("</head>");
    let fill = |part: &str| {
        let html = SLOTS
            .replace_all(part, |caps: &Captures| match &caps[0] {
                "/*KURA_CONFIG*/" => config.as_str(),
                "KURA_PAGE_TITLE" => &title,
                "KURA_SITE_TITLE" => &name,
                "KURA_DESCRIPTION" => &description,
                _ => &head,
            })
            .into_owned();
        Bytes::from(html)
    };
    [fill(&app.template[0]), manifest, fill(&app.template[1])]
}

// Only fast-path an explicit, unweighted gzip token. More complex negotiation
// is handled by CompressionLayer, just like on the other routes.
fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| {
            v.split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("gzip"))
        })
}

async fn gallery(
    State(app): State<App>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Result<Response> {
    let snap = app.snapshot.load_full();
    let site = &snap.site;
    let path = uri.path().trim_end_matches('/');
    let photo = path
        .strip_prefix("/photos/")
        .map(|id| snap.photo(id))
        .transpose()?;
    let social = site.comments
        && (app.cfg.github.is_some()
            || auth::viewer(&app, &headers).await?.as_deref() == Some("owner"));
    // The surrounding HTML depends on this page and viewer. All ordinary
    // pages share the same immutable manifest buffer.
    let manifest = snap.photos.manifest(path == "/manifest").await?;
    let parts = || render(&app, &snap, path, photo, social, manifest);
    let builder = Response::builder()
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::VARY, "accept-encoding");
    // Only the social flag varies between viewers on the homepage.
    if path.is_empty() && accepts_gzip(&headers) {
        let compressed = snap.home_gzip[usize::from(social)]
            .get_or_try_init(|| gzip(parts()))
            .await?;
        return builder
            .header(header::CONTENT_ENCODING, "gzip")
            .body(Body::from(compressed.clone()))
            .map_err(Error::internal);
    }
    let chunks = parts();
    builder
        .header(
            header::CONTENT_LENGTH,
            chunks.iter().map(Bytes::len).sum::<usize>(),
        )
        .body(Body::from_stream(futures_util::stream::iter(
            chunks.map(Ok::<_, Infallible>),
        )))
        .map_err(Error::internal)
}

async fn sitemap(State(app): State<App>) -> Response {
    let snap = app.snapshot.load();
    let origin = &app.cfg.origin;
    let mut entries = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"><url><loc>{origin}/</loc></url>"#
    );
    for p in snap.photos.iter() {
        write!(
            entries,
            "<url><loc>{origin}/photos/{}</loc><lastmod>{}</lastmod></url>",
            p.id, p.last_modified
        )
        .unwrap();
    }
    entries.push_str("</urlset>");
    (
        [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
        entries,
    )
        .into_response()
}

fn feed_date(date: &str) -> Option<String> {
    let time = date.parse::<Timestamp>().ok()?;
    // Preserve the leap second recorded by the camera, as in normalize_date.
    if date.ends_with(":60Z") {
        return Some(time.strftime("%a, %-d %b %Y %H:%M:60 +0000").to_string());
    }
    rfc2822::to_string(&time.to_zoned_datetime(TimeZone::UTC)).ok()
}

async fn feed(State(app): State<App>) -> Response {
    let snap = app.snapshot.load();
    let origin = &app.cfg.origin;
    let mut rss = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0" xmlns:atom="http://www.w3.org/2005/Atom"><channel><title>{}</title><description>{}</description><link>{origin}/</link><atom:link href="{origin}/feed.xml" rel="self" type="application/rss+xml"/>"#,
        escape(&snap.site.title),
        escape(&snap.site.description)
    );
    for p in snap.photos.iter().take(50) {
        let url = format!("{origin}/photos/{}", p.id);
        let date = feed_date(&p.date_taken).unwrap_or_default();
        let description = format!(
            r#"<img src="{origin}{}" alt="{}"><p>{}</p>"#,
            p.thumbnail_url,
            escape(&p.title),
            escape(&p.description)
        );
        write!(rss,r#"<item><title>{}</title><link>{url}</link><guid>{url}</guid><pubDate>{date}</pubDate><description>{}</description><enclosure url="{origin}{}" length="{}" type="{}"/></item>"#,escape(&p.title),escape(&description),escape(&p.original_url),p.size,mime(&p.s3_key)).unwrap();
    }
    rss.push_str("</channel></rss>");
    (
        [(header::CONTENT_TYPE, "application/rss+xml; charset=utf-8")],
        rss,
    )
        .into_response()
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Embed {
    id: String,
    ids: String,
    tag: String,
    limit: Option<usize>,
    layout: String,
}

async fn iframe(State(app): State<App>, Query(q): Query<Embed>) -> Result<Html<String>> {
    let snap = app.snapshot.load();
    let limit = q.limit.unwrap_or(12).clamp(1, 60);
    let photos = if !q.id.is_empty() {
        vec![snap.photo(&q.id)?]
    } else if !q.ids.is_empty() {
        q.ids
            .split(',')
            .filter_map(|k| snap.photo(k.trim()).ok())
            .take(limit)
            .collect()
    } else if !q.tag.is_empty() {
        snap.photos
            .iter()
            .filter(|p| p.tags.contains(&q.tag))
            .take(limit)
            .collect()
    } else {
        return Err(Error::input("missing_selection"));
    };
    if photos.is_empty() {
        return Err(Error::MISSING);
    }
    let columns = if q.layout == "column" {
        1
    } else {
        photos.len().min(3)
    };
    let mut html = format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>{}</title><style>body{{margin:0;display:grid;grid-template-columns:repeat({columns},1fr);gap:4px}}img{{display:block;width:100%;height:auto}}a{{align-self:center}}</style></head><body>"#,
        escape(&snap.site.title)
    );
    for p in photos {
        write!(&mut html,r#"<a href="/photos/{}" target="_blank" rel="noopener noreferrer"><img src="{}" width="{}" height="{}" alt="{}"></a>"#,p.id,p.thumbnail_url,p.width,p.height,escape(&p.title)).unwrap();
    }
    html.push_str(r#"<script>new ResizeObserver(()=>parent.postMessage({type:'afilmory:resize',height:document.body.offsetHeight},'*')).observe(document.body)</script></body></html>"#);
    Ok(Html(html))
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/", get(gallery))
        .route("/map", get(gallery))
        .route("/map/", get(gallery))
        .route("/photos/{id}", get(gallery))
        .route("/photos/{id}/", get(gallery))
        .route("/manifest", get(gallery))
        .route("/share/iframe", get(iframe))
        .route("/sitemap.xml", get(sitemap))
        .route("/feed.xml", get(feed))
        .route("/healthz", get(|| async { StatusCode::OK }))
        .layer(CompressionLayer::new().quality(CompressionLevel::Precise(GZIP_LEVEL as i32)))
}

#[cfg(test)]
mod tests {
    use super::feed_date;

    #[test]
    fn rss_dates_preserve_leap_seconds_and_accept_stored_offsets() {
        assert_eq!(
            feed_date("2016-12-31T23:59:60Z").as_deref(),
            Some("Sat, 31 Dec 2016 23:59:60 +0000")
        );
        assert_eq!(
            feed_date("2024-03-01T22:00:00.123456+00:00").as_deref(),
            Some("Fri, 1 Mar 2024 22:00:00 +0000")
        );
    }
}
