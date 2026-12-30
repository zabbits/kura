//! Reduce PNG scanlines and TIFF strips into a small preview during decoding.
//! The original dimensions still drive EXIF orientation and the final Lanczos pass.
use std::{fs::File, io::BufReader, path::Path};

use anyhow::{Context, Result, ensure};
use image::RgbImage;
use moxcms::Layout;

use super::{
    ColorTransform, Decoded, MAX_BYTES, MAX_PIXELS, check_dimensions, fit, over_black, primary,
    to_srgb,
};

struct Rows {
    width: u32,
    height: u32,
    y: u32,
    pending_rows: u32,
    // Source columns and accumulated RGB values in each output column.
    columns: Vec<(usize, [u64; 3])>,
    pixels: RgbImage,
    // Transform translucent inputs before compositing. Opaque images only need
    // a color conversion once the smaller preview is ready.
    rgba_profile: Option<ColorTransform>,
    rgb_profile: Option<ColorTransform>,
}

impl Rows {
    fn new(width: u32, height: u32, edge: u32, alpha: bool, profile: Option<&[u8]>) -> Self {
        let (rgba_profile, rgb_profile) = if alpha {
            (to_srgb(profile, Layout::Rgba), None)
        } else {
            (None, to_srgb(profile, Layout::Rgb))
        };
        let (w, h) = fit(width, height, edge * 2);
        // Match the preview's box filter: source column x maps to floor(x*w/width).
        let start = |x: u32| (x * width).div_ceil(w);
        let columns = (0..w)
            .map(|x| ((start(x + 1) - start(x)) as usize, [0; 3]))
            .collect();
        Self {
            width,
            height,
            y: 0,
            pending_rows: 0,
            columns,
            pixels: RgbImage::new(w, h),
            rgba_profile,
            rgb_profile,
        }
    }

    fn rgba(&mut self, row: &mut [u8]) -> Result<()> {
        if let Some(transform) = &self.rgba_profile {
            transform.transform(row)?;
        }
        self.push(row.as_chunks::<4>().0.iter().map(over_black));
        Ok(())
    }

    fn push(&mut self, mut pixels: impl ExactSizeIterator<Item = [u8; 3]>) {
        debug_assert_eq!(pixels.len(), self.width as usize);
        for (width, sum) in &mut self.columns {
            for pixel in pixels.by_ref().take(*width) {
                for c in 0..3 {
                    sum[c] += u64::from(pixel[c]);
                }
            }
        }
        // Emit a row only after its last source scanline, even across TIFF strips.
        let y = self.y * self.pixels.height() / self.height;
        self.y += 1;
        self.pending_rows += 1;
        if self.y * self.pixels.height() / self.height != y {
            for (x, (width, sum)) in self.columns.iter_mut().enumerate() {
                let count = *width as u64 * u64::from(self.pending_rows);
                self.pixels.get_pixel_mut(x as u32, y).0 =
                    sum.map(|s| ((s + count / 2) / count) as u8);
                *sum = [0; 3];
            }
            self.pending_rows = 0;
        }
    }

    fn finish(mut self) -> Result<Decoded> {
        ensure!(self.y == self.height, "Incomplete image");
        if let Some(transform) = self.rgb_profile {
            transform.transform(self.pixels.as_mut())?;
        }
        Ok(Decoded {
            width: self.width,
            height: self.height,
            pixels: self.pixels.into(),
        })
    }
}

pub(super) fn png(file: &Path, edge: u32) -> Result<Decoded> {
    let mut decoder = png::Decoder::new(BufReader::new(File::open(file)?));
    decoder.set_ignore_text_chunk(true);
    decoder.set_transformations(png::Transformations::EXPAND);
    let info = decoder.read_header_info()?;
    let (w, h) = (info.width, info.height);
    check_dimensions(w, h)?;
    let mut reader = decoder.read_info()?;
    let info = reader.info();
    let (color, depth) = reader.output_color_type();
    // These formats require pass reordering, frame selection or additional
    // color management. Preserve the existing decoder for them.
    if info.interlaced
        || info.animation_control.is_some()
        || info.coding_independent_code_points.is_some()
        || (info.icc_profile.is_some() && color.samples() < 3)
    {
        return primary(file, "png", edge);
    }
    let mut out = Rows::new(
        w,
        h,
        edge,
        color == png::ColorType::Rgba,
        info.icc_profile.as_deref(),
    );
    let mut line = vec![0; reader.output_line_size(w).context("Invalid PNG row")?];
    for _ in 0..h {
        reader.read_row(&mut line)?.context("Missing PNG row")?;
        let bytes = if depth == png::BitDepth::Sixteen {
            // PNG stores 16-bit samples big-endian. Round to the nearest byte.
            for i in 0..line.len() / 2 {
                let sample = u16::from_be_bytes([line[2 * i], line[2 * i + 1]]);
                line[i] = ((u32::from(sample) + 128) / 257) as u8;
            }
            let samples = line.len() / 2;
            &mut line[..samples]
        } else {
            &mut line[..]
        };
        match color {
            png::ColorType::Rgb => out.push(bytes.as_chunks::<3>().0.iter().copied()),
            png::ColorType::Rgba => out.rgba(bytes)?,
            png::ColorType::Grayscale => out.push(bytes.iter().map(|&v| [v; 3])),
            png::ColorType::GrayscaleAlpha => out.push(
                bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&[v, a]| over_black(&[v, v, v, a])),
            ),
            png::ColorType::Indexed => anyhow::bail!("PNG palette not expanded"),
        }
    }
    ensure!(reader.read_row(&mut line)?.is_none(), "Unexpected PNG rows");
    reader.finish()?;
    out.finish()
}

