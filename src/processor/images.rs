//! Decode the primary image once. Only the thumbnail-sized pixels are needed by
//! the gallery placeholder, tone analysis and sharing card.
mod rows;

use std::{
    fs::{self, File},
    io::BufReader,
    path::Path,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use image::{
    DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbImage, RgbaImage,
    codecs::jpeg::JpegEncoder, imageops::FilterType, metadata::Orientation,
};
use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};
use serde_json::{Value, json};
use zune_jpeg::{JpegDecoder, JpegScale, zune_core::options::DecoderOptions};

const MAX_EDGE: u32 = 100_000;
const MAX_PIXELS: u64 = 300_000_000;
const MAX_BYTES: u64 = MAX_PIXELS * 4;

pub(super) struct Rendered {
    pub thumb: Vec<u8>,
    pub card: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub thumb_hash: String,
    pub tone_analysis: Value,
}

// Read the size from the actual decoder before allocating a pixel buffer.
// The working image may already have been reduced during decoding.
struct Decoded {
    width: u32,
    height: u32,
    pixels: DynamicImage,
}

fn check_dimensions(width: u32, height: u32) -> Result<()> {
    ensure!(
        (1..=MAX_EDGE).contains(&width) && (1..=MAX_EDGE).contains(&height),
        "Invalid dimensions"
    );
    ensure!(
        u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "Too many pixels"
    );
    Ok(())
}

fn jpeg(reader: BufReader<File>, edge: u32) -> Result<Decoded> {
    // This is the same decoder used by image. Its reduced IDCT avoids
    // materializing a full-resolution RGB buffer for a large photograph.
    let options = DecoderOptions::default()
        .set_max_width(MAX_EDGE as usize)
        .set_max_height(MAX_EDGE as usize);
    let mut decoder = JpegDecoder::new_with_options(reader, options);
    decoder.decode_headers()?;
    let (w, h) = decoder.dimensions().context("Missing JPEG dimensions")?;
    let (width, height) = (w as u32, h as u32);
    check_dimensions(width, height)?;
    let scale = match width.max(height) / edge {
        8.. => Some(JpegScale::Eighth),
        4.. => Some(JpegScale::Quarter),
        2.. => Some(JpegScale::Half),
        _ => None,
    };
    // Predictive lossless JPEG has no DCT and must be decoded at full size.
    let (w, h) = if let Some(scale) = scale
        && let Some(size) = decoder.scaled_dimensions(scale)
    {
        decoder.set_options(decoder.options().jpeg_set_scale(scale));
        size
    } else {
        (w, h)
    };
    let mut pixels = RgbImage::from_raw(w as u32, h as u32, decoder.decode()?)
        .context("Invalid JPEG pixel buffer")?;
    if let Some(transform) = to_srgb(decoder.icc_profile().as_deref(), Layout::Rgb) {
        transform.transform(pixels.as_mut())?;
    }
    Ok(Decoded {
        width,
        height,
        pixels: pixels.into(),
    })
}

type ColorTransform = Arc<dyn moxcms::InPlaceTransformExecutor<u8> + Send + Sync>;

// A preview has no embedded profile. Convert wide-gamut RGB photos to sRGB
// before stripping metadata, tolerating absent or broken profiles.
fn to_srgb(profile: Option<&[u8]>, layout: Layout) -> Option<ColorTransform> {
    let source = ColorProfile::new_from_slice(profile?).ok()?;
    if source.color_space != DataColorSpace::Rgb {
        return None;
    }
    source
        .create_in_place_transform_8bit(
            layout,
            &ColorProfile::new_srgb(),
            TransformOptions::default(),
        )
        .ok()
}

