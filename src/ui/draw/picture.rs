//! Pictures: decoding them, their pixels, where they come from and how they fit.

use std::sync::Arc;

/// decoded picture: premultiplied RGBA, 8 bits per channel
pub struct Pixels {
    /// unique, so the drawing thread can keep one texture per picture
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// none of it is see-through
    pub opaque: bool,
}

pub(in crate::ui) static NEXT_PICTURE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// the largest side a picture keeps (larger ones are scaled down when decoded)
pub(in crate::ui) const MAX_PICTURE_SIDE: u32 = 8192;

impl Pixels {
    fn made(rgba: Vec<u8>, width: u32, height: u32) -> Pixels {
        let opaque = rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
        Pixels { id: NEXT_PICTURE.fetch_add(1, std::sync::atomic::Ordering::Relaxed), width, height, rgba, opaque }
    }

    /// (from colours that aren't multiplied by their alpha)
    pub fn new(img: image::RgbaImage) -> Pixels {
        let (width, height) = img.dimensions();
        let mut rgba = img.into_raw();
        for px in rgba.as_chunks_mut::<4>().0 {
            let a = px[3] as u16;
            if a < 255 {
                for c in &mut px[..3] {
                    *c = ((*c as u16 * a + 127) / 255) as u8;
                }
            }
        }
        Pixels::made(rgba, width, height)
    }

    /// (from colours that are)
    fn premultiplied(rgba: Vec<u8>, width: u32, height: u32) -> Pixels {
        Pixels::made(rgba, width, height)
    }

    /// no side longer than `side`
    pub fn smaller(&self, side: u32) -> Pixels {
        let img = image::RgbaImage::from_raw(self.width, self.height, self.rgba.clone()).unwrap_or_default();
        // (the colours are multiplied by their alpha already, which `new` would do again)
        let img = image::DynamicImage::ImageRgba8(img).thumbnail(side, side).to_rgba8();
        let (width, height) = img.dimensions();
        Pixels::made(img.into_raw(), width, height)
    }

    /// as few bytes as it can do with: WebP with losses, or a JPEG where FFmpeg can't write that
    pub fn encode_small(&self, quality: i32) -> Result<Vec<u8>, String> {
        crate::media::webp(&self.straight(), self.width, self.height, quality).map_or_else(|| self.encode("jpg"), Ok)
    }

