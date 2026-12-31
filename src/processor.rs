mod images;

use std::{collections::BTreeSet, path::Path, process::Output, sync::LazyLock, time::Duration};

use anyhow::{Context, Result, ensure};
use jiff::{
    civil::{Date, DateTime},
    fmt::strtime,
    tz::Offset,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt},
    process::Command,
};

use crate::{
    config::{Config, Site},
    storage::{digest_file, extension},
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Photo {
    pub id: String,
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub date_taken: String,
    pub original_url: String,
    pub thumbnail_url: String,
    pub og_image_url: String,
    pub width: u32,
    pub height: u32,
    pub aspect_ratio: f64,
    pub format: String,
    pub last_modified: String,
    pub size: u64,
    pub digest: String,
    pub s3_key: String,
    pub exif: Value,
    pub location: Value,
    pub keywords: Vec<String>,
    pub regions: Vec<Value>,
    pub tone_analysis: Value,
    pub thumb_hash: String,
    #[serde(rename = "isHDR")]
    pub hdr: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<Value>,
}

impl Photo {
    pub fn live_key(&self) -> Option<&str> {
        self.video.as_ref()?.get("s3Key")?.as_str()
    }
}

const EXIF_FIELDS: &str = "Orientation# Make Model Software Artist Copyright
ExposureTime FNumber ExposureProgram ISO ShutterSpeedValue ApertureValue BrightnessValue
ExposureCompensation MaxApertureValue OffsetTime OffsetTimeOriginal OffsetTimeDigitized
LightSource Flash FocalLength FocalLengthIn35mmFormat LensMake LensModel ColorSpace ExposureMode
SceneCaptureType MeteringMode WhiteBalance WBShiftAB WBShiftGM WhiteBalanceBias FlashMeteringMode
SensingMethod FocalPlaneXResolution FocalPlaneYResolution Aperture ScaleFactor35efl ShutterSpeed
LightValue Rating GPSAltitude# GPSAltitudeRef GPSLatitude# GPSLatitudeRef GPSLongitude# GPSLongitudeRef
MPImageType UniformResourceName MotionPhoto MotionPhotoVersion MotionPhotoPresentationTimestampUs
ContainerDirectory MicroVideo MicroVideoVersion MicroVideoOffset MicroVideoPresentationTimestampUs
Subject Keywords WeightedFlatSubject HierarchicalSubject RegionInfo DateTimeOriginal DateTimeDigitized
FilmMode GrainEffectRoughness GrainEffectSize ColorChromeEffect ColorChromeFXBlue WhiteBalanceFineTune
DynamicRange HighlightTone ShadowTone Saturation Sharpness NoiseReduction Clarity ColorTemperature
DevelopmentDynamicRange DynamicRangeSetting CreativeStyle PictureEffect HDR SoftSkinEffect";

async fn command(cmd: &mut Command) -> Result<Output> {
    let result =
        tokio::time::timeout(Duration::from_secs(90), cmd.kill_on_drop(true).output()).await??;
    ensure!(
        result.status.success(),
        "ExifTool failed: {}",
        String::from_utf8_lossy(&result.stderr)
            .chars()
            .take(350)
            .collect::<String>()
    );
    Ok(result)
}

pub async fn check_exiftool(cfg: &Config) -> Result<()> {
    command(Command::new(&cfg.exiftool).arg("-ver"))
        .await
        .context("Install ExifTool or set EXIFTOOL_PATH")?;
    Ok(())
}

fn normalize_date(date: &str, offset: Option<&str>) -> Option<String> {
    let date = date.trim();
    let local = DateTime::strptime("%Y:%m:%d %H:%M:%S", date).ok()?;
    // EXIF offsets use ±HH:MM. Keep UTC as the fallback for missing or invalid tags.
    let offset = offset
        .filter(|s| s.len() == 6)
        .and_then(|s| strtime::parse("%:z", s).ok()?.offset())
        .filter(|o| o.seconds().abs() < 24 * 3600)
        .unwrap_or(Offset::UTC);
    let utc = offset.to_timestamp(local).ok()?;
    // Jiff clamps leap seconds to 59. Whole-minute offsets preserve the seconds field.
    if date.ends_with(":60") {
        return Some(utc.strftime("%FT%H:%M:60Z").to_string());
    }
    Some(utc.to_string())
}

async fn read_exif(cfg: &Config, input: &Path) -> Result<Value> {
    let output = command(
        Command::new(&cfg.exiftool)
            .args(["-j", "-struct", "-charset", "filename=UTF8"])
            .args(EXIF_FIELDS.split_whitespace().map(|s| format!("-{s}")))
            .arg(input),
    )
    .await?;
    let mut exif = serde_json::from_slice::<Vec<Value>>(&output.stdout)?
        .pop()
        .context("No metadata")?;
    let obj = exif.as_object_mut().context("Invalid ExifTool response")?;
    for field in ["SourceFile", "Warning", "Error"] {
        obj.remove(field);
    }
    // Numeric camera and lens names can be serialized as numbers by ExifTool.
    for field in [
        "Make",
        "Model",
        "LensMake",
        "LensModel",
        "Artist",
        "Software",
        "Copyright",
    ] {
        if let Some(value) = obj.get_mut(field)
            && value.is_number()
        {
            *value = Value::String(value.to_string());
        }
    }
    for (key, zone) in [
        ("DateTimeOriginal", "OffsetTimeOriginal"),
        ("DateTimeDigitized", "OffsetTimeDigitized"),
    ] {
        if let Some(t) = obj
            .remove(key)
            .and_then(|v| normalize_date(v.as_str()?, obj.get(zone).and_then(Value::as_str)))
        {
            obj.insert(key.into(), Value::String(t));
        }
    }
    if obj.contains_key("FilmMode") {
        let mut recipe = json!({});
        const FUJI_FIELDS: &str = "FilmMode GrainEffectRoughness GrainEffectSize ColorChromeEffect
            ColorChromeFXBlue WhiteBalance WhiteBalanceFineTune DynamicRange HighlightTone ShadowTone
            Saturation Sharpness NoiseReduction Clarity ColorTemperature DevelopmentDynamicRange
            DynamicRangeSetting";
        for field in FUJI_FIELDS.split_whitespace() {
            if let Some(v) = obj.get(field) {
                let name = if field == "ColorChromeFXBlue" {
                    "ColorChromeFxBlue"
                } else {
                    field
                };
                recipe[name] = v.clone();
            }
        }
        obj.insert("FujiRecipe".into(), recipe);
    }
    if obj.contains_key("CreativeStyle") {
        let mut recipe = json!({});
        for field in ["CreativeStyle", "PictureEffect", "HDR", "SoftSkinEffect"] {
            if let Some(v) = obj.remove(field) {
                recipe[if field == "HDR" { "Hdr" } else { field }] = v;
            }
        }
        obj.insert("SonyRecipe".into(), recipe);
    }
    Ok(exif)
}

fn keywords(exif: &Value) -> Vec<String> {
    let mut set = BTreeSet::new();
    for key in [
        "Subject",
        "Keywords",
        "HierarchicalSubject",
        "WeightedFlatSubject",
    ] {
        let field = &exif[key];
        for value in field
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(std::slice::from_ref(field))
        {
            if let Some(word) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                set.insert(word.to_owned());
            }
        }
    }
    set.into_iter().collect()
}

