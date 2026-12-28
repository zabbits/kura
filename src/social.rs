use std::collections::BTreeSet;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post},
};
use chrono::{SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{FromRow, QueryBuilder, Sqlite, types::Json as DbJson};

use crate::{
    App, auth,
    error::{Error, Result},
    id,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ref {
    ref_key: String,
}

async fn analysis(State(app): State<App>, Query(query): Query<Ref>) -> Result<Json<Value>> {
    app.snapshot.load().photo(&query.ref_key)?;
    let view: i64 = sqlx::query_scalar("SELECT views FROM photos WHERE id=?")
        .bind(&query.ref_key)
        .fetch_one(&app.db)
        .await?;
    let DbJson(reactions): DbJson<Value> =
        sqlx::query_scalar("SELECT json_group_object(emoji,count) FROM reactions WHERE photo_id=?")
            .bind(query.ref_key)
            .fetch_one(&app.db)
            .await?;
    Ok(Json(json!({"data":{"view":view,"reactions":reactions}})))
}

async fn view(State(app): State<App>, Json(data): Json<Ref>) -> Result<StatusCode> {
    app.snapshot.load().photo(&data.ref_key)?;
    sqlx::query("UPDATE photos SET views=views+1 WHERE id=?")
        .bind(data.ref_key)
        .execute(&app.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reaction {
    ref_key: String,
    reaction: String,
    count: Option<u8>,
}

async fn react(State(app): State<App>, Json(data): Json<Reaction>) -> Result<StatusCode> {
    app.snapshot.load().photo(&data.ref_key)?;
    let count = data.count.unwrap_or(1);
    if !(1..=50).contains(&count)
        || !matches!(
            data.reaction.as_str(),
            "👍" | "😍" | "🔥" | "👏" | "🌟" | "🙌"
        )
    {
        return Err(Error::input("bad_reaction"));
    }
    sqlx::query(
        "INSERT INTO reactions VALUES(?,?,?)
         ON CONFLICT(photo_id,emoji) DO UPDATE SET count=reactions.count+excluded.count",
    )
    .bind(data.ref_key)
    .bind(data.reaction)
    .bind(count)
    .execute(&app.db)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    photo_id: Option<String>,
    cursor: Option<i64>,
    limit: Option<u16>,
}

#[derive(FromRow)]
struct Comment {
    row_id: i64,
    id: String,
    photo_id: String,
    user_id: String,
    parent_id: Option<String>,
    content: String,
    created_at: String,
    name: String,
    avatar: Option<String>,
    likes: i64,
    liked: bool,
    title: String,
}

impl Comment {
    fn dto(&self) -> Value {
        let reactions = if self.liked { vec!["like"] } else { vec![] };
        json!({"id":self.id,"photoId":self.photo_id,"parentId":self.parent_id,
            "userId":self.user_id,"content":self.content,"status":"approved",
            "createdAt":self.created_at,"updatedAt":self.created_at,
            "reactionCounts":{"like":self.likes},"viewerReactions":reactions})
    }
}

fn select(user: Option<String>, source: String, admin: bool) -> QueryBuilder<'static, Sqlite> {
    let mut q = QueryBuilder::new(
        "SELECT c.rowid row_id,c.id,c.photo_id,c.user_id,c.parent_id,c.content,c.created_at,
                u.name,u.avatar,json_extract(json_patch(p.item,p.edits),'$.title') title,
                (SELECT count(*) FROM likes WHERE comment_id=c.id) likes,
                EXISTS(SELECT 1 FROM likes WHERE comment_id=c.id AND user_id=",
    );
    q.push_bind(user)
        .push(
            ") liked FROM comments c JOIN people u ON u.id=c.user_id
             JOIN photos p ON p.id=c.photo_id WHERE p.source=",
        )
        .push_bind(source);
    if !admin {
        q.push(" AND p.status='visible'");
    }
    q
}

async fn comments(
    app: &App,
    headers: &HeaderMap,
    page: Page,
    admin: bool,
    only: Option<&str>,
) -> Result<Json<Value>> {
    let snap = app.snapshot.load_full();
    if !admin {
        if !snap.site.comments {
            return Err(Error::MISSING);
        }
        snap.photo(
            page.photo_id
                .as_deref()
                .ok_or(Error::input("missing_photo"))?,
        )?;
    }
    let user = auth::viewer(app, headers).await?;
    let mut q = select(user.clone(), snap.source.id.clone(), admin);
    if let Some(id) = page.photo_id {
        q.push(" AND c.photo_id=").push_bind(id);
    }
    if let Some(max) = page.cursor {
        q.push(" AND c.rowid<").push_bind(max);
    }
    if let Some(id) = only {
        q.push(" AND c.id=").push_bind(id.to_owned());
    }
    let limit = page.limit.unwrap_or(20).clamp(1, 100);
    q.push(" ORDER BY c.rowid DESC LIMIT ").push_bind(limit + 1);
    let mut items: Vec<Comment> = q.build_query_as().fetch_all(&app.db).await?;
    let more = items.len() > limit as usize;
    items.truncate(limit as usize);
    let next = items.last().filter(|_| more).map(|c| c.row_id.to_string());
    let parents: BTreeSet<_> = items.iter().filter_map(|c| c.parent_id.clone()).collect();
    let mut users = json!({});
    let mut relations = json!({});
    let mut comments = vec![];
    for row in &items {
        let mut item = row.dto();
        if admin {
            item["title"] = row.title.clone().into();
        }
        comments.push(item);
        users[&row.user_id] =
            auth::public_profile(&snap.site, &row.user_id, &row.name, row.avatar.as_deref());
    }
    if !parents.is_empty() {
        let mut q = select(user, snap.source.id.clone(), admin);
        q.push(" AND c.id IN (SELECT value FROM json_each(")
            .push_bind(DbJson(parents))
            .push("))");
        for row in q.build_query_as::<Comment>().fetch_all(&app.db).await? {
            relations[&row.id] = row.dto();
            users[&row.user_id] =
                auth::public_profile(&snap.site, &row.user_id, &row.name, row.avatar.as_deref());
        }
    }
    Ok(Json(
        json!({"comments":comments,"users":users,"relations":relations,"nextCursor":next}),
    ))
}

async fn list(
    State(app): State<App>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Result<Json<Value>> {
    comments(&app, &headers, page, false, None).await
}

async fn moderate(
    State(app): State<App>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Result<Json<Value>> {
    comments(&app, &headers, page, true, None).await
}

async fn count(State(app): State<App>, Query(page): Query<Page>) -> Result<Json<Value>> {
    let key = page.photo_id.ok_or(Error::input("missing_photo"))?;
    let snap = app.snapshot.load_full();
    snap.photo(&key)?;
    if !snap.site.comments {
        return Ok(Json(json!({"count":0})));
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM comments WHERE photo_id=?")
        .bind(key)
        .fetch_one(&app.db)
        .await?;
    Ok(Json(json!({"count":count})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewComment {
    photo_id: String,
    parent_id: Option<String>,
    content: String,
}

async fn create(
    State(app): State<App>,
    headers: HeaderMap,
    Json(body): Json<NewComment>,
) -> Result<Json<Value>> {
    let user = auth::viewer(&app, &headers).await?.ok_or(Error::AUTH)?;
    let content = body.content.trim();
    if content.is_empty() || content.chars().count() > 2000 {
        return Err(Error::input("bad_comment"));
    }
    let snap = app.snapshot.load_full();
    if !snap.site.comments {
        return Err(Error::MISSING);
    }
    snap.photo(&body.photo_id)?;
    let id = id();
    let when = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let inserted = sqlx::query(
        "INSERT INTO comments(id,photo_id,user_id,parent_id,content,created_at)
         SELECT ?1,?2,?3,?4,?5,?6 WHERE ?4 IS NULL OR
         EXISTS(SELECT 1 FROM comments WHERE id=?4 AND photo_id=?2)",
    )
    .bind(&id)
    .bind(&body.photo_id)
    .bind(user)
    .bind(body.parent_id)
    .bind(content)
    .bind(when)
    .execute(&app.db)
    .await?
    .rows_affected();
    if inserted == 0 {
        return Err(Error::input("invalid_parent"));
    }
    app.signal("comments");
    comments(
        &app,
        &headers,
        Page {
            photo_id: Some(body.photo_id),
            cursor: None,
            limit: Some(1),
        },
        false,
        Some(&id),
    )
    .await
}

#[derive(Deserialize)]
struct Like {
    reaction: String,
}

async fn like(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(like): Json<Like>,
) -> Result<Json<Value>> {
    if like.reaction != "like" {
        return Err(Error::input("bad_reaction"));
    }
    let user = auth::viewer(&app, &headers).await?.ok_or(Error::AUTH)?;
    let snap = app.snapshot.load_full();
    if !snap.site.comments {
        return Err(Error::MISSING);
    }
    let mut tx = app.db.begin_with("BEGIN IMMEDIATE").await?;
    let photo: String = sqlx::query_scalar("SELECT photo_id FROM comments WHERE id=?")
        .bind(&id)
        .fetch_one(&mut *tx)
        .await?;
    snap.photo(&photo)?;
    let removed = sqlx::query("DELETE FROM likes WHERE comment_id=? AND user_id=?")
        .bind(&id)
        .bind(&user)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if removed == 0 {
        sqlx::query("INSERT INTO likes VALUES(?,?)")
            .bind(&id)
            .bind(&user)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let mut q = select(Some(user), snap.source.id.clone(), false);
    q.push(" AND c.id=").push_bind(id);
    let row: Comment = q.build_query_as().fetch_one(&app.db).await?;
    Ok(Json(json!({"item":row.dto()})))
}

async fn remove(State(app): State<App>, Path(id): Path<String>) -> Result<StatusCode> {
    let source = app.snapshot.load().source.id.clone();
    let n = sqlx::query(
        "DELETE FROM comments WHERE id=? AND photo_id IN (SELECT id FROM photos WHERE source=?)",
    )
    .bind(id)
    .bind(source)
    .execute(&app.db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(Error::MISSING);
    }
    app.signal("comments");
    Ok(StatusCode::NO_CONTENT)
}

pub fn admin_routes() -> Router<App> {
    Router::new()
        .route("/comments", get(moderate))
        .route("/comments/{id}", delete(remove))
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/reactions", get(analysis))
        .route("/api/act/views", post(view))
        .route("/api/reactions/add", post(react))
        .route("/api/comments", get(list).post(create))
        .route("/api/comments/count", get(count))
        .route("/api/comments/{id}/reactions", post(like))
}
