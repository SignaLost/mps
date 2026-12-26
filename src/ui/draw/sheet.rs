//! Letters, icons and shapes, each drawn once: Vello draws them white onto a sheet, and from then on they're rectangles cut
//! from it (flat.rs). One is kept for each size, and for each quarter of a pixel it can start at, across and down: a letter is
//! never further than an eighth of a pixel from its place.

use super::paint::{options, Gpu};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use vello_common::color::{AlphaColor, Srgb};
use vello_common::kurbo::{Affine, BezPath, Join, PathEl, Rect, Shape, Stroke};
use vello_common::peniko::FontData;
use vello_gpu::{Resources, Scene, TextureBindings};

/// a sheet's side
const SIDE: u32 = 2048;
/// what's larger isn't kept
const LARGEST: f64 = 700.0;
/// how many starting places there are in a pixel
const PARTS: f64 = 4.0;
/// sheets kept, before it's begun anew
const SHEETS: usize = 4;

/// one on a sheet: its place there, and that of its top left corner from where it starts
#[derive(Clone, Copy)]
pub(super) struct Mask {
    pub sheet: usize,
    pub at: [u32; 2],
    pub size: [u32; 2],
    pub from: [i32; 2],
}

struct Sheet {
    view: wgpu::TextureView,
    group: wgpu::BindGroup,
    /// what's to be drawn onto it
    scene: Scene,
    news: bool,
    /// the row that's being filled: its top, its height and how far it's filled
    row: [u32; 3],
}

#[derive(PartialEq, Eq, Hash)]
struct Key {
    what: u64,
    index: u32,
    glyph: u32,
    size: u32,
    place: [u8; 2],
    stroke: u32,
}

pub(super) struct Sheets {
    device: wgpu::Device,
    layout: wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
    sheets: Vec<Sheet>,
    /// (None: nothing to see, as a space)
    masks: HashMap<Key, Option<Mask>>,
    ink: HashMap<(u64, u32, u32), Option<Rect>>,
}

/// where something starts: the pixel, and which part of it
pub(super) fn place(x: f64, y: f64) -> ([i32; 2], [u8; 2]) {
    let one = |v: f64| {
        let v = (v * PARTS).round();
        let whole = (v / PARTS).floor();
        (whole as i32, (v - whole * PARTS) as u8)
    };
    let ((x, a), (y, b)) = (one(x), one(y));
    ([x, y], [a, b])
}

impl Sheets {
    pub fn new(device: wgpu::Device, layout: wgpu::BindGroupLayout, format: wgpu::TextureFormat) -> Sheets {
        Sheets { device, layout, format, sheets: vec![], masks: HashMap::new(), ink: HashMap::new() }
    }

    pub fn group(&self, sheet: usize) -> &wgpu::BindGroup {
        &self.sheets[sheet].group
    }

    /// before a frame: true if it's begun anew, and nothing that was given counts any more
    pub fn renew(&mut self) -> bool {
        let full = self.sheets.len() > SHEETS;
        if full {
            self.sheets.clear();
            self.masks.clear();
        }
        full
    }

