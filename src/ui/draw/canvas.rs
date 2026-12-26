//! What's drawn into one picture: a list of rectangles, in order (flat.rs draws them). Each carries what cuts it off and
//! fades it, so neither takes a pass of its own. What a rectangle can't be is drawn as a part, a picture by itself: things
//! that are see-through together, and what only Vello can do (filters, shapes too large to keep).
//!
//! Where something mixes with what's under it (`blend`), all of it is one of Vello's scenes.

use super::flat::{kind, Quad, SINGLE};
use super::paint::Textures;
use super::sheet::{place, Mask};
use crate::ui::Rgba;
use vello_common::color::{AlphaColor, Srgb};
use vello_common::filter_effects::Filter;
use vello_common::kurbo::{Affine, BezPath, Join, Point, Rect, RoundedRect, RoundedRectRadii, Shape, Stroke};
use vello_common::paint::{Image, ImageSource, TextureRegion};
use vello_common::peniko::{BlendMode, Compose, Extend, Gradient, GradientKind, ImageQuality, ImageSampler, Mix};
use vello_gpu::{Resources, Scene, TextureId};

/// from how many pixels on an area is large (another pipeline costs as much as some thousand pixels)
const LARGE: f64 = 40_000.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Tex {
    /// (goes with any)
    None,
    Id(TextureId),
    Sheet(usize),
    Part(usize),
}

/// rectangles that are one draw: they read the same texture
pub(super) struct Run {
    pub tex: Tex,
    /// a large area of one kind that nothing cuts off, for that kind's own pipeline
    pub only: Option<usize>,
    pub from: usize,
    pub to: usize,
}

pub(super) enum Body {
    Flat { quads: Vec<Quad>, runs: Vec<Run> },
    Vello(Box<Scene>),
}

impl Body {
    fn flat() -> Body {
        Body::Flat { quads: vec![], runs: vec![] }
    }
}

pub(super) struct Part {
    pub body: Body,
    pub size: (u32, u32),
}

/// a box with round corners that cuts off what's in it, and fades it towards its edges
#[derive(Clone, Copy)]
struct Round {
    t: Affine,
    w: f64,
    h: f64,
    radii: [f64; 4],
    fade: [f32; 4],
}

impl Round {
    /// whether a rectangle is well inside, where it changes nothing
    fn holds(&self, r: Rect) -> bool {
        let to = self.t.inverse();
        let margin = 1.0 / super::paint::det_scale(&self.t);
        let safe = Rect::new(self.fade[3] as f64 + margin, self.fade[0] as f64 + margin, self.w - self.fade[1] as f64 - margin, self.h - self.fade[2] as f64 - margin);
        [(r.x0, r.y0), (r.x1, r.y0), (r.x1, r.y1), (r.x0, r.y1)].into_iter().all(|p| {
            let p = to * Point::from(p);
            let radius = self.radii[match (p.x < self.w / 2.0, p.y < self.h / 2.0) {
                (true, true) => 0,
                (false, true) => 1,
                (false, false) => 2,
                (true, false) => 3,
            }];
            let q = [radius - p.x.min(self.w - p.x), radius - p.y.min(self.h - p.y)];
            safe.contains(p) && (q[0] <= 0.0 || q[1] <= 0.0 || q[0].hypot(q[1]) <= radius - margin)
        })
    }
}

#[derive(Clone, Copy)]
struct Clip {
    rect: Rect,
    round: Option<Round>,
}

/// what's being drawn into: the picture, or a part of it
struct Layer {
    body: Body,
    /// its top left corner in the picture
    origin: (f64, f64),
    size: (u32, u32),
    clips: Vec<Clip>,
}

enum Open {
    Clip,
    /// a part, and how opaque it is
    Part(f32),
    /// a clip whose inside is a part
    ClipPart,
    /// in one of Vello's scenes: a layer, a clip, and a layer that fades at its edges
    SceneLayer,
    SceneClip,
    SceneFade { t: Affine, w: f64, h: f64, fade: [f32; 4] },
}

/// what a box is filled with
pub(super) enum Fill {
    Color(Rgba),
    Gradient(Gradient),
}

pub struct Canvas {
    size: (u32, u32),
    /// parts that are done, in the order they're drawn
    pub(super) parts: Vec<Part>,
    layers: Vec<Layer>,
    open: Vec<Open>,
}