    /// not multiplied by their alpha
    pub(in crate::ui) fn straight(&self) -> Vec<u8> {
        let mut rgba = self.rgba.clone();
        for px in rgba.as_chunks_mut::<4>().0 {
            let a = px[3] as u16;
            if a > 0 && a < 255 {
                for c in &mut px[..3] {
                    *c = ((*c as u16 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        rgba
    }

    /// as a file's bytes: "jpg" (without alpha, on black), "png" or "webp"
    pub fn encode(&self, ext: &str) -> Result<Vec<u8>, String> {
        let mut out = std::io::Cursor::new(vec![]);
        let r = if matches!(ext, "jpg" | "jpeg") {
            let rgb: Vec<u8> = self.rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode(&rgb, self.width, self.height, image::ExtendedColorType::Rgb8)
        } else {
            if ext == "webp" {
                if let Some(bytes) = crate::media::webp(&self.straight(), self.width, self.height, 90) {
                    return Ok(bytes);
                }
            }
            let rgba = self.straight();
            let f = if ext == "png" { image::ImageFormat::Png } else { image::ImageFormat::WebP };
            image::write_buffer_with_format(&mut out, &rgba, self.width, self.height, image::ExtendedColorType::Rgba8, f)
        };
        r.map(|_| out.into_inner()).map_err(|e| e.to_string())
    }
}

/// decodes a picture (PNG, JPEG, WebP, GIF's first frame, BMP)
pub fn decode(bytes: &[u8]) -> Result<Arc<Pixels>, String> {
    decode_at_most(bytes, MAX_PICTURE_SIDE)
}

/// (scaled down to fit in `side` by `side`)
pub fn decode_at_most(bytes: &[u8], side: u32) -> Result<Arc<Pixels>, String> {
    decode_image(bytes, side).map(Arc::new)
}

pub fn decode_image(bytes: &[u8], side: u32) -> Result<Pixels, String> {
    let img = image::load_from_memory(bytes).map_err(|e| format!("not a picture mps can read ({e})"))?;
    let img = if img.width() > side || img.height() > side { img.thumbnail(side, side) } else { img };
    Ok(Pixels::new(img.to_rgba8()))
}

/// where a picture comes from
#[derive(Clone, PartialEq, Debug)]
pub enum Source {
    /// a file or an address
    Named(String),
    /// one out of a media file
    Media(crate::media::Picture),
}

/// how a picture fills its box
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fit {
    /// all of the box, cut to fit
    Cover,
    /// all of the picture, inside the box
    Contain,
    /// stretched to the box
    Fill,
    /// its own size
    None,
    /// like contain, but never larger than its own size
    ScaleDown,
    /// over and over, from the top left
    Tile,
    /// an icon's: in the middle, as large as the box, to quarters of the screen's pixels for each of its own, but no less than `zoom` times
    Whole,
}

/// what of a picture is drawn, and how
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Sprite {
    /// x, y, width and height in it, in its pixels (None: all of it)
    pub part: Option<[f32; 4]>,
    /// how much of its edges stays as it is while the rest fills the box: top, right, bottom, left, in its pixels
    pub slice: [f32; 4],
    /// units for each of its pixels, where the fit doesn't say
    pub zoom: f32,
    /// larger than it is, it's smoothed; if not, its pixels stay squares
    pub smooth: bool,
    /// its colours times the element's own
    pub tint: bool,
    /// which point of the part goes in the middle of an icon, in its pixels (None: the part's own middle)
    pub middle: Option<[f32; 2]>,
}

impl Default for Sprite {
    fn default() -> Sprite {
        Sprite { part: None, slice: [0.0; 4], zoom: 1.0, smooth: true, tint: false, middle: None }
    }
}

impl Sprite {
    /// the part, inside the picture
    pub fn of(&self, p: &Pixels) -> [f32; 4] {
        let (w, h) = (p.width as f32, p.height as f32);
        let Some([x, y, pw, ph]) = self.part else { return [0.0, 0.0, w, h] };
        let (x, y) = (x.clamp(0.0, w), y.clamp(0.0, h));
        [x, y, pw.min(w - x), ph.min(h - y)]
    }

    /// the part by itself, its colours times `c`: for what draws pictures only as they are
    pub fn tinted(&self, p: &Pixels, c: [f32; 3]) -> Pixels {
        let [x, y, w, h] = self.of(p).map(|v| v.round() as usize);
        let (w, h) = (w.max(1).min(p.width as usize), h.max(1).min(p.height as usize));
        let (x, y) = (x.min(p.width as usize - w), y.min(p.height as usize - h));
        let k = [c[0], c[1], c[2], 1.0];
        let mut rgba = Vec::with_capacity(w * h * 4);
        for row in 0..h {
            let from = ((y + row) * p.width as usize + x) * 4;
            rgba.extend(p.rgba[from..from + w * 4].iter().enumerate().map(|(i, v)| (*v as f32 * k[i % 4]).round() as u8));
        }
        Pixels::premultiplied(rgba, w as u32, h as u32)
    }

    /// how large it is by itself, in units
    pub fn size(&self, p: &Pixels) -> (f32, f32) {
        let [_, _, w, h] = self.of(p);
        (w * self.zoom, h * self.zoom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tint_takes_the_part_and_keeps_what_shows_through() {
        // two pixels beside each other: white, and grey that's half there
        let p = Pixels::new(image::RgbaImage::from_raw(2, 1, vec![255, 255, 255, 255, 128, 128, 128, 128]).unwrap());
        let right = Sprite { part: Some([1.0, 0.0, 1.0, 1.0]), ..Sprite::default() };
        let t = right.tinted(&p, [1.0, 0.5, 0.0]);
        assert_eq!((t.width, t.height), (1, 1));
        assert_eq!(t.rgba, vec![p.rgba[4], (p.rgba[5] as f32 * 0.5).round() as u8, 0, 128]);
        assert_eq!(Sprite::default().tinted(&p, [1.0; 3]).rgba, p.rgba);
    }
}
