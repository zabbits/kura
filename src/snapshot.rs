use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{SqlitePool, types::Json};

use crate::{
    App,
    config::{self, Site},
    error::{Error, Result},
    processor::Photo,
    storage::Source,
};

pub struct Snapshot {
    pub source: Arc<Source>,
    pub site: Site,
    pub photos: Vec<Photo>,
    by_id: HashMap<String, usize>,
    pub manifest: String,
}

pub fn inline_json(json: &str) -> String {
    json.replace('&', r"\u0026")
        .replace('<', r"\u003c")
        .replace('>', r"\u003e")
        .replace('\u{2028}', r"\u2028")
        .replace('\u{2029}', r"\u2029")
}

#[derive(Serialize)]
struct Manifest<'a> {
    version: &'static str,
    data: &'a [Photo],
    cameras: Vec<Value>,
    lenses: Vec<Value>,
}

fn devices(photos: &[Photo], lens: bool) -> Vec<Value> {
    let (manufacturer, model) = if lens {
        ("LensMake", "LensModel")
    } else {
        ("Make", "Model")
    };
    let mut out = BTreeMap::new();
    for item in photos {
        let make = item.exif[manufacturer].as_str().unwrap_or("").trim();
        let name = item.exif[model].as_str().unwrap_or("").trim();
        if name.is_empty() || (!lens && make.is_empty()) {
            continue;
        }
        let display = format!("{make} {name}").trim().to_owned();
        out.entry(display.to_lowercase())
            .or_insert_with(|| json!({"make":make,"model":name,"displayName":display}));
    }
    out.into_values().collect()
}

impl Snapshot {
    pub async fn load(db: &SqlitePool, source: Arc<Source>) -> Result<Self> {
        let site = config::get(db, "site").await?;
        let rows: Vec<Json<Photo>> = sqlx::query_scalar(
            "SELECT json_patch(item,edits) FROM photos WHERE source=? AND status='visible'
             ORDER BY created_at DESC,rowid DESC",
        )
        .bind(&source.id)
        .fetch_all(db)
        .await?;
        tokio::task::spawn_blocking(move || {
            let mut photos: Vec<_> = rows.into_iter().map(|v| v.0).collect();
            photos.sort_by(|a, b| b.date_taken.cmp(&a.date_taken));
            let by_id = photos
                .iter()
                .enumerate()
                .map(|(i, p)| (p.id.clone(), i))
                .collect();
            let data = Manifest {
                version: "v10",
                data: &photos,
                cameras: devices(&photos, false),
                lenses: devices(&photos, true),
            };
            let manifest = inline_json(&serde_json::to_string(&data).map_err(Error::internal)?);
            Ok(Self {
                source,
                site,
                photos,
                by_id,
                manifest,
            })
        })
        .await
        .map_err(Error::internal)?
    }

    pub fn photo(&self, id: &str) -> Result<&Photo> {
        self.by_id
            .get(id)
            .map(|i| &self.photos[*i])
            .ok_or(Error::MISSING)
    }
}

impl App {
    // Callers serialize the database change and its publication with the writer lock.
    pub async fn publish(&self, source: Arc<Source>) -> Result<()> {
        self.snapshot
            .store(Arc::new(Snapshot::load(&self.db, source).await?));
        self.signal("library");
        Ok(())
    }

    pub async fn refresh(&self) -> Result<()> {
        let source = self.snapshot.load().source.clone();
        self.publish(source).await
    }
}