fn primary(file: &Path, ext: &str, edge: u32) -> Result<Decoded> {
    use heifer::FileKind;
    // Reuse one compressed buffer for probing and decoding. AVIF grid items
    // can reference the same byte ranges many times.
    let bytes = fs::read(file)?;
    let info = heifer::read_info(&bytes)?;
    // Check the container itself. Older versions of ExifTool identify
    // animated AVIF as MP4, and this decoder accepts several image formats.
    let matches_extension = match info.kind {
        FileKind::Png => ext == "png",
        FileKind::WebP => ext == "webp",
        FileKind::Tiff => matches!(ext, "tif" | "tiff"),
        FileKind::Avif => ext == "avif",
        FileKind::Heic | FileKind::Heif => matches!(ext, "heic" | "heif" | "hif"),
        FileKind::Sequence => match &info.major_brand.0 {
            b"avis" | b"avif" => ext == "avif",
            b"msf1" | b"hevc" | b"hevx" | b"heic" | b"heix" | b"mif1" => {
                matches!(ext, "heic" | "heif" | "hif")
            }
            _ => false,
        },
        _ => false,
    };
    ensure!(matches_extension, "Image type differs from extension");
    check_dimensions(info.width, info.height)?;
    let options = heifer::Options::new()
        .with_max_threads(2)
        .with_max_pixels(MAX_PIXELS)
        // heifer budgets three RGBA buffers for a composed image.
        .with_max_memory_bytes(MAX_BYTES * 3)
        .with_fallback_to_coded_color(true);
    let pixels = if info.has_primary_image {
        // Grid images can be decoded a tile at a time into the preview.
        // Flatten translucent pixels before any reduction. For opaque
        // sources, leave enough resolution for the final Lanczos filter.
        let bound = if info.has_alpha { 0 } else { edge * 2 };
        let preview = heifer::PreviewOptions::new(bound, bound)
            .with_decode_options(options)
            .with_max_canvas_pixels(MAX_PIXELS);
        let frame = heifer::decode_preview_rgba8(&bytes, &preview)?;
        RgbaImage::from_raw(frame.width, frame.height, frame.data)
    } else {
        let frame = heifer::decode_sequence_frame_with_options(&bytes, 0, &options)?;
        RgbaImage::from_raw(frame.width, frame.height, frame.to_rgba8())
    }
    .context("Invalid RGBA pixel buffer")?;
    Ok(Decoded {
        width: info.width,
        height: info.height,
        pixels: pixels.into(),
    })
}

fn raster(reader: BufReader<File>, ext: &str) -> Result<Decoded> {
    // Select the decoder by extension so a misnamed file fails to decode.
    let format = ImageFormat::from_extension(ext).context("Unsupported image type")?;
    let mut reader = ImageReader::with_format(reader, format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    limits.max_alloc = Some(MAX_BYTES);
    reader.limits(limits);
    let decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height)?;
    ensure!(decoder.total_bytes() <= MAX_BYTES, "Too many pixels");
    Ok(Decoded {
        width,
        height,
        pixels: DynamicImage::from_decoder(decoder)?,
    })
}

// JPEG has no alpha. Composite onto black before filtering to keep otherwise
// invisible colours from bleeding into the edges of transparent images.
fn over_black(&[r, g, b, a]: &[u8; 4]) -> [u8; 3] {
    if a == 255 {
        [r, g, b]
    } else {
        [r, g, b].map(|v| ((u16::from(v) * u16::from(a) + 127) / 255) as u8)
    }
}

fn flatten(pixels: DynamicImage) -> DynamicImage {
    if !pixels.color().has_alpha() {
        return pixels;
    }
    let mut rgba = pixels.into_rgba8();
    for pixel in rgba.pixels_mut() {
        if pixel[3] != 255 {
            let [r, g, b] = over_black(&pixel.0);
            pixel.0 = [r, g, b, 255];
        }
    }
    DynamicImage::ImageRgba8(rgba)
}

fn fit(width: u32, height: u32, edge: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= edge {
        return (width, height);
    }
    let scaled = |n: u32| ((n * edge + longest / 2) / longest).max(1);
    (scaled(width), scaled(height))
}

// image's Lanczos pass allocates an RGBA32F buffer spanning the input width
// and output height. Split along an axis with an exact 2:1 ratio so each
// strip samples the same pixel centres as a single resize, even after rounding
// the other dimension.
fn resize_preview(pixels: &DynamicImage, w: u32, h: u32) -> Result<DynamicImage> {
    use image::{GenericImage, GenericImageView, imageops};

    const STRIP: u32 = 128;
    let (rgb, across, length) = match pixels.as_rgb8() {
        Some(rgb) if rgb.width() == 2 * w && w > STRIP => (rgb, true, w),
        Some(rgb) if rgb.height() == 2 * h && h > STRIP => (rgb, false, h),
        _ => return Ok(pixels.resize_exact(w, h, FilterType::Lanczos3)),
    };
    let mut output = RgbImage::new(w, h);
    for offset in (0..length).step_by(STRIP as usize) {
        let end = (offset + STRIP).min(length);
        // Lanczos3 needs three neighbouring output pixels on either side.
        // Include the overlap in the filter, then discard it when copying.
        let start = offset.saturating_sub(3);
        let span = (end + 3).min(length) - start;
        if across {
            let input = rgb.view(2 * start, 0, 2 * span, rgb.height());
            let tile = imageops::resize(&*input, span, h, FilterType::Lanczos3);
            output.copy_from(&*tile.view(offset - start, 0, end - offset, h), offset, 0)?;
        } else {
            let input = rgb.view(0, 2 * start, rgb.width(), 2 * span);
            let tile = imageops::resize(&*input, w, span, FilterType::Lanczos3);
            output.copy_from(&*tile.view(0, offset - start, w, end - offset), 0, offset)?;
        }
    }
    Ok(output.into())
}

