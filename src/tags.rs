use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, patch, post},
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqliteConnection, types::Json as DbJson};

use crate::{
    App,
    error::{Error, Result},
};

pub const LIMIT: usize = 100;

pub fn valid(name: &str) -> bool {
    !name.is_empty() && name.len() <= 255 && !name.chars().any(char::is_control)
}

pub fn normalize(names: &mut Vec<String>) -> Result<()> {
    if names.len() > LIMIT {
        return Err(Error::input("bad_tags"));
    }
    let mut seen = std::collections::HashSet::new();
    for name in names.iter_mut() {
        *name = name.trim().to_owned();
        if !valid(name) {
            return Err(Error::input("bad_tags"));
        }
    }
    names.retain(|s| seen.insert(s.clone()));
    Ok(())
}

// Edits, batch operations, first publication and duplicate uploads share
// the same transaction as their tag changes. The caller scopes photo IDs.
pub async fn add(
    db: &mut SqliteConnection,
    source: &str,
    ids: &[String],
    names: &[String],
) -> Result<u64> {
    if names.is_empty() {
        return Ok(0);
    }
    sqlx::query("INSERT OR IGNORE INTO tags(source,name) SELECT ?,value FROM json_each(?)")
        .bind(source)
        .bind(DbJson(names))
        .execute(&mut *db)
        .await?;
    let added = sqlx::query(
        "INSERT OR IGNORE INTO photo_tags(photo_id,tag_id)
         SELECT p.value,t.id FROM json_each(?) p CROSS JOIN json_each(?) n
         JOIN tags t ON t.source=? AND t.name=n.value ORDER BY p.key,n.key",
    )
    .bind(DbJson(ids))
    .bind(DbJson(names))
    .bind(source)
    .execute(&mut *db)
    .await?
    .rows_affected();
    if added > 0
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM json_each(?) p WHERE
         (SELECT count(*) FROM photo_tags WHERE photo_id=p.value)>?)",
        )
        .bind(DbJson(ids))
        .bind(LIMIT as i64)
        .fetch_one(&mut *db)
        .await?
    {
        return Err(Error::input("bad_tags"));
    }
    Ok(added)
}

#[derive(FromRow, Serialize)]
struct Tag {
    id: i64,
    name: String,
    count: i64,
    visible: i64,
    removed: i64,
    missing: i64,
}

async fn list(State(app): State<App>) -> Result<Json<Vec<Tag>>> {
    let source = app.snapshot.load().source.id.clone();
    Ok(Json(
        sqlx::query_as(
            "SELECT t.id,t.name,count(p.id) count,
           count(*) FILTER(WHERE p.status='visible') visible,
           count(*) FILTER(WHERE p.status='removed') removed,
           count(*) FILTER(WHERE p.status='missing') missing
         FROM tags t LEFT JOIN photo_tags pt ON pt.tag_id=t.id
         LEFT JOIN photos p ON p.id=pt.photo_id
         WHERE t.source=? GROUP BY t.id ORDER BY t.name COLLATE NOCASE,t.id",
        )
        .bind(source)
        .fetch_all(&app.db)
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Name {
    name: String,
}

impl Name {
    fn checked(&self) -> Result<&str> {
        let name = self.name.trim();
        if !valid(name) {
            return Err(Error::input("bad_tags"));
        }
        Ok(name)
    }
}

async fn create(State(app): State<App>, Json(data): Json<Name>) -> Result<StatusCode> {
    let _writer = app.writer.lock().await;
    let source = app.snapshot.load().source.id.clone();
    let inserted = sqlx::query("INSERT OR IGNORE INTO tags(source,name) VALUES(?,?)")
        .bind(source)
        .bind(data.checked()?)
        .execute(&app.db)
        .await?
        .rows_affected();
    if inserted == 0 {
        return Err(Error::conflict("tag_exists"));
    }
    app.signal("tags");
    Ok(StatusCode::NO_CONTENT)
}

enum Action<'a> {
    Rename(&'a str),
    Merge(i64),
    Delete,
}

async fn change(app: &App, id: i64, action: Action<'_>) -> Result<StatusCode> {
    let mut writer = app.writer.lock().await;
    let source = app.snapshot.load().source.id.clone();
    let mut tx = app.db.begin_with("BEGIN IMMEDIATE").await?;
    let check = "SELECT name FROM tags WHERE source=? AND id=?";
    let old: String = sqlx::query_scalar(check)
        .bind(&source)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if matches!(&action, Action::Rename(name) if *name == old) {
        return Ok(StatusCode::NO_CONTENT);
    }
    let photos: Vec<String> = sqlx::query_scalar("SELECT photo_id FROM photo_tags WHERE tag_id=?")
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
    let replacement = match action {
        Action::Rename(name) => {
            let n = sqlx::query("UPDATE OR IGNORE tags SET name=? WHERE id=?")
                .bind(name)
                .bind(id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            if n == 0 {
                return Err(Error::conflict("tag_exists"));
            }
            Some(name.to_owned())
        }
        Action::Merge(_) | Action::Delete => {
            let mut replacement: Option<String> = None;
            if let Action::Merge(target) = action {
                if target == id {
                    return Err(Error::input("bad_tags"));
                }
                replacement = Some(
                    sqlx::query_scalar(check)
                        .bind(&source)
                        .bind(target)
                        .fetch_one(&mut *tx)
                        .await?,
                );
                // If the target is already present, deleting the old tag
                // cascades only the redundant association.
                sqlx::query("UPDATE OR IGNORE photo_tags SET tag_id=? WHERE tag_id=?")
                    .bind(target)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query("DELETE FROM tags WHERE id=?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            replacement
        }
    };
    // Queued uploads keep tag names until publication. Update pending
    // selections too, so a late publication or retry cannot undo this edit.
    sqlx::query(
        "UPDATE job_files AS f SET tags=(
            SELECT json_group_array(CASE WHEN value=?1 THEN ?2 ELSE value END ORDER BY key)
            FROM json_each(f.tags)
            WHERE value!=?1 OR (?2 IS NOT NULL AND ?2 NOT IN (SELECT value FROM json_each(f.tags)))
         )
         WHERE f.state!='done' AND ?1 IN (SELECT value FROM json_each(f.tags))
           AND EXISTS(SELECT 1 FROM jobs WHERE id=f.job_id AND source=?3)",
    )
    .bind(old)
    .bind(replacement)
    .bind(&source)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    writer.changed.extend(photos);
    writer.flush(app).await?;
    app.signal("tags");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Merge {
    target_id: i64,
}

async fn rename(
    State(app): State<App>,
    Path(id): Path<i64>,
    Json(data): Json<Name>,
) -> Result<StatusCode> {
    change(&app, id, Action::Rename(data.checked()?)).await
}

async fn merge(
    State(app): State<App>,
    Path(id): Path<i64>,
    Json(data): Json<Merge>,
) -> Result<StatusCode> {
    change(&app, id, Action::Merge(data.target_id)).await
}

async fn delete(State(app): State<App>, Path(id): Path<i64>) -> Result<StatusCode> {
    change(&app, id, Action::Delete).await
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/tags", get(list).post(create))
        .route("/tags/{id}", patch(rename).delete(delete))
        .route("/tags/{id}/merge", post(merge))
}