pub(super) fn rounded(r: Rect, [a, b, c, d]: [f64; 4]) -> RoundedRect {
    RoundedRect::from_rect(r, RoundedRectRadii::new(a, b, c, d))
}

fn color(c: Rgba) -> AlphaColor<Srgb> {
    AlphaColor::new(c)
}

fn floats(r: Rect) -> [f32; 4] {
    [r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32]
}

/// how much larger things are drawn, if they're neither turned nor stretched
fn even(t: &Affine) -> Option<f64> {
    let [a, b, c, d, ..] = t.as_coeffs();
    (b.abs() < 1e-6 && c.abs() < 1e-6 && a > 0.0 && (a - d).abs() < a * 2e-3).then_some(a)
}

impl Canvas {
    /// `mixes`: something in it mixes with what's under it
    pub fn new(size: (u32, u32), mixes: bool) -> Canvas {
        let body = if mixes { Body::Vello(Box::new(Scene::new(size.0 as u16, size.1 as u16))) } else { Body::flat() };
        let rect = Rect::new(0.0, 0.0, size.0 as f64, size.1 as f64);
        Canvas { size, parts: vec![], layers: vec![Layer { body, origin: (0.0, 0.0), size, clips: vec![Clip { rect, round: None }] }], open: vec![] }
    }

    pub fn size(&self) -> (f64, f64) {
        (self.size.0 as f64, self.size.1 as f64)
    }

    pub(super) fn main(&self) -> &Body {
        &self.layers[0].body
    }

    /// what's drawn now goes into one of Vello's scenes: that, and from the picture to it
    pub(super) fn scene(&mut self) -> Option<(&mut Scene, Affine)> {
        let l = self.layers.last_mut().unwrap();
        let shift = Affine::translate((-l.origin.0, -l.origin.1));
        match &mut l.body {
            Body::Vello(s) => Some((s, shift)),
            _ => None,
        }
    }

    /// a rectangle that's `rect` in its own units
    fn put(&mut self, t: Affine, rect: Rect, tex: Tex, mut q: Quad) {
        let l = self.layers.last_mut().unwrap();
        let clip = *l.clips.last().unwrap();
        let bounds = t.transform_rect_bbox(rect);
        let shown = bounds.inflate(1.0, 1.0).intersect(clip.rect);
        if shown.width() <= 0.0 || shown.height() <= 0.0 {
            return;
        }
        let Body::Flat { quads, runs } = &mut l.body else { return };
        let (ox, oy) = l.origin;
        let [a, b, c, d, e, f] = t.as_coeffs();
        q.t = [a as f32, b as f32, c as f32, d as f32];
        q.at[0] = (e - ox) as f32;
        q.at[1] = (f - oy) as f32;
        q.rect = floats(rect);
        q.clip = floats(clip.rect - vello_common::kurbo::Vec2::new(ox, oy));
        q.size = [l.size.0 as f32, l.size.1 as f32, 0.0, 0.0];
        if let Some(r) = clip.round.filter(|r| !r.holds(shown)) {
            let [a, b, c, d, e, f] = (r.t.inverse() * Affine::translate((ox, oy))).as_coeffs();
            q.round_t = [a as f32, b as f32, c as f32, d as f32];
            q.round_at = [e as f32, f as f32, r.w as f32, r.h as f32];
            q.round_radii = r.radii.map(|v| v as f32);
            q.fade = r.fade;
        }
        // (whole pixels are right up to its edge where nothing's cut off)
        let free = q.round_at[2] == 0.0 && clip.rect.contains_rect(bounds);
        let only = SINGLE.iter().position(|k| *k == q.at[2]).filter(|_| free && bounds.area() >= LARGE);
        quads.push(q);
        let to = quads.len();
        match runs.last_mut().filter(|r| r.only.is_none() && only.is_none()) {
            Some(r) if r.tex == tex || tex == Tex::None => r.to = to,
            // (what came before needs no texture)
            Some(r) if r.tex == Tex::None => (r.tex, r.to) = (tex, to),
            _ => runs.push(Run { tex, only, from: to - 1, to }),
        }
    }

