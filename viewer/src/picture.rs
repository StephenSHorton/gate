//! Images from Roblox: PNG or JPEG bytes to RGBA with every smaller size down to one pixel,
//! so a far or slanted one doesn't flicker. Bytes can be hostile: the size in the header is
//! checked before anything is decoded.

use std::io::Cursor;
use std::sync::LazyLock;

use crate::filemesh::guarded;

/// The largest side read, and the largest kept: bigger ones are halved until they fit.
/// Roblox itself serves at most 1024 to most places.
const READ_SIDE: usize = 4096;
pub const KEEP_SIDE: usize = 1024;

/// An image and its smaller copies.
#[derive(Clone, PartialEq)]
pub struct Picture {
    /// Largest first, each half the one before, down to 1x1.
    pub levels: Vec<Level>,
    /// The numbers are directions or amounts, not colours.
    pub data: bool,
}

/// sRGB (but for [`Picture::data`]), RGBA, top row first.
#[derive(Clone, PartialEq)]
pub struct Level {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let l = &self.levels[0];
        write!(f, "Picture({}x{})", l.width, l.height)
    }
}

impl Picture {
    /// From RGBA rows; `keep` is the largest side kept, and `data` as the field. None when the
    /// sizes don't fit.
    pub fn new(width: usize, height: usize, rgba: Vec<u8>, keep: usize, data: bool) -> Option<Picture> {
        if width == 0 || height == 0 || rgba.len() != width.checked_mul(height)?.checked_mul(4)? {
            return None;
        }
        let mut level = Level { width, height, rgba };
        let mut levels = vec![];
        loop {
            let half = (level.width > 1 || level.height > 1).then(|| level.half(data));
            if level.width.max(level.height) <= keep.max(1) {
                levels.push(level);
            }
            match half {
                Some(h) => level = h,
                None => return Some(Picture { levels, data }),
            }
        }
    }

    /// Reads an image. The error is a clause for "gate can't read its image: ...".
    pub fn read(bytes: &[u8], keep: usize, data: bool) -> Result<Picture, String> {
        let (w, h, rgba) = guarded(|| match bytes {
            [0x89, b'P', b'N', b'G', ..] => png(bytes),
            [0xff, 0xd8, ..] => jpeg(bytes),
            _ => Err("it is neither a PNG nor a JPEG".into()),
        })?;
        Picture::new(w, h, rgba, keep, data).ok_or_else(|| "it is damaged".into())
    }

    /// Bytes over all sizes.
    pub fn bytes(&self) -> usize {
        self.levels.iter().map(|l| l.rgba.len()).sum()
    }
}

impl Level {
    /// Half the size: each pixel the average light of the four it covers, weighted by alpha so
    /// a clear pixel's colour doesn't bleed in. Of `data`, the plain average.
    fn half(&self, data: bool) -> Level {
        static LIGHT: LazyLock<[f32; 256]> = LazyLock::new(|| std::array::from_fn(|c| crate::render::srgb_to_linear(c as u8)));
        static SRGB: LazyLock<Vec<u8>> = LazyLock::new(|| (0..=4095).map(|c| crate::render::linear_to_srgb(c as f32 / 4095.0)).collect());
        let (w, h) = ((self.width / 2).max(1), (self.height / 2).max(1));
        let mut rgba = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let of = |dx: usize, dy: usize| {
                    let at = ((y * 2 + dy).min(self.height - 1) * self.width + (x * 2 + dx).min(self.width - 1)) * 4;
                    &self.rgba[at..at + 4]
                };
                let four = [of(0, 0), of(1, 0), of(0, 1), of(1, 1)];
                if data {
                    rgba.extend((0..4).map(|c| (four.iter().map(|p| u32::from(p[c])).sum::<u32>().div_ceil(2) / 2) as u8));
                    continue;
                }
                let alpha: u32 = four.iter().map(|p| u32::from(p[3])).sum();
                for c in 0..3 {
                    let light: f32 = match alpha {
                        0 => four.iter().map(|p| LIGHT[p[c] as usize]).sum::<f32>() / 4.0,
                        _ => four.iter().map(|p| LIGHT[p[c] as usize] * f32::from(p[3])).sum::<f32>() / alpha as f32,
                    };
                    rgba.push(SRGB[(light * 4095.0).round() as usize]);
                }
                rgba.push(((alpha + 2) / 4) as u8);
            }
        }
        Level { width: w, height: h, rgba }
    }
}

fn check_size(w: usize, h: usize) -> Result<(), String> {
    match (1..=READ_SIDE).contains(&w) && (1..=READ_SIDE).contains(&h) {
        true => Ok(()),
        false => Err(format!("it says it is {w}x{h} pixels")),
    }
}