pub(super) fn tiff(file: &Path, ext: &str, edge: u32) -> Result<Decoded> {
    use heifer_tiff::{Decoder, Options, Region};
    let options = Options {
        max_pixels: MAX_PIXELS,
        max_alloc: MAX_BYTES * 3,
        max_threads: 1,
    };
    let decoder = Decoder::with_options(File::open(file)?, &options)?;
    let info = decoder.info();
    let (width, height) = (info.width, info.height);
    check_dimensions(width, height)?;
    let icc = decoder.metadata()?.icc;
    if icc.is_some() && info.samples_per_pixel < 3 {
        return primary(file, ext, edge);
    }
    let mut out = Rows::new(width, height, edge, info.has_alpha, icc.as_deref());
    // Decode one strip or row of tiles at a time. Compressed strips are
    // indivisible so requesting fewer rows would decompress a strip repeatedly.
    let (_, rows) = decoder.chunk_size();
    for y in (0..height).step_by(rows as usize) {
        let mut band = decoder.decode::<u8>(Region {
            x: 0,
            y,
            width,
            height: rows.min(height - y),
        })?;
        for row in band.data.chunks_exact_mut(width as usize * 4) {
            out.rgba(row)?;
        }
    }
    out.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::GenericImageView;
    use std::fs;

    #[test]
    fn rgb_png_matches_preview_and_keeps_original_geometry_for_rotation() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("staged");
        let (w, h) = (503u32, 307u32);
        {
            let mut encoder = png::Encoder::new(File::create(&path).unwrap(), w, h);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Sixteen);
            let mut writer = encoder.write_header().unwrap();
            let data: Vec<_> = (0..w * h * 3)
                .flat_map(|i| ((i * 157) as u16).to_be_bytes())
                .collect();
            writer.write_image_data(&data).unwrap();
        }
        let streamed = png(&path, 64).unwrap();
        assert_eq!(streamed.pixels.dimensions(), (128, 78));
        let reference = primary(&path, "png", 64).unwrap();
        assert_eq!(streamed.pixels.into_rgb8(), reference.pixels.into_rgb8());
        let rotated = super::super::thumbnail(&path, "png", 6, 64).unwrap();
        assert_eq!((rotated.width, rotated.height), (h, w));
        assert_eq!(rotated.pixels.dimensions(), (39, 64));
    }

    #[test]
    fn odd_rows_match_full_preview_across_tiff_strips_and_tiles() {
        use heifer_tiff::{EncodeOptions, Image};

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("staged");
        let (w, h) = (157, 99);
        let data = (0..w * h)
            .flat_map(|i| {
                [
                    (i * 127) as u16,
                    (i * 331) as u16,
                    (i * 83) as u16,
                    u16::MAX,
                ]
            })
            .collect();
        let source = Image::new(w, h, 16, false, data);
        for tile in [None, Some((32, 16))] {
            let mut options = EncodeOptions::default();
            options.rows_per_strip = 7;
            options.tile_size = tile;
            let encoded = heifer_tiff::encode(&source, &options).unwrap();
            fs::write(&path, encoded).unwrap();
            let streamed = tiff(&path, "tif", 23).unwrap();
            assert_eq!((streamed.width, streamed.height), (w, h));
            let reference = primary(&path, "tif", 23).unwrap();
            assert_eq!(streamed.pixels.into_rgb8(), reference.pixels.into_rgb8());
        }
    }

    #[test]
    fn png_alpha_is_flattened_before_reduction_and_truncation_fails() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("staged");
        let mut encoded = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut encoded, 8, 4);
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_palette([255, 0, 0, 0, 255, 0].as_slice());
            encoder.set_trns([0, 128].as_slice());
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[0, 1].repeat(16)).unwrap();
        }
        fs::write(&path, &encoded).unwrap();
        let streamed = png(&path, 2).unwrap();
        assert_eq!((streamed.width, streamed.height), (8, 4));
        let image = streamed.pixels.into_rgb8();
        assert_eq!(image.dimensions(), (4, 2));
        assert!(image.pixels().all(|p| p.0 == [0, 64, 0]));
        fs::write(&path, &encoded[..encoded.len() - 12]).unwrap();
        assert!(png(&path, 2).is_err());
    }

    #[test]
    fn gray_alpha_png_rounds_16_bit_samples_and_keeps_narrow_images() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("staged");
        {
            let mut encoder = png::Encoder::new(File::create(&path).unwrap(), 1, 13);
            encoder.set_color(png::ColorType::GrayscaleAlpha);
            encoder.set_depth(png::BitDepth::Sixteen);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&[0, 255, 255, 255].repeat(13))
                .unwrap();
        }
        let image = png(&path, 2).unwrap().pixels.into_rgb8();
        assert_eq!(image.dimensions(), (1, 4));
        assert!(image.pixels().all(|p| p.0 == [1, 1, 1]));
    }
}