fn regions(info: &Value) -> Vec<Value> {
    let d = &info["AppliedToDimensions"];
    let dimensions = if d["W"].is_number() && d["H"].is_number() {
        json!({"width":d["W"],"height":d["H"],"unit":d["Unit"].as_str().unwrap_or("pixel")})
    } else {
        Value::Null
    };
    let mut regions = Vec::new();
    if let Some(list) = info["RegionList"].as_array() {
        for region in list {
            let a = &region["Area"];
            let name = region["Name"].as_str().unwrap_or_default().trim();
            let kind = region["Type"].as_str().unwrap_or_default().trim();
            let kind = kind
                .strip_suffix(')')
                .and_then(|t| t.rsplit_once('('))
                .map_or(kind, |(_, label)| label.trim());
            let area = if ["X", "Y", "W", "H"].iter().all(|k| a[*k].is_number()) {
                json!({"x":a["X"],"y":a["Y"],"width":a["W"],"height":a["H"],"unit":a["Unit"].as_str().unwrap_or("normalized")})
            } else {
                Value::Null
            };
            if name.is_empty() && kind.is_empty() && area.is_null() {
                continue;
            }
            let mut region = json!({"name":name,"area":area,"appliedToDimensions":dimensions});
            if !kind.is_empty() {
                region["type"] = kind.into();
            }
            regions.push(region);
        }
    }
    regions
}

