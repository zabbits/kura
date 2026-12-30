use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    middleware,
    routing::{get, patch, post},
};
use futures_util::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, QueryBuilder, Sqlite, types::Json as DbJson};

use crate::{
    App, auth,
    config::{self, Site},
    error::{Error, Result},
    id,
    jobs::{self, Work},
    library::Library,
    processor::Photo,
    storage::{Source, Storage},
};

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Filter {
    offset: u32,
    limit: Option<u32>,
    status: String,
    sort: String,
    search: String,
    tag: String,
    camera: String,
    lens: String,
    from: String,
    to: String,
}

#[derive(FromRow, Serialize)]
struct Listing {
    #[sqlx(json)]
    #[serde(flatten)]
    photo: Photo,
    status: String,
    views: i64,
    reactions: i64,
    comments: i64,
}

#[derive(Serialize)]
struct Page {
    items: Vec<Listing>,
    more: bool,
}

async fn photos(State(app): State<App>, Query(q): Query<Filter>) -> Result<Json<Page>> {
    let source = app.snapshot.load().source.id.clone();
    let mut sql = QueryBuilder::<Sqlite>::new(
        "SELECT json_patch(p.item,p.edits) AS photo,p.status,p.views,
        coalesce((SELECT sum(count) FROM reactions WHERE photo_id=p.id),0) reactions,
        (SELECT count(*) FROM comments WHERE photo_id=p.id) comments
        FROM photos p WHERE p.source=",
    );
    sql.push_bind(source)
        .push(" AND p.status=")
        .push_bind(if q.status.is_empty() {
            "visible"
        } else {
            &q.status
        });
    if !q.search.trim().is_empty() {
        sql.push(
            " AND instr(lower(p.key || ' ' ||
               coalesce(json_extract(p.edits,'$.title'),json_extract(p.item,'$.title')) || ' ' ||
               coalesce(json_extract(p.edits,'$.description'),json_extract(p.item,'$.description')) || ' ' ||
               coalesce(json_extract(p.edits,'$.tags'),json_extract(p.item,'$.tags'))),lower(",
        )
        .push_bind(q.search.trim())
        .push("))>0");
    }
    if !q.tag.is_empty() {
        sql.push(" AND EXISTS(SELECT 1 FROM json_each(coalesce(json_extract(p.edits,'$.tags'),json_extract(p.item,'$.tags'))) WHERE value=")
            .push_bind(&q.tag)
            .push(")");
    }
    for (value, clause) in [
        (&q.camera, " AND json_extract(p.item,'$.exif.Model')="),
        (&q.lens, " AND json_extract(p.item,'$.exif.LensModel')="),
        (
            &q.from,
            " AND substr(json_extract(p.item,'$.dateTaken'),1,10)>=",
        ),
        (
            &q.to,
            " AND substr(json_extract(p.item,'$.dateTaken'),1,10)<=",
        ),
    ] {
        if !value.is_empty() {
            sql.push(clause).push_bind(value);
        }
    }
    sql.push(match q.sort.as_str() {
        "taken" => " ORDER BY json_extract(p.item,'$.dateTaken') DESC,p.rowid DESC",
        "views" => " ORDER BY p.views DESC,p.rowid DESC",
        "name" => " ORDER BY p.key COLLATE NOCASE,p.rowid DESC",
        _ => " ORDER BY p.created_at DESC,p.rowid DESC",
    });
    let limit = q.limit.unwrap_or(100).clamp(1, 250);
    sql.push(" LIMIT ")
        .push_bind(limit + 1)
        .push(" OFFSET ")
        .push_bind(q.offset);
    let mut rows: Vec<Listing> = sql.build_query_as().fetch_all(&app.db).await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    Ok(Json(Page { items: rows, more }))
}