    pub(super) fn fill(&mut self, textures: &mut Textures, t: Affine, rect: Rect, radii: [f64; 4], fill: &Fill) {
        if self.scene().is_none() {
            let radii_ = radii.map(|r| r as f32);
            match fill {
                Fill::Color(c) => {
                    if c[3] > 0.0 {
                        self.put(t, rect, Tex::None, Quad { at: [0.0, 0.0, kind::BOX, 1.0], radii: radii_, color: *c, ..Default::default() });
                    }
                    return;
                }
                Fill::Gradient(g) => {
                    let (kind, map) = match g.kind {
                        GradientKind::Linear(p) => (kind::LINEAR, [p.start.x as f32, p.start.y as f32, p.end.x as f32, p.end.y as f32]),
                        GradientKind::Radial(p) => (kind::RADIAL, [p.end_center.x as f32, p.end_center.y as f32, p.end_radius, 0.0]),
                        GradientKind::Sweep(p) => (kind::SWEEP, [p.center.x as f32, p.center.y as f32, p.start_angle, 0.0]),
                    };
                    if let Some(row) = textures.flat().ramp(g) {
                        self.put(t, rect, Tex::None, Quad { at: [0.0, 0.0, kind, 1.0], radii: radii_, map, more: [row, 0.0, 0.0, 0.0], ..Default::default() });
                        return;
                    }
                }
            }
            self.vello(Some(t.transform_rect_bbox(rect)));
            self.fill(textures, t, rect, radii, fill);
            return self.pop();
        }
        let (s, shift) = self.scene().unwrap();
        s.set_transform(shift * t);
        s.reset_paint_transform();
        match fill {
            Fill::Color(c) => s.set_paint(color(*c)),
            Fill::Gradient(g) => s.set_paint(g.clone()),
        }
        if radii == [0.0; 4] {
            s.fill_rect(&rect);
        } else {
            s.fill_path(&rounded(rect, radii).to_path(0.1));
        }
    }

    /// a box in one colour, in the picture's pixels
    pub fn round_box(&mut self, rect: Rect, radius: f64, c: Rgba) {
        self.put(Affine::IDENTITY, rect, Tex::None, Quad { at: [0.0, 0.0, kind::BOX, 1.0], radii: [radius as f32; 4], color: c, ..Default::default() });
    }

    /// a line `width` wide inside a box's edge
    pub(super) fn border(&mut self, t: Affine, rect: Rect, radii: [f64; 4], width: f64, c: Rgba) {
        if let Some((s, shift)) = self.scene() {
            let inner = rounded(rect.inset(-width / 2.0), radii.map(|r| (r - width / 2.0).max(0.0)));
            s.set_transform(shift * t);
            s.reset_paint_transform();
            s.set_paint(color(c));
            s.set_stroke(Stroke::new(width));
            s.stroke_path(&inner.to_path(0.1));
            return;
        }
        self.put(t, rect, Tex::None, Quad { at: [0.0, 0.0, kind::BORDER, 1.0], radii: radii.map(|r| r as f32), color: c, more: [width as f32, 0.0, 0.0, 0.0], ..Default::default() });
    }

    /// the shadow of a box, blurred by `sigma`
    pub(super) fn shadow(&mut self, t: Affine, rect: Rect, radius: f32, sigma: f32, c: Rgba) {
        if let Some((s, shift)) = self.scene() {
            s.set_transform(shift * t);
            s.reset_paint_transform();
            s.set_paint(color(c));
            s.fill_blurred_rounded_rect(&rect, radius, sigma);
            return;
        }
        // (Vello's numbers, vello_common's encode.rs: Copyright the Vello Authors, Apache-2.0 OR MIT)
        let rect = rect.abs();
        let (w, h) = (rect.width() as f32, rect.height() as f32);
        let dev = sigma.max(1e-6);
        let edge = w.min(h);
        let most = 0.5 * edge;
        if most <= 0.0 {
            return;
        }
        let radius = radius.min(most);
        let r0 = radius.hypot(dev * 1.15).min(most);
        let r1 = radius.hypot(dev * 2.0).min(most);
        let long = |v: f32| (-(0.5 / dev * v).powi(2)).exp();
        let delta = 1.25 * dev * (long(w) - long(h));
        let (cw, ch) = (w + delta.min(0.0), h - delta.max(0.0));
        let scale = 0.5 * erf7(0.5 / dev * (cw.max(ch) - 0.5 * radius));
        let middle = rect.center();
        self.put(
            t,
            rect.inflate(2.5 * sigma as f64, 2.5 * sigma as f64),
            Tex::None,
            Quad { at: [0.0, 0.0, kind::SHADOW, 1.0], radii: [edge, 0.0, 0.0, 0.0], color: c, map: [middle.x as f32, middle.y as f32, cw, ch], more: [r1, 2.0 * r1 / r0, scale, 1.0 / dev], ..Default::default() },
        );
    }