fn location(exif: &Value) -> Value {
    let (Some(mut lat), Some(mut lon)) =
        (exif["GPSLatitude"].as_f64(), exif["GPSLongitude"].as_f64())
    else {
        return Value::Null;
    };
    if exif["GPSLatitudeRef"]
        .as_str()
        .is_some_and(|s| s.starts_with('S'))
    {
        lat = -lat.abs();
    }
    if exif["GPSLongitudeRef"]
        .as_str()
        .is_some_and(|s| s.starts_with('W'))
    {
        lon = -lon.abs();
    }
    if lat.abs() > 90.0 || lon.abs() > 180.0 {
        return Value::Null;
    }
    json!({"latitude":lat,"longitude":lon})
}

pub fn video_header(head: &[u8]) -> bool {
    head.len() >= 32
        && &head[4..8] == b"ftyp"
        && !matches!(&head[8..12], b"heic" | b"avif" | b"mif1")
}

async fn valid_video(path: &Path, offset: u64) -> bool {
    async fn check(path: &Path, offset: u64) -> std::io::Result<bool> {
        let mut f = fs::File::open(path).await?;
        f.seek(std::io::SeekFrom::Start(offset)).await?;
        let mut head = [0; 32];
        f.read_exact(&mut head).await?;
        Ok(video_header(&head))
    }
    check(path, offset).await.unwrap_or(false)
}

async fn motion(path: &Path, size: u64, exif: &Value) -> Option<Value> {
    let modern = exif["ContainerDirectory"]
        .as_array()
        .and_then(|list| {
            list.iter()
                .find(|entry| entry["Item"]["Semantic"] == "MotionPhoto")
        })
        .and_then(|entry| entry["Item"]["Length"].as_u64());
    let legacy = exif["MicroVideoOffset"].as_u64();
    let length = modern.or(legacy)?;
    for offset in [size.checked_sub(length)?, length] {
        if offset > 0 && size - offset >= 32 && valid_video(path, offset).await {
            let mut result = json!({"type":"motion-photo","offset":offset,"size":size-offset});
            if let Some(ts) = exif["MotionPhotoPresentationTimestampUs"]
                .as_i64()
                .or_else(|| exif["MicroVideoPresentationTimestampUs"].as_i64())
            {
                result["presentationTimestamp"] = ts.into();
            }
            return Some(result);
        }
    }
    None
}

fn name_and_date(key: &str, exif: &Value, modified: &str) -> (String, String) {
    static DATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[0-9]{4}-[0-9]{2}-[0-9]{2}").unwrap());
    static CLEAN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)[0-9]+views?|[-_]+").unwrap());
    let stem = Path::new(key)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let date = exif["DateTimeOriginal"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            let d = DATE.find(&stem)?.as_str();
            d.parse::<Date>().ok()?;
            Some(format!("{d}T00:00:00Z"))
        })
        .unwrap_or_else(|| modified.to_owned());
    let name = CLEAN
        .replace_all(&DATE.replace_all(&stem, ""), " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (
        if name.is_empty() {
            stem.into_owned()
        } else {
            name
        },
        date,
    )
}

pub struct Input<'a> {
    pub file: &'a Path,
    pub key: &'a str,
    pub id: &'a str,
    pub modified: &'a str,
    pub live_key: Option<&'a str>,
}

pub struct Processed {
    pub photo: Photo,
    pub thumb: Vec<u8>,
    pub card: Vec<u8>,
}