fn thumbnail(file: &Path, ext: &str, orientation: u8, edge: u32) -> Result<Decoded> {
    let mut image = match ext {
        "jpg" | "jpeg" => jpeg(BufReader::new(File::open(file)?), edge)?,
        "png" => rows::png(file, edge)?,
        "tif" | "tiff" => rows::tiff(file, ext, edge)?,
        "bmp" | "gif" => raster(BufReader::new(File::open(file)?), ext)?,
        _ => primary(file, ext, edge)?,
    };
    let mut pixels = flatten(image.pixels);
    if image.width.max(image.height) > edge {
        // Use the original aspect ratio even when the decoder rounded its output.
        let (w, h) = fit(image.width, image.height, edge);
        if (pixels.width(), pixels.height()) != (w, h) {
            pixels = resize_preview(&pixels, w, h)?;
        }
    }
    // HEIF and AVIF have already applied their crop, rotation and mirror
    // properties. Their EXIF orientation must not rotate the image twice.
    if !matches!(ext, "avif" | "heic" | "heif" | "hif")
        && let Some(transform) = Orientation::from_exif(orientation)
    {
        pixels.apply_orientation(transform);
        if matches!(orientation, 5..=8) {
            std::mem::swap(&mut image.width, &mut image.height);
        }
    }
    image.pixels = pixels;
    Ok(image)
}

pub(super) fn render(
    file: &Path,
    ext: &str,
    orientation: u8,
    edge: u32,
    quality: u8,
) -> Result<Rendered> {
    let Decoded {
        width,
        height,
        pixels,
    } = thumbnail(file, ext, orientation, edge)?;
    let rgb = pixels.into_rgb8();
    let mut thumb = Vec::new();
    JpegEncoder::new_with_quality(&mut thumb, quality).encode_image(&rgb)?;
    let preview = DynamicImage::ImageRgb8(rgb);
    let card = sharing_card(&preview)?;
    let (thumb_hash, tone_analysis) = analyze(&preview);
    Ok(Rendered {
        thumb,
        card,
        width,
        height,
        thumb_hash,
        tone_analysis,
    })
}

fn sharing_card(decoded: &DynamicImage) -> Result<Vec<u8>> {
    use image::imageops;
    let photo = decoded.resize(1200, 628, FilterType::Lanczos3).into_rgb8();
    let soft = decoded
        .resize_to_fill(120, 63, FilterType::Triangle)
        .blur(6.)
        .brighten(-80);
    let mut card = soft
        .resize_exact(1200, 628, FilterType::Triangle)
        .into_rgb8();
    imageops::overlay(
        &mut card,
        &photo,
        (1200 - photo.width() as i64) / 2,
        (628 - photo.height() as i64) / 2,
    );
    let mut bytes = Vec::new();
    JpegEncoder::new(&mut bytes).encode_image(&card)?;
    Ok(bytes)
}