    /// whether what's drawn now is Vello's to draw
    pub(super) fn is_vello(&mut self) -> bool {
        self.scene().is_some()
    }

    /// a texture that goes from `at`, `scale` units for each of its pixels, as far as `rect`. `fine`: for one that's shown
    /// larger or smaller than it is
    #[allow(clippy::too_many_arguments)]
    pub(super) fn picture(&mut self, t: Affine, rect: Rect, radii: [f64; 4], tex: TextureId, at: (f64, f64), scale: (f64, f64), fine: bool, alpha: f32) {
        if let Some((s, shift)) = self.scene() {
            s.set_transform(shift * t);
            s.set_paint(Image {
                image: ImageSource::external_texture(tex, TextureRegion::Full, true),
                sampler: ImageSampler { x_extend: Extend::Pad, y_extend: Extend::Pad, quality: if fine { ImageQuality::High } else { ImageQuality::Medium }, alpha },
            });
            s.set_paint_transform(Affine::translate(at) * Affine::scale_non_uniform(scale.0, scale.1));
            if radii == [0.0; 4] {
                s.fill_rect(&rect);
            } else {
                s.fill_path(&rounded(rect, radii).to_path(0.1));
            }
            s.reset_paint_transform();
            return;
        }
        let map = [at.0 as f32, at.1 as f32, (1.0 / scale.0) as f32, (1.0 / scale.1) as f32];
        self.put(t, rect, Tex::Id(tex), Quad { at: [0.0, 0.0, if fine { kind::FINE } else { kind::PICTURE }, alpha], radii: radii.map(|r| r as f32), map, ..Default::default() });
    }

    /// a part of a texture (x, y, width, height in its pixels), its top left at `at` and `scale` units for each of its pixels,
    /// over all of `rect`: over and over with `again`. `tint`: its colours times that (Vello can't: `Sprite::tinted`). `smooth`: its pixels melt into each other, else they stay squares
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sprite(&mut self, t: Affine, rect: Rect, radii: [f64; 4], tex: TextureId, part: [f64; 4], at: (f64, f64), scale: (f64, f64), again: bool, smooth: bool, tint: [f32; 3], alpha: f32) {
        if rect.width() <= 0.0 || rect.height() <= 0.0 || part[2] <= 0.0 || part[3] <= 0.0 {
            return;
        }
        if let Some((s, shift)) = self.scene() {
            // (each of them by itself: Vello repeats whole textures only)
            let (w, h) = (part[2] * scale.0, part[3] * scale.1);
            let from = |lo: f64, at: f64, size: f64| if again { ((lo - at) / size).floor() as i64 } else { 0 };
            let to = |hi: f64, at: f64, size: f64| if again { ((hi - at) / size).ceil() as i64 } else { 1 };
            s.set_transform(shift * t);
            let copies = (from(rect.y0, at.1, h)..to(rect.y1, at.1, h)).flat_map(|y| (from(rect.x0, at.0, w)..to(rect.x1, at.0, w)).map(move |x| (x, y)));
            for (x, y) in copies.take(10_000) {
                let (x, y) = (at.0 + x as f64 * w, at.1 + y as f64 * h);
                s.set_paint(Image {
                    image: ImageSource::external_texture(tex, TextureRegion::Full, true),
                    sampler: ImageSampler { x_extend: Extend::Pad, y_extend: Extend::Pad, quality: if smooth { ImageQuality::High } else { ImageQuality::Low }, alpha },
                });
                s.set_paint_transform(Affine::translate((x - part[0] * scale.0, y - part[1] * scale.1)) * Affine::scale_non_uniform(scale.0, scale.1));
                let r = Rect::new(x, y, x + w, y + h).intersect(rect);
                if r.width() > 0.0 && r.height() > 0.0 {
                    s.fill_rect(&r);
                }
            }
            s.reset_paint_transform();
            return;
        }
        let map = [at.0 as f32, at.1 as f32, (1.0 / scale.0) as f32, (1.0 / scale.1) as f32];
        let quad = Quad {
            at: [0.0, 0.0, if smooth { kind::FINE } else { kind::CRISP }, alpha],
            radii: radii.map(|r| r as f32),
            // (how opaque that is says if it's there again and again: flat.wgsl)
            color: [tint[0], tint[1], tint[2], if again { 2.0 } else { 1.0 }],
            map,
            more: part.map(|v| v as f32),
            ..Default::default()
        };
        self.put(t, rect, Tex::Id(tex), quad);
    }