pub async fn process(
    cfg: &Config,
    site: &Site,
    decoder: &tokio::sync::Mutex<()>,
    input: Input<'_>,
) -> Result<Processed> {
    let Input {
        file,
        key,
        id,
        modified,
        live_key,
    } = input;
    let size = fs::metadata(file).await?.len();
    ensure!(
        size > 0 && size <= cfg.max_bytes as u64,
        "Invalid image size"
    );
    let ext = extension(key);
    let (mut exif, digest) = tokio::try_join!(read_exif(cfg, file), digest_file(file))?;
    let orientation = exif["Orientation"]
        .as_u64()
        .and_then(|n| u8::try_from(n).ok())
        .unwrap_or(1);
    let source = file.to_owned();
    let (edge, quality) = (site.thumb_size, site.quality);
    let format = ext.to_ascii_uppercase();
    // Overlap metadata and storage I/O, but decode only one image at a time.
    let permit = decoder.lock().await;
    let images::Rendered {
        thumb,
        card,
        width,
        height,
        thumb_hash,
        tone_analysis,
    } = tokio::task::spawn_blocking(move || {
        images::render(&source, &ext, orientation, edge, quality)
    })
    .await??;
    drop(permit);
    let keywords = keywords(&exif);
    let regions = regions(&exif["RegionInfo"]);
    let mut tags = BTreeSet::from_iter(keywords.iter().cloned());
    if let Some((dirs, _)) = key.rsplit_once('/') {
        tags.extend(dirs.split('/').map(str::to_string));
    }
    let (title, date_taken) = name_and_date(key, &exif, modified);
    let location = location(&exif);
    let hdr = exif["MPImageType"] == "Gain Map Image"
        || exif["UniformResourceName"] == "urn:iso:std:iso:ts:21496:-1"
        || exif["ContainerDirectory"]
            .as_array()
            .is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry["Item"]["Semantic"] == "GainMap"
                        && entry["Item"]["Length"].as_u64().is_some_and(|len| len > 0)
                })
            })
        || exif["UniformResourceName"]
            .as_str()
            .is_some_and(|s| s.contains("hdrgainmap"));
    let rev = crate::id();
    let embedded = motion(file, size, &exif).await;
    ensure!(
        embedded.is_none() || live_key.is_none(),
        "Conflicting video sources"
    );
    let video = if let Some(live) = live_key {
        Some(
            json!({"type":"live-photo","videoUrl":format!("/media/{id}/video.{}?v={rev}",extension(live)),"s3Key":live}),
        )
    } else {
        embedded
    };
    let obj = exif.as_object_mut().unwrap();
    for k in [
        "RegionInfo",
        "Subject",
        "Keywords",
        "WeightedFlatSubject",
        "HierarchicalSubject",
        "ContainerDirectory",
    ] {
        obj.remove(k);
    }
    if obj.is_empty() {
        exif = Value::Null;
    }
    let photo = Photo {
        id: id.into(),
        title,
        date_taken,
        description: String::new(),
        tags: tags.into_iter().collect(),
        original_url: format!("/media/{id}/original.{}?v={rev}", extension(key)),
        thumbnail_url: format!("/media/{id}/thumb.jpg?v={rev}"),
        og_image_url: format!("/og/{id}?v={rev}"),
        width,
        height,
        aspect_ratio: f64::from(width) / f64::from(height),
        format,
        last_modified: modified.into(),
        size,
        digest,
        s3_key: key.into(),
        exif,
        location,
        keywords,
        regions,
        tone_analysis,
        thumb_hash,
        hdr,
        video,
    };
    Ok(Processed { photo, thumb, card })
}

impl Photo {
    pub fn revision(&self) -> &str {
        self.thumbnail_url.rsplit_once("?v=").unwrap().1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exif_dates_apply_the_camera_offset_or_default_to_utc() {
        assert_eq!(
            normalize_date("2025:01:01 07:00:00", Some("+08:00")).as_deref(),
            Some("2024-12-31T23:00:00Z")
        );
        assert_eq!(
            normalize_date("2024:02:29 23:45:00", Some("-03:30")).as_deref(),
            Some("2024-03-01T03:15:00Z")
        );
        assert_eq!(
            normalize_date("2017:01:01 07:59:60", Some("+08:00")).as_deref(),
            Some("2016-12-31T23:59:60Z")
        );
        for offset in [None, Some("Z"), Some("bad"), Some("+24:00"), Some("+01:60")] {
            assert_eq!(
                normalize_date("2024:03:01 00:00:00", offset).as_deref(),
                Some("2024-03-01T00:00:00Z"),
                "{offset:?}"
            );
        }
        assert!(normalize_date("2023:02:29 12:34:56", None).is_none());
    }

    #[test]
    fn filename_dates_must_be_valid_before_replacing_modification_time() {
        let modified = "2025-03-01T07:00:00.123Z";
        let date = |name| name_and_date(name, &Value::Null, modified).1;
        assert_eq!(date("trip-2024-02-29.jpg"), "2024-02-29T00:00:00Z");
        assert_eq!(date("trip-2023-02-29.jpg"), modified);
    }

    #[test]
    fn signed_coordinates() {
        assert_eq!(
            location(
                &json!({"GPSLatitude":12,"GPSLatitudeRef":"South","GPSLongitude":-47,"GPSLongitudeRef":"West"})
            ),
            json!({"latitude":-12.0,"longitude":-47.0})
        );
    }
}