    /// a place on a sheet
    fn room(&mut self, w: u32, h: u32) -> (usize, [u32; 2]) {
        if let Some(s) = self.sheets.last_mut() {
            let [top, tall, x] = s.row;
            if x + w <= SIDE && top + tall.max(h) <= SIDE {
                s.row = [top, tall.max(h + 1), x + w + 1];
                return (self.sheets.len() - 1, [x, top]);
            }
            if top + tall + h <= SIDE {
                s.row = [top + tall, h + 1, w + 1];
                return (self.sheets.len() - 1, [0, top + tall]);
            }
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mps letters"),
            size: wgpu::Extent3d { width: SIDE, height: SIDE, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let group = super::flat::group(&self.device, &self.layout, &view);
        self.sheets.push(Sheet { view, group, scene: Scene::new(SIDE as u16, SIDE as u16), news: false, row: [0, h + 1, w + 1] });
        (self.sheets.len() - 1, [0, 0])
    }

    /// one that's drawn already, or a new one: `ink` is what it covers in pixels, from its place in the pixel on
    fn mask(&mut self, key: Key, ink: Option<Rect>, draw: impl FnOnce(&mut Scene, Affine)) -> Option<Mask> {
        let Some(ink) = ink else {
            self.masks.insert(key, None);
            return None;
        };
        let part = [key.place[0] as f64 / PARTS, key.place[1] as f64 / PARTS];
        // (a pixel of nothing all round)
        let (x0, y0) = ((ink.x0 + part[0]).floor() - 1.0, (ink.y0 + part[1]).floor() - 1.0);
        let (x1, y1) = ((ink.x1 + part[0]).ceil() + 1.0, (ink.y1 + part[1]).ceil() + 1.0);
        let size = [(x1 - x0) as u32, (y1 - y0) as u32];
        let (sheet, at) = self.room(size[0], size[1]);
        let s = &mut self.sheets[sheet];
        s.news = true;
        s.scene.reset_paint_transform();
        s.scene.set_paint(AlphaColor::<Srgb>::WHITE);
        draw(&mut s.scene, Affine::translate((at[0] as f64 - x0 + part[0], at[1] as f64 - y0 + part[1])));
        let mask = Mask { sheet, at, size, from: [x0 as i32, y0 as i32] };
        self.masks.insert(key, Some(mask));
        Some(mask)
    }

    /// a letter `size` pixels large, or its outline, `stroke` pixels wide. Err: too large to keep
    pub fn letter(&mut self, res: &mut Resources, font: &FontData, glyph: u32, size: f64, place: [u8; 2], stroke: Option<f64>) -> Result<Option<Mask>, ()> {
        let what = font.data.id();
        let key = Key { what, index: font.index, glyph, size: (size as f32).to_bits(), place, stroke: stroke.map_or(0, |s| (s as f32).to_bits()) };
        if let Some(m) = self.masks.get(&key) {
            return Ok(*m);
        }
        let ink = *self.ink.entry((what, font.index, glyph)).or_insert_with(|| ink(font, glyph));
        let wide = stroke.unwrap_or(0.0) / 2.0;
        let ink = ink.map(|r| Rect::new(r.x0 * size, r.y0 * size, r.x1 * size, r.y1 * size).inflate(wide, wide));
        if ink.is_some_and(|r| r.width() > LARGEST || r.height() > LARGEST) {
            return Err(());
        }
        Ok(self.mask(key, ink, |scene, t| {
            scene.set_transform(t);
            let one = glifo::Glyph { id: glyph, x: 0.0, y: 0.0 };
            if let Some(w) = stroke {
                scene.set_stroke(Stroke::new(w).with_join(Join::Round));
                let _ = scene.glyph_run(res, font).font_size(size as f32).hint(false).stroke_glyphs(std::iter::once(one));
            } else {
                let _ = scene.glyph_run(res, font).font_size(size as f32).hint(false).fill_glyphs(std::iter::once(one));
            }
        }))
    }

    /// a shape at `k` pixels a unit, filled or as a line. Err: too large to keep
    pub fn shape(&mut self, path: &BezPath, k: f64, place: [u8; 2], stroke: Option<&Stroke>) -> Result<Option<Mask>, ()> {
        let mut h = std::hash::DefaultHasher::new();
        let mut put = |p: vello_common::kurbo::Point| (p.x.to_bits(), p.y.to_bits()).hash(&mut h);
        for e in path.elements() {
            match *e {
                PathEl::MoveTo(a) | PathEl::LineTo(a) => put(a),
                PathEl::QuadTo(a, b) => [a, b].into_iter().for_each(&mut put),
                PathEl::CurveTo(a, b, c) => [a, b, c].into_iter().for_each(&mut put),
                PathEl::ClosePath => put(Default::default()),
            }
        }
        path.elements().iter().map(std::mem::discriminant).for_each(|d| d.hash(&mut h));
        if let Some(s) = stroke {
            (s.width.to_bits(), s.start_cap as u8, s.join as u8, s.dash_offset.to_bits()).hash(&mut h);
            s.dash_pattern.iter().for_each(|d| d.to_bits().hash(&mut h));
        }
        let key = Key { what: h.finish(), index: u32::MAX, glyph: stroke.is_some() as u32, size: (k as f32).to_bits(), place, stroke: 0 };
        if let Some(m) = self.masks.get(&key) {
            return Ok(*m);
        }
        // (a sharp corner of a line reaches further than half its width)
        let wide = stroke.map_or(0.0, |s| s.width * if s.join == Join::Miter { s.miter_limit / 2.0 } else { 0.75 });
        let b = path.bounding_box().inflate(wide, wide);
        let ink = Rect::new(b.x0 * k, b.y0 * k, b.x1 * k, b.y1 * k);
        if ink.width() > LARGEST || ink.height() > LARGEST {
            return Err(());
        }
        let ink = (!path.elements().is_empty() && (ink.width() > 0.0 || ink.height() > 0.0)).then_some(ink);
        Ok(self.mask(key, ink, |scene, t| {
            scene.set_transform(t * Affine::scale(k));
            match stroke {
                Some(s) => {
                    scene.set_stroke(s.clone());
                    scene.stroke_path(path);
                }
                None => scene.fill_path(path),
            }
        }))
    }

    /// draws what's new onto the sheets
    pub fn draw(&mut self, gpu: &mut Gpu, res: &mut Resources, bindings: &TextureBindings) {
        for s in self.sheets.iter_mut().filter(|s| s.news) {
            s.news = false;
            let mut sends = gpu.sends.borrow_mut();
            let target = vello_gpu::RenderTarget { view: &s.view, depth_view: None };
            if let Err(e) = gpu.renderer.render(&s.scene, res, sends.scene(), target, bindings, options(true)) {
                eprintln!("[mps] drawing letters: {e:?}");
            }
            sends.mark("letters");
            s.scene.reset();
        }
    }
}

/// what a letter covers, at a size of 1, down from the line it's on
fn ink(font: &FontData, glyph: u32) -> Option<Rect> {
    use skrifa::MetadataProvider;
    let f = skrifa::FontRef::from_index(font.data.as_ref(), font.index).ok()?;
    let g = f.outline_glyphs().get(skrifa::GlyphId::new(glyph))?;
    let mut pen = skrifa::outline::pen::ControlBoundsPen::new();
    g.draw(skrifa::instance::Size::new(1000.0), &mut pen).ok()?;
    let b = pen.bounding_box()?;
    let [x0, y0, x1, y1] = [b.x_min, -b.y_max, b.x_max, -b.y_min].map(|v| v as f64 / 1000.0);
    Some(Rect::new(x0, y0, x1, y1))
}

#[cfg(test)]
mod tests {
    use super::place;

    #[test]
    fn places_are_near() {
        assert_eq!(place(10.0, 3.1), ([10, 3], [0, 0]));
        assert_eq!(place(10.2, 3.9), ([10, 4], [1, 0]));
        assert_eq!(place(-0.3, 0.5), ([-1, 0], [3, 2]));
        for i in -400..400 {
            let x = i as f64 * 0.0371;
            let (at, part) = place(x, 0.0);
            assert!((at[0] as f64 + part[0] as f64 / 4.0 - x).abs() <= 0.1251 && part[0] < 4);
        }
    }
}