    /// something from a sheet, where it is in the picture
    /// `off`: left out where the same thing covers it that far away, in its pixels ([0, 0]: nowhere)
    fn mask(&mut self, m: Mask, [x, y]: [i32; 2], c: Rgba, off: [f32; 2]) {
        let (x, y) = ((x + m.from[0]) as f64, (y + m.from[1]) as f64);
        let rect = Rect::new(x, y, x + m.size[0] as f64, y + m.size[1] as f64);
        let map = [(x - m.at[0] as f64) as f32, (y - m.at[1] as f64) as f32, 1.0, 1.0];
        self.put(Affine::IDENTITY, rect, Tex::Sheet(m.sheet), Quad { at: [0.0, 0.0, kind::MASK, 1.0], color: c, map, more: [off[0], off[1], 0.0, 0.0], ..Default::default() });
    }

    /// the same, under a transform (from its own pixels)
    fn mask_at(&mut self, m: Mask, t: Affine, c: Rgba, off: [f32; 2]) {
        let (x, y) = (m.from[0] as f64, m.from[1] as f64);
        let rect = Rect::new(x, y, x + m.size[0] as f64, y + m.size[1] as f64);
        let map = [(x - m.at[0] as f64) as f32, (y - m.at[1] as f64) as f32, 1.0, 1.0];
        self.put(t, rect, Tex::Sheet(m.sheet), Quad { at: [0.0, 0.0, kind::MASK, 1.0], color: c, map, more: [off[0], off[1], 0.0, 0.0], ..Default::default() });
    }

    /// a run's letters (`stroke`: their outlines, that wide). `still`: how large they are isn't changing just now: while it is,
    /// those of a size near it are stretched
    #[allow(clippy::too_many_arguments)]
    pub(super) fn letters(&mut self, textures: &mut Textures, res: &mut Resources, run: &crate::ui::text::Run, t: Affine, c: Rgba, stroke: Option<f64>, still: bool) {
        self.run(textures, res, run, t, c, stroke, None, still);
    }

    /// a run's letters as their own shadow, `by` units from them. `through`: they're see-through, so it's left out under each
    #[allow(clippy::too_many_arguments)]
    pub(super) fn echo(&mut self, textures: &mut Textures, res: &mut Resources, run: &crate::ui::text::Run, t: Affine, c: Rgba, by: (f64, f64), through: bool, still: bool) {
        self.run(textures, res, run, t * Affine::translate(by), c, None, through.then_some(by), still);
    }