async fn summary(State(app): State<App>) -> Result<Json<Value>> {
    let snap = app.snapshot.load_full();
    // Drive the joins from the interactions, so an empty comments table does
    // not require looking up every photo in a large library.
    let (removed, missing, views, comments, reactions): (i64, i64, i64, i64, i64) =
        sqlx::query_as(
        "SELECT count(*) FILTER(WHERE status='removed'),count(*) FILTER(WHERE status='missing'),
        coalesce(sum(views) FILTER(WHERE status='visible'),0),
        (SELECT count(*) FROM comments c CROSS JOIN photos p ON p.id=c.photo_id WHERE p.source=?1),
        (SELECT coalesce(sum(r.count),0) FROM reactions r CROSS JOIN photos p ON p.id=r.photo_id WHERE p.source=?1 AND p.status='visible')
        FROM photos WHERE source=?1",
    )
    .bind(&snap.source.id)
    .fetch_one(&app.db)
    .await?;
    let photos = &snap.photos;
    Ok(Json(json!({
        "visible": photos.len(), "removed": removed, "missing": missing,
        "views": views, "size": photos.size, "comments": comments, "reactions": reactions,
        "tags": photos.tags, "cameras": photos.cameras, "lenses": photos.lenses
    })))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Edits {
    title: String,
    description: String,
    tags: Vec<String>,
}

async fn edit(
    State(app): State<App>,
    Path(id): Path<String>,
    Json(mut data): Json<Edits>,
) -> Result<StatusCode> {
    data.title = data.title.trim().to_owned();
    if data.title.is_empty()
        || data.title.len() > 1000
        || data.description.len() > 10000
        || !jobs::tags_ok(&data.tags)
    {
        return Err(Error::input("invalid_form"));
    }
    let mut writer = app.writer.lock().await;
    let source = app.snapshot.load().source.id.clone();
    let changed = sqlx::query("UPDATE photos SET edits=? WHERE id=? AND source=?")
        .bind(DbJson(data))
        .bind(&id)
        .bind(source)
        .execute(&app.db)
        .await?
        .rows_affected();
    if changed == 0 {
        return Err(Error::MISSING);
    }
    writer.changed.insert(id);
    writer.flush(&app).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Action {
    Remove,
    Restore,
    Delete,
    Rebuild,
    AddTags,
    RemoveTags,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    action: Action,
    ids: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
}

// Keep stale previews out of the gallery if files were moved or replaced
// while unpublished. A subsequent sync will re-import the current originals.
async fn stale_originals(app: &App, ids: &[String], source: Arc<Source>) -> Result<Vec<String>> {
    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT id,key,stamp,json_extract(item,'$.video.s3Key') FROM photos
         WHERE source=? AND status='removed' AND id IN (SELECT value FROM json_each(?))",
    )
    .bind(&source.id)
    .bind(DbJson(ids))
    .fetch_all(&app.db)
    .await?;
    if rows.len() != ids.len() {
        return Err(Error::MISSING);
    }
    let library = &Library::new(app, source);
    let changed = stream::iter(rows)
        .map(|(id, key, stamp, video)| async move {
            let stale = match library.metadata(&key, video.as_deref()).await {
                Ok((current, _)) => current != stamp,
                Err(e)
                    if e.downcast_ref::<opendal::Error>()
                        .is_some_and(|e| e.kind() == opendal::ErrorKind::NotFound) =>
                {
                    true
                }
                Err(_) => return Err(Error::input("storage_failed")),
            };
            Ok(stale.then_some(id))
        })
        .buffer_unordered(8)
        .try_collect::<Vec<_>>()
        .await?;
    Ok(changed.into_iter().flatten().collect())
}

async fn batch(State(app): State<App>, Json(body): Json<Batch>) -> Result<Json<Value>> {
    let Batch { action, ids, tags } = body;
    if ids.len() > 5000
        || (ids.is_empty() && !matches!(action, Action::Rebuild))
        || !jobs::tags_ok(&tags)
    {
        return Err(Error::input("invalid_selection"));
    }
    let store = app.snapshot.load().source.clone();
    let source = store.id.clone();
    let mut stale = vec![];
    match action {
        Action::Rebuild => return jobs::enqueue(&app, &source, &id(), Work::Rebuild { ids }).await,
        Action::Delete => return jobs::enqueue(&app, &source, &id(), Work::Delete { ids }).await,
        Action::Restore => stale = stale_originals(&app, &ids, store).await?,
        _ => {}
    }
    let mut writer = app.writer.lock().await;
    if source != app.snapshot.load().source.id {
        return Err(Error::conflict("source_changed"));
    }
    let mut tx = app.db.begin_with("BEGIN IMMEDIATE").await?;
    match action {
        Action::Remove | Action::Restore => {
            let status = if matches!(action, Action::Remove) {
                "removed"
            } else {
                "visible"
            };
            let n = sqlx::query(
                "UPDATE photos SET status=CASE
                WHEN id IN (SELECT value FROM json_each(?)) THEN 'missing' ELSE ? END
                WHERE source=? AND id IN (SELECT value FROM json_each(?))",
            )
            .bind(DbJson(&stale))
            .bind(status)
            .bind(&source)
            .bind(DbJson(&ids))
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if n != ids.len() as u64 {
                return Err(Error::MISSING);
            }
        }
        Action::AddTags | Action::RemoveTags => {
            let mut items: Vec<(String, DbJson<Vec<String>>)> = sqlx::query_as(
                "SELECT id,coalesce(json_extract(edits,'$.tags'),json_extract(item,'$.tags')) FROM photos
                 WHERE source=? AND id IN (SELECT value FROM json_each(?))",
            )
            .bind(&source)
            .bind(DbJson(&ids))
            .fetch_all(&mut *tx)
            .await?;
            if items.len() != ids.len() {
                return Err(Error::MISSING);
            }
            for (_, DbJson(names)) in &mut items {
                if matches!(action, Action::AddTags) {
                    for tag in &tags {
                        if !names.contains(tag) {
                            names.push(tag.clone());
                        }
                    }
                } else {
                    names.retain(|t| !tags.contains(t));
                }
                if !jobs::tags_ok(names) {
                    return Err(Error::input("bad_tags"));
                }
            }
            // Bind bounded batches rather than sending a separate statement
            // to the SQLite worker for every selected photo.
            for chunk in items.chunks(128) {
                sqlx::query(
                    "UPDATE photos SET edits=json_set(edits,'$.tags',json_extract(u.value,'$[1]'))
                     FROM json_each(?) u WHERE photos.id=json_extract(u.value,'$[0]')",
                )
                .bind(DbJson(chunk))
                .execute(&mut *tx)
                .await?;
            }
        }
        _ => unreachable!(),
    }
    tx.commit().await?;
    writer.changed.extend(ids);
    writer.flush(&app).await?;
    Ok(Json(json!({"ok":true,"needsSync":stale.len()})))
}

async fn settings(State(app): State<App>) -> Result<Json<Value>> {
    let oidc = auth::oidc::for_browser(&app).await?;
    let snap = app.snapshot.load();
    Ok(Json(json!({
        "site": snap.site, "storage": snap.source.config.for_browser(), "oidc": oidc,
        "origin": app.cfg.origin, "localRoot": app.cfg.photos
    })))
}

async fn site(State(app): State<App>, Json(data): Json<Site>) -> Result<StatusCode> {
    if !data.valid() {
        return Err(Error::input("invalid_form"));
    }
    let writer = app.writer.lock().await;
    config::set(&app.db, "site", &data).await?;
    writer.set_site(&app, data);
    Ok(StatusCode::NO_CONTENT)
}

async fn open(app: &App, storage: Storage) -> Result<Arc<Source>> {
    let config = storage
        .normalized(&app.snapshot.load().source.config)
        .map_err(|_| Error::input("invalid_storage"))?;
    let source = Source::open(&app.cfg, config)
        .await
        .map_err(|_| Error::input("invalid_storage"))?;
    source
        .test()
        .await
        .map_err(|_| Error::input("storage_failed"))?;
    Ok(Arc::new(source))
}

async fn test(State(app): State<App>, Json(data): Json<Storage>) -> Result<StatusCode> {
    open(&app, data).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn save_storage(State(app): State<App>, Json(data): Json<Storage>) -> Result<StatusCode> {
    let source = open(&app, data).await?;
    let mut writer = app.writer.lock().await;
    if jobs::busy(&app).await? {
        return Err(Error::conflict("jobs_running"));
    }
    writer.set_source(&app, source).await?;
    app.signal("settings");
    app.signal("jobs");
    Ok(StatusCode::NO_CONTENT)
}

pub fn routes(app: &App) -> Router<App> {
    Router::new()
        .merge(jobs::routes(app.cfg.max_bytes))
        .merge(crate::social::admin_routes())
        .route("/summary", get(summary))
        .route("/photos", get(photos))
        .route("/photos/{id}", patch(edit))
        .route("/photos/{id}/thumb", get(crate::media::private_thumb))
        .route("/photos/batch", post(batch))
        .route("/settings", get(settings).put(site))
        .route("/settings/oidc", axum::routing::put(auth::oidc::save))
        .route("/storage", axum::routing::put(save_storage))
        .route("/storage/test", post(test))
        .route("/password", post(auth::password))
        .route("/password-login", post(auth::password_login))
        .route_layer(middleware::from_fn_with_state(app.clone(), auth::owner))
}
