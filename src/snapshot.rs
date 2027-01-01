use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use axum::body::Bytes;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, QueryBuilder, Sqlite, SqlitePool, types::Json};
use tokio::sync::OnceCell;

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
    pub photos: Arc<PhotoIndex>,
    pub home_gzip: [OnceCell<Bytes>; 2],
}

#[derive(FromRow)]
pub struct Entry {
    #[sqlx(json)]
    pub photo: Photo,
    pub key: String,
    pub video: Option<String>,
    pub revision: String,
    created_at: i64,
    rowid: i64,
}

impl Entry {
    fn order(&self) -> (&str, i64, i64) {
        (&self.photo.date_taken, self.created_at, self.rowid)
    }
}

pub struct PhotoIndex {
    entries: Vec<Arc<Entry>>,
    by_id: HashMap<String, usize>,
    manifest: [OnceCell<Bytes>; 2],
    pub size: u64,
    pub tags: Vec<String>,
    pub cameras: Vec<String>,
    pub lenses: Vec<String>,
}

// The manifest viewer highlights JSON as HTML. Escape the original characters
// in both variants so literal text such as "\\u003c" survives unchanged.
pub fn inline_json(mut json: String, viewer: bool) -> String {
    let (amp, lt, gt) = if viewer {
        ("&amp;", "&lt;", "&gt;")
    } else {
        (r"\u0026", r"\u003c", r"\u003e")
    };
    for (ch, escaped) in [
        ('&', amp),
        ('<', lt),
        ('>', gt),
        ('\u{2028}', r"\u2028"),
        ('\u{2029}', r"\u2029"),
    ] {
        // A manifest can be several megabytes. Avoid allocating another copy
        // if it doesn't contain the character being escaped.
        if json.contains(ch) {
            json = json.replace(ch, escaped);
        }
    }
    json
}

#[derive(Serialize)]
struct Manifest<'a> {
    version: &'static str,
    data: &'a [&'a Photo],
    cameras: Vec<Value>,
    lenses: Vec<Value>,
}

fn devices(photos: &[&Photo], lens: bool) -> Vec<Value> {
    let (manufacturer, model) = if lens {
        ("LensMake", "LensModel")
    } else {
        ("Make", "Model")
    };
    let mut out = BTreeMap::new();
    let mut seen = HashSet::new();
    for item in photos {
        let make = item.exif[manufacturer].as_str().unwrap_or("").trim();
        let name = item.exif[model].as_str().unwrap_or("").trim();
        if name.is_empty() || (!lens && make.is_empty()) || !seen.insert((make, name)) {
            continue;
        }
        let display = format!("{make} {name}").trim().to_owned();
        out.entry(display.to_lowercase())
            .or_insert_with(|| json!({"make":make,"model":name,"displayName":display}));
    }
    out.into_values().collect()
}

impl PhotoIndex {
    async fn load(
        db: &SqlitePool,
        source: &str,
        previous: Option<(&Arc<Self>, &HashSet<String>)>,
    ) -> Result<Arc<Self>> {
        let mut query = QueryBuilder::<Sqlite>::new(
            "SELECT p.photo,p.key,p.video,p.revision,p.created_at,p.sequence AS rowid FROM ",
        );
        if let Some((_, ids)) = previous {
            // Start with the changed IDs and look up each one by primary key.
            query
                .push("json_each(")
                .push_bind(Json(ids))
                .push(") ids CROSS JOIN library_photos p ON p.id=ids.value");
        } else {
            query.push("library_photos p");
        }
        query
            .push(" WHERE p.status='visible' AND p.source=")
            .push_bind(source);
        let rows: Vec<Entry> = query.build_query_as().fetch_all(db).await?;
        if let Some((index, ids)) = previous
            && rows.is_empty()
            && ids.iter().all(|id| !index.by_id.contains_key(id))
        {
            return Ok(index.clone());
        }

        let previous = previous.map(|(index, ids)| (index.clone(), ids.clone()));
        tokio::task::spawn_blocking(move || {
            let mut entries = Vec::with_capacity(
                rows.len() + previous.as_ref().map_or(0, |(index, _)| index.len()),
            );
            if let Some((index, ids)) = previous {
                // Also drop unpublished and deleted rows which had no replacement.
                entries.extend(
                    index
                        .entries
                        .iter()
                        .filter(|row| !ids.contains(&row.photo.id))
                        .cloned(),
                );
            }
            entries.extend(rows.into_iter().map(Arc::new));
            Arc::new(Self::build(entries))
        })
        .await
        .map_err(Error::internal)
    }