    #[allow(clippy::too_many_arguments)]
    fn run(&mut self, textures: &mut Textures, res: &mut Resources, run: &crate::ui::text::Run, t: Affine, c: Rgba, stroke: Option<f64>, from: Option<(f64, f64)>, still: bool) {
        if c[3] <= 0.0 {
            return;
        }
        if self.scene().is_none() {
            let sheets = &mut textures.flat().sheets;
            let k = even(&t).filter(|_| still);
            let near = 2f64.powf((super::paint::det_scale(&t).log2() * 2.0).ceil() / 2.0);
            let size = k.unwrap_or(near);
            let mut large = false;
            for g in &run.glyphs {
                let at = Point::new(g.x as f64, g.y as f64);
                // (a pixel font's letters begin at a whole pixel)
                let put = |p: Point| if run.pixels { ([p.x.round() as i32, p.y.round() as i32], [0; 2]) } else { place(p.x, p.y) };
                let (whole, part) = if k.is_some() { put(t * at) } else { ([0; 2], [0; 2]) };
                // (how far the letter is from its shadow, in the mask's pixels)
                let off = from.map_or([0.0; 2], |(x, y)| match k {
                    Some(_) => {
                        let ([lx, ly], _) = put(t * Point::new(at.x - x, at.y - y));
                        [(whole[0] - lx) as f32, (whole[1] - ly) as f32]
                    }
                    None => [(x * near) as f32, (y * near) as f32],
                });
                match sheets.letter(res, &run.font, g.id, run.em as f64 * size, part, stroke.map(|s| s * size)) {
                    Ok(None) => {}
                    Ok(Some(m)) if k.is_some() => self.mask(m, whole, c, off),
                    Ok(Some(m)) => self.mask_at(m, t * Affine::translate(at.to_vec2()) * Affine::scale(1.0 / near), c, off),
                    Err(()) => large = true,
                }
            }
            if !large {
                return;
            }
            // (too large to keep: those are drawn each time)
            self.vello(None);
            let (s, shift) = self.scene().unwrap();
            let far = |g: &&glifo::Glyph| textures.flat().sheets.letter(res, &run.font, g.id, run.em as f64 * size, [0; 2], stroke.map(|s| s * size)).is_err();
            let glyphs: Vec<glifo::Glyph> = run.glyphs.iter().filter(far).copied().collect();
            draw_run(s, res, run, glyphs, shift * t, c, stroke, from);
            return self.pop();
        }
        let (s, shift) = self.scene().unwrap();
        draw_run(s, res, run, run.glyphs.clone(), shift * t, c, stroke, from);
    }

    /// a shape, filled or as a line
    #[allow(clippy::too_many_arguments)]
    pub(super) fn shape(&mut self, textures: &mut Textures, t: Affine, path: &BezPath, fill: &Fill, paint_at: Affine, stroke: Option<&Stroke>, still: bool) {
        if self.scene().is_none() {
            if let Fill::Color(c) = fill {
                let k = even(&t).filter(|_| still);
                let near = 2f64.powf((super::paint::det_scale(&t).log2() * 2.0).ceil() / 2.0);
                let (whole, part) = if k.is_some() { let [.., x, y] = t.as_coeffs(); place(x, y) } else { ([0; 2], [0; 2]) };
                match textures.flat().sheets.shape(path, k.unwrap_or(near), part, stroke) {
                    Ok(None) => return,
                    Ok(Some(m)) if k.is_some() => return self.mask(m, whole, *c, [0.0; 2]),
                    Ok(Some(m)) => return self.mask_at(m, t * Affine::scale(1.0 / near), *c, [0.0; 2]),
                    Err(()) => {}
                }
            }
            let wide = stroke.map_or(0.0, |s| s.width * s.miter_limit);
            self.vello(Some(t.transform_rect_bbox(path.bounding_box().inflate(wide, wide))));
            self.shape(textures, t, path, fill, paint_at, stroke, still);
            return self.pop();
        }
        let (s, shift) = self.scene().unwrap();
        s.set_transform(shift * t);
        s.set_paint_transform(paint_at);
        match fill {
            Fill::Color(c) => s.set_paint(color(*c)),
            Fill::Gradient(g) => s.set_paint(g.clone()),
        }
        match stroke {
            Some(st) => {
                s.set_stroke(st.clone());
                s.stroke_path(path);
            }
            None => s.fill_path(path),
        }
        s.reset_paint_transform();
    }