fn analyze(image: &DynamicImage) -> (String, Value) {
    let thumb = image.thumbnail(100, 100).to_rgba8();
    let hash = thumbhash::rgba_to_thumb_hash(
        thumb.width() as usize,
        thumb.height() as usize,
        thumb.as_raw(),
    );
    let (mut sum, mut square, mut dark, mut light) = (0., 0., 0., 0.);
    for p in thumb.pixels() {
        let y =
            (0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2])) / 255.;
        sum += y;
        square += y * y;
        if y < 0.335 {
            dark += 1.;
        }
        if y > 0.665 {
            light += 1.;
        }
    }
    let n = f64::from(thumb.width() * thumb.height());
    let avg = sum / n;
    let contrast = (square / n - avg * avg).max(0.).sqrt() * 200.;
    let tone = if avg < 0.3 && dark / n > 0.6 {
        "low-key"
    } else if avg > 0.7 && light / n > 0.6 {
        "high-key"
    } else if contrast > 60. && dark / n > 0.3 && light / n > 0.3 {
        "high-contrast"
    } else {
        "normal"
    };
    (
        hex::encode(hash),
        json!({
            "toneType": tone, "brightness": (avg * 100.).round(),
            "contrast": contrast.round(),
            "shadowRatio": (dark * 100. / n).round() / 100.,
            "highlightRatio": (light * 100. / n).round() / 100.
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GenericImageView, ImageEncoder, Rgb};

    #[test]
    fn strip_resize_matches_one_pass_at_seams_and_partial_strips() {
        // Include both axes, a one-pixel final strip and a non-2:1 resize.
        for (width, height, w, h) in [
            (514, 301, 257, 150),
            (299, 514, 150, 257),
            (770, 770, 385, 385),
            (768, 1, 384, 1),
            (1, 516, 1, 258),
            (355, 373, 300, 315),
        ] {
            let pixels = RgbImage::from_fn(width, height, |x, y| {
                Rgb([(x * 13 + y * 5) as u8, (x * y) as u8, ((y * 57) ^ x) as u8])
            });
            let image = DynamicImage::ImageRgb8(pixels);
            let expected = image.resize_exact(w, h, FilterType::Lanczos3);
            let actual = resize_preview(&image, w, h).unwrap();
            assert_eq!(actual.dimensions(), (w, h));
            assert!(
                actual.as_bytes() == expected.as_bytes(),
                "{width} x {height}"
            );
        }
    }

    #[test]
    fn scaled_jpeg_keeps_original_geometry_and_applies_exif_after_resizing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source");
        let stripes = RgbImage::from_fn(1031, 577, |x, _| {
            Rgb(if x < 512 { [255, 0, 0] } else { [0, 0, 255] })
        });
        stripes.save_with_format(&path, ImageFormat::Jpeg).unwrap();
        for (edge, expected) in [(128, (129, 73)), (256, (258, 145)), (512, (516, 289))] {
            let decoded = jpeg(BufReader::new(File::open(&path).unwrap()), edge).unwrap();
            assert_eq!(decoded.pixels.dimensions(), expected);
        }
        let rotated = thumbnail(&path, "jpg", 6, 128).unwrap();
        assert_eq!((rotated.width, rotated.height), (577, 1031));
        assert_eq!(rotated.pixels.dimensions(), (72, 128));
        assert!(rotated.pixels.get_pixel(36, 32)[0] > 230);
        assert!(rotated.pixels.get_pixel(36, 96)[2] > 230);
        let mirrored = thumbnail(&path, "jpeg", 2, 128).unwrap();
        assert!(mirrored.pixels.get_pixel(32, 36)[2] > 230);
    }

    #[test]
    fn jpeg_embedded_rgb_profile_is_converted_to_srgb() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wide.jpg");
        let mut encoder = JpegEncoder::new_with_quality(File::create(&path).unwrap(), 100);
        encoder
            .set_icc_profile(ColorProfile::new_adobe_rgb().encode().unwrap())
            .unwrap();
        encoder
            .encode_image(&RgbImage::from_pixel(32, 32, Rgb([178, 88, 57])))
            .unwrap();
        let decoded = thumbnail(&path, "jpg", 1, 960).unwrap();
        let p = decoded.pixels.get_pixel(16, 16);
        assert!(
            p[0].abs_diff(203) <= 3 && p[1].abs_diff(87) <= 3 && p[2].abs_diff(52) <= 3,
            "{p:?}"
        );
    }

    #[test]
    fn transparent_heic_and_grid_avif_are_flattened_and_scaled() {
        let alpha = thumbnail(Path::new("tests/fixtures/alpha.heic"), "heic", 1, 64).unwrap();
        assert_eq!(alpha.pixels.dimensions(), (64, 40));
        assert_eq!(alpha.pixels.get_pixel(8, 20).0, [0, 0, 0, 255]);
        assert!(alpha.pixels.get_pixel(56, 20)[0] > 220);
        let grid = thumbnail(Path::new("tests/fixtures/grid.avif"), "avif", 1, 80).unwrap();
        assert_eq!((grid.width, grid.height), (512, 288));
        assert_eq!(grid.pixels.dimensions(), (80, 45));
        let rotated = thumbnail(Path::new("tests/fixtures/rotated.avif"), "avif", 6, 960).unwrap();
        assert_eq!(rotated.pixels.dimensions(), (80, 128));
    }

    #[test]
    fn source_limits_apply_before_downsampling() {
        assert!(check_dimensions(0, 1).is_err());
        assert!(check_dimensions(MAX_EDGE + 1, 1).is_err());
        assert!(check_dimensions(20_000, 20_000).is_err());
        assert!(check_dimensions(30_000, 10_000).is_ok());
    }
}