    fn build(mut entries: Vec<Arc<Entry>>) -> Self {
        // Full loads and partial updates must agree even on ties.
        entries.sort_unstable_by(|a, b| b.order().cmp(&a.order()));
        let mut by_id = HashMap::with_capacity(entries.len());
        let mut tags = BTreeSet::new();
        let mut cameras = BTreeSet::new();
        let mut lenses = BTreeSet::new();
        let mut size = 0;
        for (i, entry) in entries.iter().enumerate() {
            let p = &entry.photo;
            by_id.insert(p.id.clone(), i);
            size += p.size;
            tags.extend(&p.tags);
            if let Some(model) = p.exif["Model"].as_str() {
                cameras.insert(model);
            }
            if let Some(lens) = p.exif["LensModel"].as_str() {
                lenses.insert(lens);
            }
        }
        Self {
            by_id,
            manifest: Default::default(),
            size,
            tags: tags.into_iter().cloned().collect(),
            cameras: cameras.into_iter().map(str::to_owned).collect(),
            lenses: lenses.into_iter().map(str::to_owned).collect(),
            entries,
        }
    }

    async fn serialize(self: &Arc<Self>, viewer: bool) -> Result<Bytes> {
        let photos = self.clone();
        tokio::task::spawn_blocking(move || {
            let data: Vec<_> = photos.iter().collect();
            let manifest = Manifest {
                version: "v10",
                data: &data,
                cameras: devices(&data, false),
                lenses: devices(&data, true),
            };
            let json = serde_json::to_string(&manifest).map_err(Error::internal)?;
            Ok(inline_json(json, viewer).into())
        })
        .await
        .map_err(Error::internal)?
    }

    // A run of edits or background publications only needs one serialization
    // when a visitor next requests a page. Concurrent readers share that work.
    pub async fn manifest(self: &Arc<Self>, viewer: bool) -> Result<Bytes> {
        self.manifest[usize::from(viewer)]
            .get_or_try_init(|| self.serialize(viewer))
            .await
            .cloned()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Photo> {
        self.entries.iter().map(|row| &row.photo)
    }
}

impl Snapshot {
    fn new(source: Arc<Source>, site: Site, photos: Arc<PhotoIndex>) -> Self {
        Self {
            source,
            site,
            photos,
            home_gzip: Default::default(),
        }
    }

    pub async fn load(db: &SqlitePool, source: Arc<Source>) -> Result<Self> {
        let site = config::get(db, "site").await?;
        let photos = PhotoIndex::load(db, &source.id, None).await?;
        // Have the first page ready before accepting traffic from a new source.
        photos.manifest(false).await?;
        Ok(Self::new(source, site, photos))
    }

    pub fn entry(&self, id: &str) -> Result<&Entry> {
        let i = self.photos.by_id.get(id).ok_or(Error::MISSING)?;
        Ok(&self.photos.entries[*i])
    }

    pub fn photo(&self, id: &str) -> Result<&Photo> {
        Ok(&self.entry(id)?.photo)
    }
}

// All photo mutations and publication are serialized by the same lock. Jobs
// can accumulate changes between publications, including across admin edits.
#[derive(Default)]
pub struct Writer {
    pub changed: HashSet<String>,
    pub retired: Vec<String>,
}

impl Writer {
    pub async fn flush(&mut self, app: &App) -> Result<()> {
        if self.changed.is_empty() {
            return Ok(());
        }
        let old = app.snapshot.load_full();
        let photos =
            PhotoIndex::load(&app.db, &old.source.id, Some((&old.photos, &self.changed))).await?;
        if !Arc::ptr_eq(&old.photos, &photos) {
            app.snapshot.store(Arc::new(Snapshot::new(
                old.source.clone(),
                old.site.clone(),
                photos,
            )));
        }
        self.changed.clear();
        app.signal("library");
        Ok(())
    }

    pub fn set_site(&self, app: &App, site: Site) {
        let old = app.snapshot.load();
        app.snapshot.store(Arc::new(Snapshot::new(
            old.source.clone(),
            site,
            old.photos.clone(),
        )));
        app.signal("settings");
    }

    pub async fn set_source(&mut self, app: &App, source: Arc<Source>) -> Result<()> {
        let next = Snapshot::load(&app.db, source).await?;
        config::set(&app.db, "storage", &next.source.config).await?;
        app.snapshot.store(Arc::new(next));
        self.changed.clear();
        app.signal("library");
        Ok(())
    }
}