    /// what follows, until its `pop`, is cut off at a box, and fades towards its edges (top, right, bottom, left).
    /// `filters`: there are filters in it (Vello's clips don't cut what those draw)
    pub(super) fn clip(&mut self, t: Affine, rect: Rect, radii: [f64; 4], fade: [f32; 4], filters: bool) {
        let fades = fade.iter().any(|f| *f > 0.0);
        if let Some((s, shift)) = self.scene() {
            s.set_transform(shift * t);
            let open = if fades {
                s.push_clip_layer(&rounded(rect, radii).to_path(0.1));
                Open::SceneFade { t, w: rect.width(), h: rect.height(), fade }
            } else if filters {
                s.push_clip_layer(&rounded(rect, radii).to_path(0.1));
                Open::SceneLayer
            } else {
                s.push_clip_path(&rounded(rect, radii).to_path(0.1));
                Open::SceneClip
            };
            self.open.push(open);
            return;
        }
        let l = self.layers.last_mut().unwrap();
        let old = *l.clips.last().unwrap();
        let bounds = t.transform_rect_bbox(rect).intersect(old.rect);
        let bounds = if bounds.width() > 0.0 && bounds.height() > 0.0 { bounds } else { Rect::from_origin_size(old.rect.origin(), (0.0, 0.0)) };
        let [_, b, c, ..] = t.as_coeffs();
        let straight = b.abs() < 1e-9 && c.abs() < 1e-9;
        if straight && radii == [0.0; 4] && !fades {
            l.clips.push(Clip { rect: bounds, round: old.round });
            self.open.push(Open::Clip);
            return;
        }
        let round = Round { t: t * Affine::translate((rect.x0, rect.y0)), w: rect.width(), h: rect.height(), radii, fade };
        // (each has one round clip: a second one only if the first cuts off nothing of it)
        if old.round.is_none_or(|o| o.holds(bounds)) {
            l.clips.push(Clip { rect: bounds, round: Some(round) });
            self.open.push(Open::Clip);
        } else {
            self.part(Some(bounds), false);
            self.layers.last_mut().unwrap().clips.push(Clip { rect: bounds, round: Some(round) });
            self.open.push(Open::ClipPart);
        }
    }

    fn part(&mut self, bounds: Option<Rect>, vello: bool) {
        let l = self.layers.last().unwrap();
        let all = l.clips.last().unwrap().rect;
        let b = bounds.map_or(all, |b| b.inflate(1.0, 1.0).intersect(all));
        let (x0, y0) = (b.x0.floor().max(0.0), b.y0.floor().max(0.0));
        // (in steps, so a texture is of use for the next one as well)
        let side = |from: f64, to: f64| ((to.ceil() - from).max(1.0) as u32).next_multiple_of(64);
        let size = (side(x0, b.x1), side(y0, b.y1));
        let body = if vello { Body::Vello(Box::new(Scene::new(size.0 as u16, size.1 as u16))) } else { Body::flat() };
        let rect = Rect::new(x0, y0, x0 + size.0 as f64, y0 + size.1 as f64);
        self.layers.push(Layer { body, origin: (x0, y0), size, clips: vec![Clip { rect, round: None }] });
    }

    /// what follows, until its `pop`, is a part, drawn by Vello
    fn vello(&mut self, bounds: Option<Rect>) {
        self.part(bounds, true);
        self.open.push(Open::Part(1.0));
    }

    /// what follows, until its `pop`, is see-through as one. `bounds`: as far as it reaches in the picture, if that's known
    pub(super) fn group(&mut self, alpha: f32, bounds: Option<Rect>) {
        if let Some((s, _)) = self.scene() {
            s.push_opacity_layer(alpha);
            self.open.push(Open::SceneLayer);
            return;
        }
        self.part(bounds, false);
        self.open.push(Open::Part(alpha));
    }

    /// what follows, until its `pop`, goes through a filter (the scene's transform is what its numbers are scaled by). What
    /// that takes is two to `pop` where it isn't in a scene already: says how many
    pub(super) fn filter(&mut self, t: Affine, filter: Filter, bounds: Option<Rect>) -> u32 {
        let mut n = 1;
        if self.scene().is_none() {
            self.vello(bounds);
            n += 1;
        }
        let (s, shift) = self.scene().unwrap();
        s.set_transform(shift * t);
        s.push_filter_layer(filter);
        self.open.push(Open::SceneLayer);
        n
    }

    /// what follows, until its `pop`, mixes with what's under it
    pub(super) fn blend(&mut self, mix: Mix) {
        match self.scene() {
            Some((s, _)) => {
                s.push_blend_layer(BlendMode::new(mix, Compose::SrcOver));
                self.open.push(Open::SceneLayer);
            }
            // (nothing under it in this picture)
            None => self.group(1.0, None),
        }
    }