/// Grey, grey and alpha, RGB or RGBA rows to RGBA.
fn to_rgba(px: &[u8], channels: usize) -> Result<Vec<u8>, String> {
    Ok(match channels {
        1 => px.iter().flat_map(|g| [*g, *g, *g, 255]).collect(),
        2 => px.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        3 => px.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        4 => px.to_vec(),
        _ => return Err("its colours are in a form gate doesn't know".into()),
    })
}

fn png(bytes: &[u8]) -> Result<(usize, usize, Vec<u8>), String> {
    let damaged = |_| "it is damaged".to_string();
    // For what the file asks to be kept besides the pixels (palettes, text).
    let mut d = png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: 80 << 20 });
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = d.read_info().map_err(damaged)?;
    let (w, h) = (r.info().width as usize, r.info().height as usize);
    check_size(w, h)?;
    let mut px = vec![0; r.output_buffer_size().filter(|n| *n <= w * h * 4).ok_or("it is damaged")?];
    let out = r.next_frame(&mut px).map_err(damaged)?;
    px.truncate(out.buffer_size());
    Ok((w, h, to_rgba(&px, out.color_type.samples())?))
}

fn jpeg(bytes: &[u8]) -> Result<(usize, usize, Vec<u8>), String> {
    use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    let options = DecoderOptions::new_safe().set_max_width(READ_SIDE).set_max_height(READ_SIDE).jpeg_set_max_scans(64).jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    d.decode_headers().map_err(|_| "it is damaged")?;
    let info = d.info().ok_or("it is damaged")?;
    let (w, h) = (usize::from(info.width), usize::from(info.height));
    check_size(w, h)?;
    let px = d.decode().map_err(|_| "it is damaged")?;
    let channels = d.output_colorspace().map_or(0, |c| c.num_components());
    Ok((w, h, to_rgba(&px, channels)?))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A PNG with four colours in its corners: red and green above, blue and yellow below.
    pub fn four_corners(side: u32) -> Vec<u8> {
        let px = (0..side * side).flat_map(|i| match (i % side < side / 2, i / side < side / 2) {
            (true, true) => [255, 0, 0, 255],
            (false, true) => [0, 255, 0, 255],
            (true, false) => [0, 0, 255, 255],
            (false, false) => [255, 255, 0, 255],
        });
        crate::render::encode_png(&px.collect::<Vec<u8>>(), side, side)
    }

    /// 16x8, white on the left and black on the right, as Pillow writes it.
    const JPEG: &[u8] = include_bytes!("../tests/fixtures/half.jpg");

    #[test]
    fn picture_reads_png_and_jpeg_and_halves_them() {
        let p = Picture::read(&four_corners(8), 1024, false).unwrap();
        assert_eq!(p.levels.iter().map(|l| (l.width, l.height)).collect::<Vec<_>>(), [(8, 8), (4, 4), (2, 2), (1, 1)]);
        assert_eq!(p.levels[2].rgba, [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255]);
        // Half the light is sRGB 188, not 128.
        assert_eq!(p.levels[3].rgba, [188, 188, 137, 255]);
        assert!(Picture::read(&four_corners(8), 4, false).unwrap().levels == p.levels[1..], "a big one is kept smaller");

        let p = Picture::read(JPEG, 1024, false).unwrap();
        assert_eq!(p.levels.iter().map(|l| (l.width, l.height)).collect::<Vec<_>>(), [(16, 8), (8, 4), (4, 2), (2, 1), (1, 1)]);
        assert!(p.levels[0].rgba[0] > 250 && p.levels[0].rgba[15 * 4] < 5);
    }

    #[test]
    fn picture_clear_pixels_dont_bleed_into_the_small_sizes() {
        let p = Picture::new(2, 2, vec![200, 10, 10, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 1024, false).unwrap();
        let px = &p.levels[1].rgba;
        assert!(px[0].abs_diff(200) <= 1 && px[1].abs_diff(10) <= 3 && px[3] == 64, "{px:?}");
    }

    #[test]
    fn picture_damaged_or_huge_files_are_refused() {
        for good in [four_corners(16), JPEG.to_vec()] {
            for n in 0..good.len() {
                let _ = Picture::read(&good[..n], 1024, false);
                for v in [0, 0x7f, 0xff, good[n] ^ 1] {
                    let mut b = good.clone();
                    b[n] = v;
                    let _ = Picture::read(&b, 1024, true);
                }
            }
        }
        // A width in the header that nothing backs.
        let mut big = four_corners(16);
        big[16..20].copy_from_slice(&60_000u32.to_be_bytes());
        let crc = {
            let mut c = flate2::Crc::new();
            c.update(&big[12..29]);
            c.sum()
        };
        big[29..33].copy_from_slice(&crc.to_be_bytes());
        assert!(Picture::read(&big, 1024, false).unwrap_err().contains("60000x16"));
        assert!(Picture::read(b"GIF89a", 1024, false).unwrap_err().contains("neither"));
    }
}