    pub(super) fn pop(&mut self) {
        match self.open.pop() {
            Some(Open::Clip) => {
                self.layers.last_mut().unwrap().clips.pop();
            }
            Some(Open::Part(alpha)) => self.show(alpha),
            Some(Open::ClipPart) => self.show(1.0),
            Some(Open::SceneLayer) => self.scene().unwrap().0.pop_layer(),
            Some(Open::SceneClip) => {
                self.scene().unwrap().0.pop_clip();
            }
            Some(Open::SceneFade { t, w, h, fade }) => {
                let (s, shift) = self.scene().unwrap();
                fade_out(s, shift * t, w, h, fade);
                s.pop_layer();
            }
            None => {}
        }
    }

    /// a part is done: it's a picture in what it's part of
    fn show(&mut self, alpha: f32) {
        let l = self.layers.pop().unwrap();
        if matches!(&l.body, Body::Flat { quads, .. } if quads.is_empty()) {
            return;
        }
        let rect = Rect::new(l.origin.0, l.origin.1, l.origin.0 + l.size.0 as f64, l.origin.1 + l.size.1 as f64);
        self.parts.push(Part { body: l.body, size: l.size });
        let map = [rect.x0 as f32, rect.y0 as f32, 1.0, 1.0];
        self.put(Affine::IDENTITY, rect, Tex::Part(self.parts.len() - 1), Quad { at: [0.0, 0.0, kind::PICTURE, alpha], map, ..Default::default() });
    }
}

fn erf7(x: f32) -> f32 {
    let x = x * std::f32::consts::FRAC_2_SQRT_PI;
    let xx = x * x;
    let x = x + (0.24295 + (0.03395 + 0.0104 * xx) * xx) * (x * xx);
    x / (1.0 + x * x).sqrt()
}

/// `from`: how far these are from the letters they're the shadow of, which take themselves out of it
#[allow(clippy::too_many_arguments)]
fn draw_run(s: &mut Scene, res: &mut Resources, run: &crate::ui::text::Run, glyphs: Vec<glifo::Glyph>, t: Affine, c: Rgba, stroke: Option<f64>, from: Option<(f64, f64)>) {
    if let Some((x, y)) = from {
        s.push_opacity_layer(1.0);
        draw_run(s, res, run, glyphs.clone(), t, c, stroke, None);
        s.push_blend_layer(BlendMode::new(Mix::Normal, Compose::DestOut));
        draw_run(s, res, run, glyphs, t * Affine::translate((-x, -y)), [0.0, 0.0, 0.0, 1.0], stroke, None);
        s.pop_layer();
        s.pop_layer();
        return;
    }
    s.set_transform(t);
    s.reset_paint_transform();
    s.set_paint(color(c));
    let _ = match stroke {
        Some(w) => {
            s.set_stroke(Stroke::new(w).with_join(Join::Round));
            s.glyph_run(res, &run.font).font_size(run.em).hint(false).stroke_glyphs(glyphs.into_iter())
        }
        None => s.glyph_run(res, &run.font).font_size(run.em).hint(false).fill_glyphs(glyphs.into_iter()),
    };
}

/// cuts a layer's alpha towards the edges of a box, with a gradient for each
fn fade_out(s: &mut Scene, t: Affine, w: f64, h: f64, fade: [f32; 4]) {
    for (edge, amount) in fade.iter().enumerate().filter(|(_, a)| **a > 0.0) {
        // (only as long as the faded part: a gradient has so many steps and no more, which would show as stripes over the
        // length of a long list)
        let far = (*amount as f64).min(if edge % 2 == 0 { h } else { w });
        let (from, to) = match edge {
            0 => (Point::new(0.0, 0.0), Point::new(0.0, far)),
            1 => (Point::new(w, 0.0), Point::new(w - far, 0.0)),
            2 => (Point::new(0.0, h), Point::new(0.0, h - far)),
            _ => (Point::new(0.0, 0.0), Point::new(far, 0.0)),
        };
        let g = Gradient::new_linear(from, to).with_stops([(0.0, color([0.0; 4])), (1.0, color([0.0, 0.0, 0.0, 1.0]))].as_slice());
        s.set_transform(t);
        s.push_blend_layer(BlendMode::new(Mix::Normal, Compose::DestIn));
        s.set_paint(g);
        s.reset_paint_transform();
        s.fill_rect(&Rect::new(0.0, 0.0, w, h));
        s.pop_layer();
    }
}
