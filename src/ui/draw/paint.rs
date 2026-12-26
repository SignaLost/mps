//! Draws a display list with Vello on the interface layer's thread, evaluating the
//! animations at the frame's time.

use super::backdrop::Halve;
use super::canvas::{Canvas, Fill};
use super::fewer::{self, Blurred};
use super::replay::{Spot, Step};
use crate::video::share::Stamp;
use crate::ui::{Blend, Fit, GradientKind, Item, Pixels, ResolvedGradient, ResolvedStroke, Rgba, Sprite};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use vello_common::color::{AlphaColor, Srgb};
use vello_common::filter_effects::{EdgeMode, Filter, FilterPrimitive};
use vello_common::kurbo::{Affine, BezPath, Cap, Join, PathEl, Point, Rect, Stroke};
use vello_common::peniko::{Extend, Gradient, Mix};
use vello_gpu::{Resources, TextureBindings, TextureId};

fn paint(c: Rgba) -> AlphaColor<Srgb> {
    AlphaColor::<Srgb>::new(c)
}

/// a colour, more see-through
fn faint([r, g, b, a]: Rgba, alpha: f32) -> Rgba {
    [r, g, b, a * alpha]
}

/// pictures uploaded to the graphics card, one texture per picture; a texture not drawn
/// for a while is let go
pub struct Textures {
    pub(super) device: wgpu::Device,
    queue: wgpu::Queue,
    pub bindings: TextureBindings,
    map: HashMap<u64, (TextureId, u64, wgpu::TextureView)>,
    pub(super) next: u64,
    pub(super) frame: u64,
    pub shaders: crate::ui::draw::shader::Painter,
    pub(super) offscreen: HashMap<Purpose, Offscreen>,
    pub(super) next_offscreen: u64,
    video: Option<VideoTex>,
    /// the images shared with the video thread (see video/share.rs)
    shared: Option<SharedVideo>,
    /// the last picture in the images before these, shown until these have one
    kept: Option<KeptVideo>,
    /// the two tracks'
    subtitles: [Option<Subtitles>; 2],
    subtitle_painter: Option<crate::subs::draw::Painter>,
    pub sends: super::sends::Shared,
    pub(super) mippers: [Option<super::backdrop::Mipper>; 3],
    pub(super) softener: Option<super::soften::Softener>,
    /// how round corners are in the picture being drawn
    pub corners: f32,
    /// from the picture being drawn to the window's own pixels (what's under glass may be drawn smaller)
    pub(super) grow: Affine,
    blits: Option<super::blit::Blits>,
    /// what went into the last picture's textures (replay.rs)
    pub(super) steps: Vec<std::rc::Rc<super::replay::Step>>,
    /// the textures that needn't be made again (same.rs)
    pub(super) same: super::same::Same,
    /// the blurred pictures of this frame that are kept, by list (upper) and item (fewer.rs)
    pub(super) blurred: HashMap<(bool, usize), Blurred>,
    pub(super) shadows: HashMap<(bool, usize), Blurred>,
    flat: Option<super::flat::Flat>,
    /// what the last picture's steps show may not be there any more
    pub(super) renewed: bool,
}

/// a track's subtitles as drawn for the window size `size`
struct Subtitles {
    tex_id: TextureId,
    size: (u32, u32),
    /// the texture's and the picture's ids
    drawn: (u64, u64),
    /// the part of the texture they're in
    part: Rect,
}

struct KeptVideo {
    _tex: wgpu::Texture,
    view: wgpu::TextureView,
    tex_id: TextureId,
    size: (u32, u32),
    serial: u64,
    target: Stamp,
}

struct SharedVideo {
    generation: u64,
    size: (u32, u32),
    images: Vec<(wgpu::Texture, wgpu::TextureView, TextureId)>,
    /// the images read in the last frame and this one
    read: [Option<usize>; 2],
    /// the last read one's serial and target time
    shown: (u64, Stamp),
    /// a new window size, and the frame it was first seen (images are remade once it holds)
    resize: Option<((u32, u32), u64)>,
}

impl Textures {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let sends = super::sends::Sends::new(device.clone(), queue.clone());
        let shaders = crate::ui::draw::shader::Painter::new(device.clone(), queue.clone(), sends.clone());
        Textures { device, queue, sends, bindings: TextureBindings::default(), map: HashMap::new(), next: 1, frame: 0, shaders, offscreen: HashMap::new(), next_offscreen: 0, video: None, shared: None, kept: None, subtitles: [None, None], subtitle_painter: None, mippers: [None, None, None], softener: None, corners: 1.0, grow: Affine::IDENTITY, blits: None, steps: vec![], same: Default::default(), blurred: HashMap::new(), shadows: HashMap::new(), flat: None, renewed: false }
    }

    /// a picture's texture for showing it at `k` times its size, and its size there. For one that's shown much smaller than it
    /// is, that's the smaller size of it that's nearest above: read from the full one, most of its pixels would be passed over
    fn get(&mut self, p: &Pixels, k: (f64, f64)) -> (TextureId, (f64, f64)) {
        let level = smaller(p, k);
        if level == 0 {
            return (self.texture(p, Sizes::One).0, (p.width as f64, p.height as f64));
        }
        let all = self.texture(p, Sizes::Sharp).1;
        let size = ((p.width >> level).max(1) as f64, (p.height >> level).max(1) as f64);
        // (a view of that size alone, as neither way of drawing chooses one)
        let key = p.id | (level as u64) << 58;
        self.same.used.push(super::same::Picture::Given(key));
        if let Some(t) = self.map.get_mut(&key) {
            t.1 = self.frame;
            return (t.0, size);
        }
        let view = all.texture().create_view(&wgpu::TextureViewDescriptor { base_mip_level: level, mip_level_count: Some(1), ..Default::default() });
        let id = TextureId(self.next);
        self.next += 1;
        self.bindings.insert(id, view.clone());
        self.map.insert(key, (id, self.frame, view));
        (id, size)
    }

    /// a picture's texture, uploaded on first use
    fn texture(&mut self, p: &Pixels, sizes: Sizes) -> (TextureId, wgpu::TextureView) {
        // (numbers count up from 1: the top bits are free. Those below these two are `get`'s)
        let key = p.id | (sizes as u64) << 62;
        let more = sizes != Sizes::One;
        self.same.used.push(super::same::Picture::Given(key));
        if let Some(t) = self.map.get_mut(&key) {
            t.1 = self.frame;
            return (t.0, t.2.clone());
        }
        let size = wgpu::Extent3d { width: p.width, height: p.height, depth_or_array_layers: 1 };
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mps picture"),
            size,
            mip_level_count: if more { p.width.max(p.height).max(1).ilog2() + 1 } else { 1 },
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | if more { wgpu::TextureUsages::RENDER_ATTACHMENT } else { wgpu::TextureUsages::empty() },
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &p.rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(p.width * 4), rows_per_image: Some(p.height) },
            size,
        );
        if more {
            self.halve(&tex, [0, 0, p.width, p.height], if sizes == Sizes::Sharp { Halve::Sharp } else { Halve::Picture });
        }
        let id = TextureId(self.next);
        self.next += 1;
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        self.bindings.insert(id, view.clone());
        self.map.insert(key, (id, self.frame, view.clone()));
        (id, view)
    }

    /// before a frame's drawing (both surfaces)
    pub fn begin_frame(&mut self, format: wgpu::TextureFormat) {
        self.shaders.begin_frame();
        let (device, queue) = (&self.device, &self.queue);
        self.renewed = self.flat.get_or_insert_with(|| super::flat::Flat::new(device.clone(), queue.clone(), format)).begin_frame(&self.bindings);
    }

    pub(super) fn flat(&mut self) -> &mut super::flat::Flat {
        self.flat.as_mut().expect("a frame has begun")
    }

    /// draws a canvas into a texture of its size (`over`: over what's in it)
    pub fn draw(&mut self, gpu: &mut Gpu, res: &mut Resources, canvas: &Canvas, view: &wgpu::TextureView, over: bool, step: &str) -> Result<(), String> {
        self.flat.as_mut().expect("a frame has begun").draw(gpu, res, &self.bindings, canvas, view, over, step)
    }

    /// the same, saying so if it can't be
    pub(super) fn draw_into(&mut self, gpu: &mut Gpu, res: &mut Resources, canvas: &Canvas, view: &wgpu::TextureView, over: bool) {
        if let Err(e) = self.draw(gpu, res, canvas, view, over, "textures") {
            eprintln!("[mps] drawing into a texture: {e}");
        }
    }

    /// after a frame: lets go of pictures not drawn for 10 seconds' worth of frames
    pub fn end_frame(&mut self) {
        self.frame += 1;
        let frame = self.frame;
        let old: Vec<u64> = self.map.iter().filter(|(_, (_, f, _))| frame - f > 600).map(|(k, _)| *k).collect();
        for k in old {
            if let Some((id, _, _)) = self.map.remove(&k) {
                self.bindings.remove(id);
            }
        }
        self.shaders.end_frame(&mut self.bindings);
        let old: Vec<Purpose> = self.offscreen.iter().filter(|(_, o)| frame - o.used > 600).map(|(k, _)| k.clone()).collect();
        for k in old {
            if let Some(o) = self.offscreen.remove(&k) {
                self.bindings.remove(o.tex_id);
            }
        }
    }
}

struct Level {
    t: Affine,
    /// where what's in it goes: `t`, scrolled
    inner: Affine,
    /// the part of what's in it that can show, in its units (None: not known, all of it)
    view: Option<[f32; 4]>,
    /// what's open on the canvas for it
    open: u32,
    /// how large things are isn't changing just now
    still: bool,
    color: Rgba,
    underline: f32,
    fill: Rgba,
    gradient: Option<Arc<ResolvedGradient>>,
    radius: [f64; 4],
    /// how see-through what's in it is, where that takes no layer (its colours above have it in them)
    alpha: f32,
}

/// whether an element is drawn through one of Vello's filters (a shadow shaped like it, or blur)
pub(super) fn filters(item: &Item, now: Instant) -> bool {
    matches!(item, Item::Begin { anim: a, .. } if a.drop_color.value(now)[3] > 0.0 || a.blur.value(now).iter().any(|b| *b > 0.01))
}

impl Level {
    fn close(&self, scene: &mut Canvas) {
        for _ in 0..self.open {
            scene.pop();
        }
    }

    fn filled(&self, w: f64, h: f64, now: Instant) -> Fill {
        match &self.gradient {
            Some(g) => Fill::Gradient(gradient(g, self.alpha, w, h, now)),
            None => Fill::Color(self.fill),
        }
    }
}

fn gradient(g: &ResolvedGradient, alpha: f32, w: f64, h: f64, now: Instant) -> Gradient {
    let stops: Vec<(f32, AlphaColor<Srgb>)> = g.stops.iter().map(|(o, c)| (*o, paint(faint(c.at(now), alpha)))).collect();
    let gr = match g.kind {
        GradientKind::Linear { angle } => {
            // as in CSS: the line through the centre, long enough to reach the far corners
            let a = (angle as f64).to_radians();
            let (dx, dy) = (a.sin(), -a.cos());
            let half = (w * dx.abs() + h * dy.abs()) / 2.0;
            let c = Point::new(w / 2.0, h / 2.0);
            Gradient::new_linear(Point::new(c.x - dx * half, c.y - dy * half), Point::new(c.x + dx * half, c.y + dy * half))
        }
        GradientKind::Radial { cx, cy, radius } => Gradient::new_radial(Point::new(cx as f64 * w, cy as f64 * h), radius * w.max(h) as f32),
        GradientKind::Sweep { cx, cy, start } => {
            // (peniko's angles start at 3 o'clock; ours at 12, like CSS conic gradients)
            let s = (start - 90.0).to_radians();
            Gradient::new_sweep(Point::new(cx as f64 * w, cy as f64 * h), s, s + std::f32::consts::TAU)
        }
    };
    // (one that goes round starts before the angles do, at 3 o'clock: what's past its end is its beginning)
    let extend = if matches!(g.kind, GradientKind::Sweep { .. }) { Extend::Repeat } else { Extend::Pad };
    gr.with_stops(stops.as_slice()).with_extend(extend)
}

fn mix(b: Blend) -> Mix {
    match b {
        Blend::Multiply => Mix::Multiply,
        Blend::Screen => Mix::Screen,
        Blend::Overlay => Mix::Overlay,
        Blend::Darken => Mix::Darken,
        Blend::Lighten => Mix::Lighten,
        Blend::ColorDodge => Mix::ColorDodge,
        Blend::ColorBurn => Mix::ColorBurn,
        Blend::HardLight => Mix::HardLight,
        Blend::SoftLight => Mix::SoftLight,
        Blend::Difference => Mix::Difference,
        Blend::Exclusion => Mix::Exclusion,
        Blend::Hue => Mix::Hue,
        Blend::Saturation => Mix::Saturation,
        Blend::Color => Mix::Color,
        Blend::Luminosity => Mix::Luminosity,
    }
}

/// a path partway to another with the same commands (None if they differ)
pub(crate) fn lerp_path(a: &BezPath, b: &BezPath, t: f64) -> Option<BezPath> {
    let (ea, eb) = (a.elements(), b.elements());
    if ea.len() != eb.len() {
        return None;
    }
    let l = |p: Point, q: Point| p.lerp(q, t);
    let mut out = BezPath::new();
    for (x, y) in ea.iter().zip(eb) {
        out.push(match (x, y) {
            (PathEl::MoveTo(p), PathEl::MoveTo(q)) => PathEl::MoveTo(l(*p, *q)),
            (PathEl::LineTo(p), PathEl::LineTo(q)) => PathEl::LineTo(l(*p, *q)),
            (PathEl::QuadTo(p1, p2), PathEl::QuadTo(q1, q2)) => PathEl::QuadTo(l(*p1, *q1), l(*p2, *q2)),
            (PathEl::CurveTo(p1, p2, p3), PathEl::CurveTo(q1, q2, q3)) => PathEl::CurveTo(l(*p1, *q1), l(*p2, *q2), l(*p3, *q3)),
            (PathEl::ClosePath, PathEl::ClosePath) => PathEl::ClosePath,
            _ => return None,
        });
    }
    Some(out)
}

/// the transform from a shape's view box into its content box (kept in proportion, centred)
fn view_transform(content: [f32; 4], vb: [f32; 4]) -> Affine {
    let (cw, ch) = (content[2] as f64, content[3] as f64);
    let (vw, vh) = (vb[2].max(1e-6) as f64, vb[3].max(1e-6) as f64);
    let k = (cw / vw).min(ch / vh);
    let ox = content[0] as f64 + (cw - vw * k) / 2.0;
    let oy = content[1] as f64 + (ch - vh * k) / 2.0;
    Affine::translate((ox, oy)) * Affine::scale(k) * Affine::translate((-vb[0] as f64, -vb[1] as f64))
}

/// what a frame drew, besides pixels
pub struct Drawn {
    /// something is still animating (draw again next frame)
    pub animating: bool,
    /// nothing moves until then, when a caret blinks (draw again at that time)
    pub wake: Option<Instant>,
}

/// draws the frame at `display_scale` (device pixels per logical pixel); `pointer` is in
/// logical pixels (for shaders)
/// textures shaders read this frame: what's under an element, an element's own drawing
/// (filters), and layers
#[derive(Default)]
pub struct Inputs {
    pub backdrop: HashMap<crate::ui::Id, (wgpu::TextureView, u64)>,
    /// the same, softened by as much as it asks for
    pub soft: HashMap<crate::ui::Id, (wgpu::TextureView, u64)>,
    pub content: HashMap<crate::ui::Id, (wgpu::TextureView, u64)>,
    pub layers: HashMap<String, (wgpu::TextureView, u64)>,
    /// what's under elements that blur their backdrop, by their Begin's index (this list)
    /// and from its pixels to the window's
    pub blur: HashMap<(bool, usize), (TextureId, Affine)>,
    /// elements whose backdrop, or content, is another than a picture ago
    pub changed: std::collections::HashSet<crate::ui::Id>,
}

impl Inputs {
    /// (the same textures, with another frame of the video in them)
    pub fn all_changed(&mut self) {
        self.changed.extend(self.backdrop.keys().chain(self.content.keys()).copied());
    }
}

/// what's under a surface, for drawing what an element's backdrop shows: the layers under
/// the video on their background, then the video (its texture, size and place)
pub struct Under<'a> {
    pub below: &'a [Item],
    pub background: Option<Rgba>,
    pub video: Option<&'a VideoFrame>,
    /// where it goes in the window
    pub at: Affine,
}



/// what draws scenes into textures (the interface layer's renderer and device)
pub struct Gpu<'a> {
    pub renderer: &'a mut vello_gpu::Renderer,
    pub format: wgpu::TextureFormat,
    pub sends: super::sends::Shared,
}

pub fn options(over: bool) -> vello_gpu::RenderOptions<'static> {
    let mut o = vello_gpu::RenderOptions::default();
    if over {
        o.target_init = vello_gpu::TargetInit::SrcOver;
    }
    o
}

/// what an offscreen texture is for
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum Purpose {
    /// what's under panes of glass on a surface (upper: true), the first, second, ... of a frame
    Under(bool, usize),
    /// one of those softened, the first, second, ... of a frame
    Soft(bool, usize),
    Content(crate::ui::Id),
    Layer(String),
    Subtitles(usize),
    /// a blurred picture, by what it was made from
    Blurred(u64),
}

impl Textures {
    /// a texture to draw a scene into (kept while it's used, at its size)
    pub(super) fn offscreen(&mut self, purpose: Purpose, w: u32, h: u32, format: wgpu::TextureFormat) -> (wgpu::TextureView, u64, TextureId) {
        let frame = self.frame;
        self.same.used.push(super::same::Picture::Drawn(purpose.clone()));
        if let Some(o) = self.offscreen.get_mut(&purpose) {
            if o.size == (w, h) {
                o.used = frame;
                return (o.view.clone(), o.id, o.tex_id);
            }
        }
        if let Some(old) = self.offscreen.remove(&purpose) {
            self.bindings.remove(old.tex_id);
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mps offscreen"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        // (ids apart from pictures' ids)
        self.next_offscreen += 1;
        let id = (1u64 << 62) | self.next_offscreen;
        let tex_id = TextureId(self.next);
        self.next += 1;
        self.bindings.insert(tex_id, view.clone());
        self.offscreen.insert(purpose, Offscreen { view: view.clone(), id, tex_id, size: (w, h), used: frame, levels: None });
        (view, id, tex_id)
    }

    pub(super) fn has_offscreen(&self, purpose: &Purpose, size: (u32, u32)) -> bool {
        self.offscreen.get(purpose).is_some_and(|o| o.size == size)
    }

    pub fn blits(&mut self, format: wgpu::TextureFormat) -> &super::blit::Blits {
        let (device, sends) = (&self.device, &self.sends);
        self.blits.get_or_insert_with(|| super::blit::Blits::new(device.clone(), sends.clone(), format))
    }

    /// the video frame for the interface (`w` x `h` device pixels, the window): an image
    /// shared with the video thread, or, where sharing doesn't work, the half-size copy
    pub fn video_frame(&mut self, w: u32, h: u32) -> Option<VideoFrame> {
        use std::sync::atomic::Ordering;
        if crate::video::share::FAILED.load(Ordering::Relaxed) {
            if let Some(s) = self.shared.take() {
                for (_, _, id) in s.images {
                    self.bindings.remove(id);
                }
            }
            self.drop_kept();
            return self.video();
        }
        // (not before it's known what mpv's OpenGL can draw into)
        if crate::video::share::LAYOUTS.get().is_none() {
            return self.video();
        }
        // (while the window is being resized the images stay, and the video in them is drawn
        // where it belongs in the window, see video::place: they're remade once the size has
        // held for 15 frames)
        let frame = self.frame;
        let remake = crate::video::share::again() || match self.shared.as_mut() {
            None => true,
            Some(s) if s.size == (w, h) => {
                s.resize = None;
                false
            }
            Some(s) => match s.resize {
                Some((size, since)) if size == (w, h) => frame - since >= 15,
                _ => {
                    s.resize = Some(((w, h), frame));
                    false
                }
            },
        };
        if remake {
            let generation = self.shared.as_ref().map(|s| s.generation + 1).unwrap_or(1);
            if let Some(s) = self.shared.take() {
                for (i, (tex, view, id)) in s.images.into_iter().enumerate() {
                    if s.read[1] == Some(i) {
                        self.drop_kept();
                        self.kept = Some(KeptVideo { _tex: tex, view, tex_id: id, size: s.size, serial: s.shown.0, target: s.shown.1 });
                    } else {
                        self.bindings.remove(id);
                    }
                }
            }
            let mut images = vec![];
            let mut planes = vec![];
            for _ in 0..crate::video::share::IMAGES {
                match crate::video::share::create(&self.device, w, h) {
                    Ok((tex, plane)) => {
                        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                        let id = TextureId(self.next);
                        self.next += 1;
                        self.bindings.insert(id, view.clone());
                        images.push((tex, view, id));
                        planes.push(plane);
                    }
                    Err(e) => {
                        for (_, _, id) in images {
                            self.bindings.remove(id);
                        }
                        crate::video::share::fail(&e);
                        return self.video();
                    }
                }
            }
            crate::video::share::settle(&self.device, &self.queue, images.iter().map(|i| &i.0));
            *crate::video::share::OFFER.lock().unwrap() = Some(crate::video::share::Offer { generation, width: w, height: h, planes });
            crate::video::share::READING.store(0, Ordering::Release);
            self.shared = Some(SharedVideo { generation, size: (w, h), images, read: [None; 2], shown: Default::default(), resize: None });
            // (paused, mpv draws nothing by itself)
            crate::video::redraw();
        }
        let s = self.shared.as_mut().unwrap();
        // (held until READING says which one is used: the video thread looks there after it
        // has put a newer one here)
        let latest = crate::video::share::LATEST.lock().unwrap();
        match *latest {
            Some((g, i, serial, target)) if g == s.generation => {
                // (the video thread leaves this one, and last frame's, alone)
                s.read = [s.read[1], Some(i)];
                s.shown = (serial, target);
                let mask = s.read.iter().flatten().fold(0u32, |m, i| m | (1 << i));
                crate::video::share::READING.store(mask, Ordering::Release);
                drop(latest);
                let (_, view, id) = &s.images[i];
                let v = VideoFrame { tex: *id, view: view.clone(), size: s.size, id: (1u64 << 60) | serial, serial, target: target.target, frame: target.frame, image: Some((g, i)) };
                self.drop_kept();
                Some(v)
            }
            // (no frame in the new images yet: the last one in the old, or the copy)
            _ => match &self.kept {
                Some(k) => Some(VideoFrame { tex: k.tex_id, view: k.view.clone(), size: k.size, id: (1u64 << 60) | k.serial, serial: k.serial, target: k.target.target, frame: k.target.frame, image: None }),
                None => self.video(),
            },
        }
    }

    /// before a frame is composed: gets the subtitles for a video frame (None: the newest)
    /// ready for their layers, a track's drawn again only when they changed
    pub fn subtitles(&mut self, gpu: &Gpu, frame: Option<u64>) {
        for (i, d) in crate::subs::picture(frame).into_iter().enumerate() {
            let Some(d) = d else {
                self.subtitles[i] = None;
                continue;
            };
            let (view, id, tex_id) = self.offscreen(Purpose::Subtitles(i), d.size.0, d.size.1, gpu.format);
            if self.subtitles[i].as_ref().is_none_or(|s| s.drawn != (id, d.id)) {
                let (device, queue) = (&self.device, &self.queue);
                self.subtitle_painter.get_or_insert_with(|| crate::subs::draw::Painter::new(device.clone(), queue.clone(), gpu.format)).draw(&d, &view);
            }
            let part = d.pieces.iter().map(|p| Rect::new(p.x as f64, p.y as f64, p.x as f64 + p.w as f64, p.y as f64 + p.h as f64)).reduce(|a, b| a.union(b));
            self.subtitles[i] = part.map(|part| Subtitles { tex_id, size: d.size, drawn: (id, d.id), part });
        }
    }

    /// the subtitles' textures and pictures
    pub fn subtitles_drawn(&self) -> [Option<(u64, u64)>; 2] {
        self.subtitles.each_ref().map(|s| s.as_ref().map(|s| s.drawn))
    }

    /// a texture is used in this frame too
    pub(super) fn keep(&mut self, p: &super::same::Picture) {
        let used = match p {
            super::same::Picture::Given(key) => self.map.get_mut(key).map(|t| &mut t.1),
            super::same::Picture::Drawn(purpose) => self.offscreen.get_mut(purpose).map(|o| &mut o.used),
        };
        if let Some(used) = used {
            *used = self.frame;
        }
    }

    /// what the last frame used is used in this one too
    pub(super) fn keep_all(&mut self) {
        let frame = self.frame;
        for (_, used, _) in self.map.values_mut().filter(|t| t.1 + 1 == frame) {
            *used = frame;
        }
        for o in self.offscreen.values_mut().filter(|o| o.used + 1 == frame) {
            o.used = frame;
        }
    }

    pub(super) fn has_subtitles(&self, track: usize) -> bool {
        self.subtitles[track].is_some()
    }

    fn drop_kept(&mut self) {
        if let Some(k) = self.kept.take() {
            self.bindings.remove(k.tex_id);
        }
    }

    /// whether the images wait for a new window size to hold: frames have to keep coming
    /// until it has, or they'd never be remade while nothing else moves (paused)
    pub fn resizing(&self) -> bool {
        self.shared.as_ref().is_some_and(|s| s.resize.is_some())
    }

    /// the latest copy of the video frame, uploaded when it changed: its texture, view,
    /// size, and an id that changes with it
    pub fn video(&mut self) -> Option<VideoFrame> {
        let latest = crate::video::copy::LATEST.lock().unwrap();
        let f = latest.as_ref()?;
        let fresh = self.video.as_ref().is_none_or(|v| v.serial != f.serial);
        if fresh {
            if self.video.as_ref().is_none_or(|v| v.size != (f.width, f.height)) {
                if let Some(old) = self.video.take() {
                    self.bindings.remove(old.tex_id);
                }
                let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("mps video copy"),
                    size: wgpu::Extent3d { width: f.width, height: f.height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                let tex_id = TextureId(self.next);
                self.next += 1;
                self.bindings.insert(tex_id, view.clone());
                self.video = Some(VideoTex { tex, view, tex_id, size: (f.width, f.height), serial: 0, target: Stamp::default() });
            }
            let v = self.video.as_mut().unwrap();
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &v.tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                &f.rgba,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(f.width * 4), rows_per_image: Some(f.height) },
                wgpu::Extent3d { width: f.width, height: f.height, depth_or_array_layers: 1 },
            );
            v.serial = f.serial;
            v.target = f.target;
        }
        let v = self.video.as_ref()?;
        Some(VideoFrame { tex: v.tex_id, view: v.view.clone(), size: v.size, id: (1u64 << 61) | v.serial, serial: v.serial, target: v.target.target, frame: v.target.frame, image: None })
    }
}

struct VideoTex {
    tex: wgpu::Texture,
    view: wgpu::TextureView,
    tex_id: TextureId,
    size: (u32, u32),
    serial: u64,
    target: Stamp,
}

/// the video frame the interface draws: its texture (for Vello and for shaders), size, an
/// id for shaders' inputs, its serial, and when mpv meant it to be shown (0: a redraw)
pub struct VideoFrame {
    pub tex: TextureId,
    pub view: wgpu::TextureView,
    pub size: (u32, u32),
    pub id: u64,
    pub serial: u64,
    pub target: i64,
    /// the number of mpv's frame it shows
    pub frame: u64,
    /// the shared image it's in: the images' generation, and which one
    pub image: Option<(u64, usize)>,
}

impl VideoFrame {
    /// where it goes with `at`
    pub fn placed(&self, at: Affine) -> super::blit::Placed<'_> {
        super::blit::Placed { view: &self.view, size: self.size, at: at.transform_rect_bbox(Rect::new(0.0, 0.0, self.size.0 as f64, self.size.1 as f64)) }
    }
}

pub(super) struct Offscreen {
    pub(super) view: wgpu::TextureView,
    pub(super) id: u64,
    pub(super) tex_id: TextureId,
    pub(super) size: (u32, u32),
    pub(super) used: u64,
    /// a backdrop's: the texture, and a view of its largest size
    pub(super) levels: Option<(wgpu::Texture, wgpu::TextureView)>,
}

/// each element's transform and box size (by its Begin's index), for sizing textures
pub(super) fn transforms(items: &[Item], base: Affine, now: Instant) -> Vec<Option<(Affine, f64, f64)>> {
    let mut out = vec![None; items.len()];
    let mut stack = vec![base];
    for (i, it) in items.iter().enumerate() {
        match it {
            Item::Begin { rect, anim: a, origin, scroll, .. } => {
                let parent = *stack.last().unwrap();
                let [x, y, w, h] = a.at(rect, now).map(|v| v as f64);
                let mut t = parent * Affine::translate((x, y));
                let ([sx, sy, ..], rot) = (a.scale.value(now).map(|v| v as f64), a.rotate.value(now) as f64);
                if sx != 1.0 || sy != 1.0 || rot != 0.0 {
                    let (ox, oy) = (w * origin[0] as f64, h * origin[1] as f64);
                    t = t * Affine::translate((ox, oy)) * Affine::rotate(rot.to_radians()) * Affine::scale_non_uniform(sx, sy) * Affine::translate((-ox, -oy));
                }
                out[i] = Some((t, w, h));
                stack.push(scrolled(t, scroll, now));
            }
            Item::End if stack.len() > 1 => {
                stack.pop();
            }
            _ => {}
        }
    }
    out
}

/// where what's in an element goes, as far as it's scrolled now
pub(super) fn scrolled(t: Affine, scroll: &Option<(crate::ui::look::anim::Anim<[f32; 4]>, [f32; 2])>, now: Instant) -> Affine {
    match scroll {
        Some((pos, max)) => {
            let p = crate::ui::scroll_at(pos, *max, now);
            t * Affine::translate((-p[0] as f64, -p[1] as f64))
        }
        None => t,
    }
}

pub(super) fn det_scale(t: &Affine) -> f64 {
    let c = t.as_coeffs();
    (c[0] * c[3] - c[1] * c[2]).abs().sqrt().max(1e-6)
}

/// below this an element isn't drawn, nor anything in it
pub(super) const UNSEEN: f32 = 0.002;

/// the items that are drawn now: what has faded out stays in the list until the interface next
/// changes, and nothing has to be prepared for it
fn seen(items: &[Item], now: Instant) -> Vec<bool> {
    let mut out = vec![true; items.len()];
    let mut i = 0;
    while i < items.len() {
        match &items[i] {
            Item::Begin { end, anim, .. } if anim.opacity.value(now) <= UNSEEN => {
                let to = (*end + 1).clamp(i + 1, items.len());
                out[i..to].fill(false);
                i = to;
            }
            _ => i += 1,
        }
    }
    out
}

/// whether nothing of a display list shows, nor is on its way to, until the list changes (`subtitles`: whether there are any now).
/// When in doubt, something does
pub fn empty(items: &[Item], subtitles: [bool; 2], now: Instant) -> bool {
    let mut i = 0;
    while i < items.len() {
        match &items[i] {
            Item::Begin { end, anim: a, scroll, draw_box, backdrop_blur, .. } => {
                let (moving, goes_on) = a.moving(now);
                if moving || goes_on.is_some() || scroll.as_ref().is_some_and(|(p, _)| !p.done(now)) {
                    return false;
                }
                if a.opacity.value(now) <= UNSEEN {
                    i = end + 1;
                    continue;
                }
                if *draw_box || *backdrop_blur > 0.0 || a.shadow_color.value(now)[3] > 0.0 {
                    return false;
                }
            }
            Item::Subtitles(n) if !subtitles[*n] => {}
            Item::End => {}
            _ => return false,
        }
        i += 1;
    }
    true
}

/// whether a shader that's shown reads where the pointer is
pub fn reads_pointer(lists: &[&[Item]], now: Instant) -> bool {
    let reads = |it: &Item| matches!(it, Item::Shader { program, .. } if program.reads.pointer);
    lists.iter().any(|items| items.iter().any(reads) && items.iter().zip(seen(items, now)).any(|(it, seen)| seen && reads(it)))
}

/// the layers that this frame's shaders read
pub fn wanted_layers(lists: &[&[Item]], now: Instant) -> Vec<String> {
    let mut names: Vec<String> = vec![];
    for items in lists {
        for (it, seen) in items.iter().zip(seen(items, now)) {
            if !seen {
                continue;
            }
            if let Item::Shader { layers, .. } = it {
                for n in layers.iter() {
                    if !names.contains(n) {
                        names.push(n.clone());
                    }
                }
            }
        }
    }
    names
}

/// draws the layers that shaders read into textures, before the frame's own drawing (a
/// shader inside such a layer shows the texture it drew last frame)
#[allow(clippy::too_many_arguments)]
pub fn draw_layers(res: &mut Resources, textures: &mut Textures, gpu: &mut Gpu, frame: &crate::ui::Frame, size: (u32, u32), display_scale: f64, pointer: Option<(f64, f64)>, now: Instant) -> Inputs {
    let mut inputs = Inputs::default();
    let base = Affine::scale(display_scale * frame.scale as f64);
    for name in wanted_layers(&[&frame.items, &frame.below], now) {
        let Some(r) = frame.layers.iter().find(|l| l.name == name) else { continue };
        if r.items.is_empty() {
            // (nothing in it; the video has its own texture: see video_layer)
            continue;
        }
        let list = if r.below { &frame.below } else { &frame.items };
        let mut sc = Canvas::new(size, mixes(list));
        walk(&mut sc, res, textures, &inputs, list, r.items.start, r.items.end, base, None, true, !r.below, display_scale, pointer, now);
        let tex = textures.offscreen(Purpose::Layer(name.clone()), size.0, size.1, gpu.format);
        textures.draw_into(gpu, res, &sc, &tex.0, false);
        inputs.layers.insert(name, (tex.0, tex.1));
    }
    inputs
}

/// before a frame is composed: draws what a display list's shaders and blurs read into
/// textures (filters' content, innermost first, then what's under elements that read their
/// backdrop). `upper`: the list above the video (else the one under it); `size`: the
/// window in device pixels. What moves in a filter's content is drawn only here (the list
/// itself shows the shader's result), so this says whether it does.
#[allow(clippy::too_many_arguments)]
pub fn prepare(
    res: &mut Resources,
    textures: &mut Textures,
    gpu: &mut Gpu,
    inputs: &mut Inputs,
    items: &[Item],
    ui_scale: f32,
    background: Option<Rgba>,
    under: Option<&Under>,
    upper: bool,
    size: (u16, u16),
    display_scale: f64,
    pointer: Option<(f64, f64)>,
    now: Instant,
) -> Drawn {
    let mut drawn = Drawn { animating: false, wake: None };
    let base = Affine::scale(display_scale * ui_scale as f64);
    textures.blur_once(res, gpu, inputs, items, upper, base, now);
    let needs = items.iter().any(|it| matches!(it, Item::Shader { filter: true, .. } | Item::Shader { backdrop: Some(_), .. }) || matches!(it, Item::Begin { backdrop_blur, .. } if *backdrop_blur > 0.0));
    if needs {
        // (only what's drawn: what has faded out or is scrolled out of sight needs nothing)
        let shown = super::backdrop::shown(items, now, false);
        // (a filter inside another has content of its own, which the outer one's drawing reads)
        let within = super::backdrop::shown(items, now, true);
        let ts = transforms(items, base, now);
        for b in (0..items.len().saturating_sub(1)).rev() {
            let (Item::Begin { end, .. }, Item::Shader { filter: true, elem, .. }) = (&items[b], &items[b + 1]) else { continue };
            let Some((t, w, h)) = ts[b].filter(|_| within[b]) else { continue };
            if w <= 0.0 || h <= 0.0 {
                continue;
            }
            let k = det_scale(&t);
            let side = |x: f64| ((x * k).ceil() as u32).clamp(1, crate::ui::draw::shader::MAX_SIDE);
            let (tw, th) = (side(w), side(h));
            let tex = textures.offscreen(Purpose::Content(*elem), tw, th, gpu.format);
            inputs.content.insert(*elem, (tex.0.clone(), tex.1));
            let how = format!("{:?}", (tex.1, b, w, h, textures.corners));
            // (one that shows other shaders is as new as they are)
            let rest = super::same::resting(items, b, *end, &[], now) && !items[b + 2..*end].iter().any(|i| matches!(i, Item::Shader { .. }));
            if rest && textures.is_same(super::same::Of::Content(*elem), &how, upper, b, *end, &[], now) {
                continue;
            }
            inputs.changed.insert(*elem);
            let start = textures.mark();
            let mut sc = Canvas::new((tw, th), mixes(&items[b..*end + 1]));
            let d = walk(&mut sc, res, textures, inputs, items, b, end + 1, Affine::scale_non_uniform(tw as f64 / w, th as f64 / h), Some(b), false, upper, display_scale, pointer, now);
            drawn.animating |= d.animating;
            drawn.wake = drawn.wake.into_iter().chain(d.wake).min();
            textures.step(gpu, res, None, Step::Canvas { canvas: Box::new(sc), target: tex.0, over: false });
            if rest {
                textures.seal(super::same::Of::Content(*elem), how, start);
            }
        }
        super::backdrop::backdrops(res, textures, gpu, inputs, items, &shown, &ts, background, under, upper, size, base, display_scale, pointer, now);
    }
    drawn
}

/// whether a list mixes with what's under it (`blend`): then that has to be in the same scene, and can't be drawn before
pub fn mixes(items: &[Item]) -> bool {
    items.iter().any(|it| matches!(it, Item::Begin { blend: Some(_), .. }))
}

/// draws a display list into the frame's scene (after `prepare`)
#[allow(clippy::too_many_arguments)]
pub fn compose(scene: &mut Canvas, res: &mut Resources, textures: &mut Textures, inputs: &Inputs, items: &[Item], ui_scale: f32, upper: bool, display_scale: f64, pointer: Option<(f64, f64)>, now: Instant) -> Drawn {
    let base = Affine::scale(display_scale * ui_scale as f64);
    walk(scene, res, textures, inputs, items, 0, items.len(), base, None, false, upper, display_scale, pointer, now)
}

/// fills the canvas with a colour (what's under everything)
pub fn fill(scene: &mut Canvas, textures: &mut Textures, c: Rgba) {
    let (w, h) = scene.size();
    scene.fill(textures, Affine::IDENTITY, Rect::new(0.0, 0.0, w, h), [0.0; 4], &Fill::Color(c));
}

/// draws `part` of the video frame, or of the subtitles for it (a texture of `size`), where it goes in the window (`at`,
/// from video::place)
pub fn video(scene: &mut Canvas, tex: TextureId, part: Rect, size: (u32, u32), at: Affine) {
    let part = part.intersect(Rect::new(0.0, 0.0, size.0 as f64, size.1 as f64));
    scene.picture(at, part, [0.0; 4], tex, (0.0, 0.0), (1.0, 1.0), false, 1.0);
}

/// the video layer for shaders that read it: the frame itself when it's the window's size,
/// else drawn into a texture that is (they read it by the window's 0 to 1). With it, an id
/// that changes whenever the picture does.
// (the drawing state, as the other drawing functions here)
#[allow(clippy::too_many_arguments)]
pub fn video_layer(textures: &mut Textures, gpu: &mut Gpu, frame: &crate::ui::Frame, v: &VideoFrame, size: (u32, u32), at: Affine, now: Instant) -> (wgpu::TextureView, u64) {
    if v.size == size || !wanted_layers(&[&frame.items, &frame.below], now).iter().any(|n| n == "video") {
        return (v.view.clone(), v.id);
    }
    let tex = textures.offscreen(Purpose::Layer("video".into()), size.0, size.1, gpu.format);
    textures.blits(gpu.format).draw(&tex.0, size, Some([0.0; 4]), Some(v.placed(at)), [0, 0, size.0, size.1]);
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (v.id, size).hash(&mut h);
    (tex.0, (1u64 << 59) | (h.finish() >> 8))
}

/// draws `items[from..to]` under `base`. `content_of`: the Begin of a filter whose own
/// drawing this is (drawn without its transform and effects, which apply to the shader's
/// result). `peek`: shaders show what they drew last instead of running.
#[allow(clippy::too_many_arguments)]
pub(super) fn walk(
    scene: &mut Canvas,
    res: &mut Resources,
    textures: &mut Textures,
    inputs: &Inputs,
    items: &[Item],
    from: usize,
    to: usize,
    base: Affine,
    content_of: Option<usize>,
    peek: bool,
    upper: bool,
    display_scale: f64,
    pointer: Option<(f64, f64)>,
    now: Instant,
) -> Drawn {
    walk_part(scene, res, textures, inputs, items, from, to, Part::default(), base, content_of, peek, upper, display_scale, pointer, now)
}

/// what of a list a backdrop is drawn from (see `prepare`): elements left out, and where drawing
/// starts (what's before is in the picture it's drawn over: only the elements round it are entered)
#[derive(Default, Clone, Copy)]
pub(super) struct Part<'a> {
    /// (Begin, End) of each element left out, in order
    pub(super) skip: &'a [(usize, usize)],
    pub(super) draw_from: usize,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn walk_part(
    scene: &mut Canvas,
    res: &mut Resources,
    textures: &mut Textures,
    inputs: &Inputs,
    items: &[Item],
    from: usize,
    to: usize,
    part: Part,
    base: Affine,
    content_of: Option<usize>,
    peek: bool,
    upper: bool,
    display_scale: f64,
    pointer: Option<(f64, f64)>,
    now: Instant,
) -> Drawn {
    let mut stack: Vec<Level> = vec![Level { t: base, inner: base, view: None, open: 0, still: true, color: [1.0; 4], underline: 0.0, fill: [0.0; 4], gradient: None, radius: [0.0; 4], alpha: 1.0 }];
    let mut animating = false;
    let mut wake: Option<Instant> = None;
    let mut i = from;
    let mut skips = part.skip.iter().peekable();
    while i < to {
        while skips.next_if(|r| r.0 < i).is_some() {}
        if let Some(&&(_, end)) = skips.peek().filter(|r| r.0 == i) {
            i = end + 1;
            continue;
        }
        // (before draw_from: only the elements that hold what's drawn are entered, to set up
        // their transforms and clips)
        let quiet = i < part.draw_from;
        if quiet {
            match &items[i] {
                Item::Begin { end, .. } if *end >= part.draw_from => {}
                Item::Begin { end, .. } => {
                    i = end + 1;
                    continue;
                }
                _ => {
                    i += 1;
                    continue;
                }
            }
        }
        match &items[i] {
            Item::Begin { end, rect, reach, anim: a, border, clip, scroll, draw_box, gradient: grad, origin, blend, fade, backdrop_blur } => {
                // (scrolled out of sight: nothing of it to draw)
                if let (Some(v), Some(r)) = (stack.last().unwrap().view, reach) {
                    if content_of != Some(i) && (r[0] > v[2] || r[1] > v[3] || r[2] < v[0] || r[3] < v[1]) {
                        i = end + 1;
                        continue;
                    }
                }
                let (moving, goes_on) = a.moving(now);
                wake = wake.into_iter().chain(goes_on).min();
                // (what glides rests in between, as a loop does)
                let (scrolls, rests) = scroll.as_ref().filter(|(p, _)| !p.done(now)).map_or((false, None), |(p, _)| (p.paused(now).is_none(), p.paused(now)));
                wake = wake.into_iter().chain(rests).min();
                animating |= moving || scrolls;
                // (a filter's own drawing, into its content texture: no transform or effects)
                let neutral = content_of == Some(i);
                let filter = !neutral && matches!(items.get(i + 1), Some(Item::Shader { filter: true, .. }));
                let opacity = if neutral { 1.0 } else { a.opacity.value(now) };
                if opacity <= UNSEEN {
                    i = end + 1;
                    continue;
                }
                let parent = stack.last().unwrap();
                let parent_view = parent.view;
                let at = a.at(rect, now);
                let [x, y, w, h] = at.map(|v| v as f64);
                let [sx, sy, ..] = a.scale.value(now).map(|v| v as f64);
                let rot = a.rotate.value(now) as f64;
                let mut t = if neutral { parent.inner } else { parent.inner * Affine::translate((x, y)) };
                if !neutral && (sx != 1.0 || sy != 1.0 || rot != 0.0) {
                    let (ox, oy) = (w * origin[0] as f64, h * origin[1] as f64);
                    t = t * Affine::translate((ox, oy)) * Affine::rotate(rot.to_radians()) * Affine::scale_non_uniform(sx, sy) * Affine::translate((-ox, -oy));
                }
                // (one thing alone takes no layer to be see-through)
                let mut alpha = parent.alpha;
                let mut group = opacity < 0.999;
                if group {
                    let kept = |i: usize| textures.kept(upper, i);
                    let begun = fewer::boxes(*draw_box, grad.is_some(), a, *border, now) + kept(i).unwrap_or(0);
                    if blend.is_none() && *backdrop_blur <= 0.0 && (!filters(&items[i], now) || kept(i).is_some()) && fewer::alone(items, i + 1, *end, begun, &kept, now) {
                        alpha *= opacity;
                        group = false;
                    }
                }
                let color = faint(a.color.value(now), alpha);
                let fill = faint(a.fill.value(now), alpha);
                let parent_alpha = parent.alpha;
                let still = parent.still && (neutral || a.scale.done(now) && a.rotate.done(now));
                // (as far as it reaches, for what's drawn by itself)
                let bounds = reach.filter(|_| !neutral).map(|r| parent.inner.transform_rect_bbox(Rect::new(r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64)));
                // (what's round all the way stays so, however round corners are in the interface)
                let (half, round) = (w.min(h) / 2.0, textures.corners as f64);
                let radius = a.radius.value(now).map(|r| if r as f64 >= half - 0.5 { half } else { (r as f64 * round).clamp(0.0, half) });
                let whole = Rect::new(0.0, 0.0, w, h);
                let mut open = 0;

                // the shadow, under everything the element draws (and outside its opacity layer,
                // so it fades with the element by its colour)
                let sh = a.shadow.value(now);
                let mut shc = a.shadow_color.value(now);
                shc[3] *= opacity * parent_alpha;
                if shc[3] > 0.0 && !neutral && !quiet {
                    let spread = sh[3] as f64;
                    let r = Rect::new(sh[0] as f64 - spread, sh[1] as f64 - spread, w + sh[0] as f64 + spread, h + sh[1] as f64 + spread);
                    scene.shadow(t, r, (radius.into_iter().fold(0.0, f64::max) + spread).max(0.0) as f32, sh[2] / 2.0, shc);
                }

                if group {
                    scene.group(opacity, bounds);
                    open += 1;
                }
                if let Some(b) = blend.as_ref().filter(|_| !neutral) {
                    scene.blend(mix(*b));
                    open += 1;
                }
                // a shadow shaped like the content, then blur (per axis): filter layers
                let dg = a.drop.value(now);
                let dc = a.drop_color.value(now);
                if let Some(s) = textures.shadows.get(&(upper, i)).copied().filter(|_| !neutral) {
                    if !quiet {
                        let scale = (s.at.width() / s.size.0 as f64, s.at.height() / s.size.1 as f64);
                        scene.picture(t, s.at, [0.0; 4], s.tex, (s.at.x0, s.at.y0), scale, false, alpha);
                    }
                } else if dc[3] > 0.0 && !neutral {
                    open += scene.filter(t, Filter::from_primitive(FilterPrimitive::DropShadow {
                        dx: dg[0],
                        dy: dg[1],
                        std_deviation: dg[2] / 2.0,
                        color: paint(dc),
                        edge_mode: EdgeMode::None,
                    }), bounds);
                }
                let b = a.blur.value(now);
                if let Some(b) = textures.blurred.get(&(upper, i)).copied().filter(|_| !neutral) {
                    if !quiet {
                        let scale = (b.at.width() / b.size.0 as f64, b.at.height() / b.size.1 as f64);
                        scene.picture(t, b.at, [0.0; 4], b.tex, (b.at.x0, b.at.y0), scale, false, alpha);
                    }
                    for _ in 0..open {
                        scene.pop();
                    }
                    i = end + 1;
                    continue;
                }
                if (b[0] > 0.01 || b[1] > 0.01) && !neutral {
                    open += scene.filter(t, Filter::from_primitive(FilterPrimitive::GaussianBlur {
                        std_deviation_x: b[0] / 2.0,
                        std_deviation_y: b[1] / 2.0,
                        edge_mode: EdgeMode::None,
                    }), bounds);
                }
                // (a box that scrolls fades only where there's more to see)
                let mut fade = *fade;
                if let Some((pos, max)) = scroll {
                    let p = crate::ui::scroll_at(pos, *max, now);
                    for (edge, hidden) in [p[1], max[0] - p[0], max[1] - p[1], p[0]].into_iter().enumerate() {
                        fade[edge] = fade[edge].min(hidden.max(0.0));
                    }
                }
                let fading = !neutral && fade.iter().any(|f| *f > 0.0);
                // (one that cuts off what's in it fades only that, not its own fill: below)
                if fading && !*clip {
                    scene.clip(t, whole, [0.0; 4], fade, true);
                    open += 1;
                    // (what lies over other things in it fades with them as one; one thing alone, or letters, by itself)
                    let begun = fewer::boxes(*draw_box, grad.is_some(), a, *border, now) + (*backdrop_blur > 0.0) as usize * 2 + textures.kept(upper, i).unwrap_or(0);
                    let kept = |i: usize| textures.kept(upper, i);
                    if !(begun == 0 && fewer::letters(items, i + 1, *end, now)) && !fewer::alone(items, i + 1, *end, begun, &kept, now) {
                        scene.group(1.0, Some(t.transform_rect_bbox(whole)));
                        open += 1;
                    }
                }
                // our own frosted glass: what's under the box (drawn into a texture before
                // this pass), blurred and clipped to the box, under the box's own fill
                if *backdrop_blur > 0.0 && !neutral && !quiet {
                    if let Some((under, grown)) = inputs.blur.get(&(upper, i)) {
                        let sigma = *backdrop_blur as f64 * det_scale(&t) / 2.0;
                        let bounds = t.transform_rect_bbox(whole);
                        scene.clip(t, whole, radius, [0.0; 4], true);
                        let blur = FilterPrimitive::GaussianBlur { std_deviation_x: sigma as f32, std_deviation_y: sigma as f32, edge_mode: EdgeMode::None };
                        // (beyond the box by three deviations, so its edges blur with what's round them)
                        let far = bounds.inflate(sigma * 3.0, sigma * 3.0);
                        let n = scene.filter(Affine::IDENTITY, Filter::from_primitive(blur), Some(far));
                        let at = textures.grow.inverse() * *grown;
                        scene.picture(at, at.inverse().transform_rect_bbox(far), [0.0; 4], *under, (0.0, 0.0), (1.0, 1.0), false, 1.0);
                        for _ in 0..n + 1 {
                            scene.pop();
                        }
                    }
                }
                let mut view = if neutral || sx != 1.0 || sy != 1.0 || rot != 0.0 {
                    None
                } else {
                    parent_view.map(|v| [v[0] - at[0], v[1] - at[1], v[2] - at[0], v[3] - at[1]])
                };
                if let Some((pos, max)) = scroll {
                    let p = crate::ui::scroll_at(pos, *max, now);
                    view = Some([p[0], p[1], p[0] + at[2], p[1] + at[3]]);
                }
                let level = Level { t, inner: scrolled(t, scroll, now), view, open: 0, still, color, underline: a.underline.value(now), fill, gradient: grad.clone(), radius, alpha };
                if *draw_box && !filter && !quiet {
                    if grad.is_some() || fill[3] > 0.0 {
                        scene.fill(textures, t, whole, radius, &level.filled(w, h, now));
                    }
                    let bc = faint(a.border_color.value(now), alpha);
                    if *border > 0.0 && bc[3] > 0.0 {
                        scene.border(t, whole, radius, *border as f64, bc);
                    }
                }
                if *clip && fading {
                    scene.clip(t, whole, radius, fade, true);
                    open += 1;
                    let kept = |i: usize| textures.kept(upper, i);
                    if !fewer::letters(items, i + 1, *end, now) && !fewer::alone(items, i + 1, *end, 0, &kept, now) {
                        scene.group(1.0, Some(t.transform_rect_bbox(whole)));
                        open += 1;
                    }
                } else if *clip {
                    let filters = (i + 1..*end).any(|n| filters(&items[n], now) && textures.kept(upper, n).is_none());
                    scene.clip(t, whole, radius, [0.0; 4], filters);
                    open += 1;
                }
                stack.push(Level { open, ..level });
                if filter {
                    // the element shows only as its shader's result (its drawing is in
                    // `content`): then on to its End
                    // (entered quietly, it's in the picture already)
                    if !quiet {
                        let lv = stack.last().unwrap();
                        animating |= draw_shader(scene, textures, inputs, lv, items, (upper, i + 1), display_scale, pointer, now, peek);
                    }
                    i = *end;
                    continue;
                }
            }
            Item::Text { x, y, laid, colors, span_opacity, outline, echo } => {
                let lv = stack.last().unwrap();
                let outline = outline.as_ref().map(|(w, c)| (*w, faint(c.at(now), lv.alpha)));
                let own = |span: usize| colors.get(span).and_then(|c| c.as_ref()).map_or(lv.color, |c| faint(c.at(now), lv.alpha));
                // (lines under or through it, below the letters)
                for l in &laid.lines {
                    // (as far as the text's own line goes; one of a piece is whole)
                    let width = l.line.map_or(l.width, |[from, to]| l.width.min(from + (to - from) * lv.underline - l.x));
                    if width <= 0.0 {
                        continue;
                    }
                    let mut c = own(l.span);
                    c[3] *= span_opacity.get(l.span).copied().unwrap_or(1.0);
                    let t = lv.t * Affine::translate((*x as f64, *y as f64));
                    let r = Rect::new(l.x as f64, l.y as f64, (l.x + width) as f64, (l.y + l.thick) as f64);
                    if let Some((ow, oc)) = outline.as_ref().filter(|o| o.0 > 0.0 && o.1[3] > 0.0) {
                        scene.fill(textures, t, r.inflate(*ow as f64, *ow as f64), [0.0; 4], &Fill::Color(*oc));
                    }
                    scene.fill(textures, t, r, [0.0; 4], &Fill::Color(c));
                }
                for (rx, base, run) in &laid.runs {
                    let mut c = own(run.span);
                    c[3] *= span_opacity.get(run.span).copied().unwrap_or(1.0);
                    if c[3] <= 0.0 {
                        continue;
                    }
                    let t = lv.t * Affine::translate(((*x + *rx) as f64, (*y + *base) as f64));
                    if let Some((ow, oc)) = &outline {
                        if *ow > 0.0 && oc[3] > 0.0 {
                            // (round-joined strokes under the fill: an outline around each glyph)
                            scene.letters(textures, res, run, t, *oc, Some(*ow as f64 * 2.0), lv.still);
                        }
                    }
                    if let Some((e, under)) = echo.and_then(|e| Some((e, e.under(c)?))) {
                        scene.echo(textures, res, run, t, under, (e.x as f64, e.y as f64), c[3] < 0.999, lv.still);
                    }
                    glyphs(scene, res, textures, run, t, c, lv.still);
                }
            }
            Item::Icon { x, y, drawn } => {
                let lv = stack.last().unwrap();
                let run = &drawn.0;
                scene.letters(textures, res, run, lv.t * Affine::translate((*x as f64, *y as f64)), lv.color, None, lv.still);
            }
            Item::Input { content, laid, tall, shift, ink, marked, composed, caret, since, echo } => {
                let lv = stack.last().unwrap();
                let ink_of = |i: &crate::ui::Ink| match i {
                    crate::ui::Ink::Own(c) => c.at(now),
                    crate::ui::Ink::Text(o) => [lv.color[0], lv.color[1], lv.color[2], lv.color[3] * o],
                };
                let [x, y, w, h] = content.map(|v| v as f64);
                // (letters may hang out above and below, and a little past the ends)
                let over = (tall[1] - tall[0]) as f64;
                scene.clip(lv.t, Rect::new(x - 1.0, y - over, x + w + 1.0, y + h + over), [0.0; 4], [0.0; 4], false);
                let t = lv.t * Affine::translate((x - *shift as f64, y));
                let bar = |scene: &mut Canvas, textures: &mut Textures, from: f64, to: f64, top: f64, bottom: f64, c: crate::ui::Rgba| {
                    scene.fill(textures, t, Rect::new(from, top, to, bottom), [0.0; 4], &Fill::Color(c));
                };
                let (top, bottom) = (tall[0] as f64, tall[1] as f64);
                for (y, a, b) in &marked.0 {
                    bar(scene, textures, a.min(*b) as f64, a.max(*b) as f64, *y as f64 + top, *y as f64 + bottom, ink_of(&marked.1));
                }
                let c = ink_of(ink);
                for (rx, base, run) in &laid.runs {
                    if let Some((e, under)) = echo.and_then(|e| Some((e, e.under(c)?))) {
                        scene.echo(textures, res, run, t * Affine::translate((*rx as f64, *base as f64)), under, (e.x as f64, e.y as f64), c[3] < 0.999, lv.still);
                    }
                    glyphs(scene, res, textures, run, t * Affine::translate((*rx as f64, *base as f64)), c, lv.still);
                }
                for (y, a, b) in composed {
                    bar(scene, textures, a.min(*b) as f64, a.max(*b) as f64, *y as f64 + bottom - 1.0, *y as f64 + bottom, lv.color);
                }
                if let Some((y, at, c)) = caret {
                    let (on, change) = blink(*since, now);
                    if on {
                        bar(scene, textures, *at as f64, (*at + crate::ui::input::edit::CARET) as f64, *y as f64 + top, *y as f64 + bottom, ink_of(c));
                    }
                    wake = wake.into_iter().chain(change).min();
                }
                scene.pop();
            }
            Item::Image { content, pixels, fit, align, sprite } if *sprite != Sprite::default() || matches!(fit, Fit::Tile | Fit::Whole) => {
                let lv = stack.last().unwrap();
                draw_sprite(scene, textures, lv, *content, pixels, *fit, *align, sprite, false);
            }
            Item::Image { content, pixels, fit, align, .. } => {
                let lv = stack.last().unwrap();
                let (cx, cy, cw, ch) = (content[0] as f64, content[1] as f64, content[2] as f64, content[3] as f64);
                let (iw, ih) = (pixels.width as f64, pixels.height as f64);
                if iw <= 0.0 || ih <= 0.0 || cw <= 0.0 || ch <= 0.0 {
                    i += 1;
                    continue;
                }
                let (sx, sy) = match fit {
                    Fit::Fill => (cw / iw, ch / ih),
                    Fit::Cover => {
                        let k = (cw / iw).max(ch / ih);
                        (k, k)
                    }
                    Fit::Contain => {
                        let k = (cw / iw).min(ch / ih);
                        (k, k)
                    }
                    Fit::ScaleDown => {
                        let k = (cw / iw).min(ch / ih).min(1.0);
                        (k, k)
                    }
                    Fit::None | Fit::Tile | Fit::Whole => (1.0, 1.0),
                };
                let (dw, dh) = (iw * sx, ih * sy);
                let dx = cx + (cw - dw) * align[0] as f64;
                let dy = cy + (ch - dh) * align[1] as f64;
                // the part of the picture inside the content box, with the element's corners
                let area = Rect::new(dx.max(cx), dy.max(cy), (dx + dw).min(cx + cw), (dy + dh).min(cy + ch));
                if area.width() <= 0.0 || area.height() <= 0.0 {
                    i += 1;
                    continue;
                }
                let (tex, (tw, th)) = textures.get(pixels, on_screen(lv.t, sx, sy));
                scene.picture(lv.t, area, lv.radius, tex, (dx, dy), (dw / tw, dh / th), true, lv.alpha);
            }
            Item::Shader { filter: true, .. } => {
                // (a filter is drawn at its element's Begin; here only inside its own content)
            }
            Item::Shader { .. } => {
                let lv = stack.last().unwrap();
                animating |= draw_shader(scene, textures, inputs, lv, items, (upper, i), display_scale, pointer, now, peek);
            }
            Item::Shape { content, view_box, path, morph, stroke } => {
                let lv = stack.last().unwrap();
                let vt = view_transform(*content, *view_box);
                // a morph: the path partway between the two, or, when their commands differ,
                // the old one fading out under the new one fading in
                let mut drawn: Vec<(BezPath, f32)> = vec![];
                match morph {
                    Some((from, progress)) if !progress.done(now) => {
                        animating = true;
                        let p = progress.value(now).clamp(0.0, 1.0) as f64;
                        match lerp_path(from, path, p) {
                            Some(m) => drawn.push((m, 1.0)),
                            None => {
                                drawn.push(((**from).clone(), (1.0 - p) as f32));
                                drawn.push(((**path).clone(), p as f32));
                            }
                        }
                    }
                    _ => drawn.push(((**path).clone(), 1.0)),
                }
                for (p, alpha) in drawn {
                    if alpha <= 0.002 {
                        continue;
                    }
                    // (drawn in the view box's own units, so strokes scale with the shape, as in SVG)
                    let t = lv.t * vt;
                    if lv.gradient.is_some() || lv.fill[3] > 0.0 {
                        let fill = match lv.filled(content[2] as f64, content[3] as f64, now) {
                            Fill::Color(c) => Fill::Color(faint(c, alpha)),
                            f => f,
                        };
                        // (a gradient runs across the content box)
                        let at = vt.inverse() * Affine::translate((content[0] as f64, content[1] as f64));
                        scene.shape(textures, t, &p, &fill, at, None, lv.still);
                    }
                    if let Some(s) = stroke {
                        stroke_path(scene, textures, t, s, &p, lv.alpha * alpha, lv.still, now);
                    }
                }
            }
            Item::Subtitles(i) => {
                if let Some(s) = &textures.subtitles[*i] {
                    // (drawn for another window size: placed as the video is)
                    let (w, h) = scene.size();
                    let window = textures.grow * Point::new(w, h);
                    let at = crate::video::place::transform(s.size, (window.x.round() as u32, window.y.round() as u32));
                    video(scene, s.tex_id, s.part.inflate(1.0, 1.0), s.size, textures.grow.inverse() * at);
                }
            }
            Item::End => {
                if let Some(lv) = stack.pop() {
                    lv.close(scene);
                }
            }
        }
        i += 1;
    }
    // (stopped partway through, for a backdrop: close what's still open)
    while stack.len() > 1 {
        let lv = stack.pop().unwrap();
        lv.close(scene);
    }
    Drawn { animating, wake }
}

/// which sizes of a picture its texture has: only its own; those for shaders, which blur with them; those for showing it small
#[derive(Clone, Copy, PartialEq)]
enum Sizes {
    One,
    Soft,
    Sharp,
}

/// a picture of which only a part is drawn, whose edges stay as they are, that's there over and over, or whose pixels stay
/// squares. `done`: it's been given its colours
#[allow(clippy::too_many_arguments)]
fn draw_sprite(scene: &mut Canvas, textures: &mut Textures, lv: &Level, content: [f32; 4], pixels: &Arc<Pixels>, fit: Fit, align: [f32; 2], sprite: &Sprite, done: bool) {
    // (pixels that stay squares begin and end on the screen's own, or the pieces a picture is cut in would show their seams)
    let snap = |v: f64, axis: usize| if sprite.smooth { v } else { on_pixel(lv.t, v, axis) };
    let [cx, cy, cw, ch] = content.map(f64::from);
    let (cx, cy, cw, ch) = { let (x, y) = (snap(cx, 0), snap(cy, 1)); (x, y, snap(cx + cw, 0) - x, snap(cy + ch, 1) - y) };
    let [px, py, pw, ph] = sprite.of(pixels).map(f64::from);
    if cw <= 0.0 || ch <= 0.0 || pw <= 0.0 || ph <= 0.0 {
        return;
    }
    if sprite.tint && scene.is_vello() {
        let own = Arc::new(sprite.tinted(pixels, [lv.color[0], lv.color[1], lv.color[2]]));
        return draw_sprite(scene, textures, lv, content, &own, fit, align, &Sprite { part: None, tint: false, ..*sprite }, true);
    }
    // (its colour says how see-through it is too)
    let (tint, alpha) = if sprite.tint { ([lv.color[0], lv.color[1], lv.color[2]], lv.color[3]) } else { ([1.0; 3], if done { lv.color[3] } else { lv.alpha }) };
    let zoom = sprite.zoom as f64;
    // one part, over all of `area`, its top left at `at`
    let mut put = |area: Rect, radii: [f64; 4], part: [f64; 4], at: (f64, f64), scale: (f64, f64), again: bool, alpha: f32| {
        let k = on_screen(lv.t, scale.0, scale.1);
        let (tex, (tw, th)) = textures.get(pixels, k);
        let (x, y) = (tw / pixels.width as f64, th / pixels.height as f64);
        let part = if x == 1.0 && y == 1.0 { part } else { [(part[0] * x).floor(), (part[1] * y).floor(), (part[2] * x).round().max(1.0), (part[3] * y).round().max(1.0)] };
        scene.sprite(lv.t, area, radii, tex, part, at, (scale.0 / x, scale.1 / y), again, sprite.smooth || k.0.min(k.1) < 0.99, tint, alpha);
    };
    if sprite.slice != [0.0; 4] {
        let [top, right, bottom, left] = sprite.slice.map(f64::from);
        // (along one side: where the three pieces begin in the picture and in the box. In a box too small for both edges they shrink)
        let along = |from: f64, size: f64, a: f64, b: f64, to: f64, room: f64, axis: usize| {
            let (a, b) = (a.min(size), b.min((size - a).max(0.0)));
            let k = zoom * (room / ((a + b) * zoom).max(1e-9)).min(1.0);
            // (the middle one is stretched, or there again and again)
            let (begin, end) = (snap(to + a * k, axis), snap(to + room - b * k, axis));
            let (inner, over) = ((size - a - b).max(0.0), end - begin);
            let edge = |of: f64, long: f64| if of > 0.0 { long / of } else { k };
            [(from, a, to, begin - to, edge(a, begin - to)), (from + a, inner, begin, over, if fit == Fit::Tile { zoom } else { over / inner.max(1e-9) }), (from + size - b, b, end, to + room - end, edge(b, to + room - end))]
        };
        for (sy, sh, dy, dh, ky) in along(py, ph, top, bottom, cy, ch, 1) {
            for (sx, sw, dx, dw, kx) in along(px, pw, left, right, cx, cw, 0) {
                if sw <= 0.0 || sh <= 0.0 || dw <= 1e-6 || dh <= 1e-6 {
                    continue;
                }
                put(Rect::new(dx, dy, dx + dw, dy + dh), [0.0; 4], [sx, sy, sw, sh], (dx, dy), (kx, ky), fit == Fit::Tile, alpha);
            }
        }
        return;
    }
    let whole = Rect::new(cx, cy, cx + cw, cy + ch);
    if fit == Fit::Tile {
        return put(whole, lv.radius, [px, py, pw, ph], (cx, cy), (zoom, zoom), true, alpha);
    }
    let (sx, sy) = match fit {
        Fit::Fill => (cw / pw, ch / ph),
        Fit::Cover => { let k = (cw / pw).max(ch / ph); (k, k) }
        Fit::Contain => { let k = (cw / pw).min(ch / ph); (k, k) }
        Fit::ScaleDown => { let k = (cw / pw).min(ch / ph).min(zoom); (k, k) }
        Fit::Whole => {
            let k = (cw / pw).min(ch / ph);
            let px = on_screen(lv.t, 1.0, 1.0).0.max(1e-6);
            // (to quarters of the screen's pixels: its own are still all the same)
            let near = |v: f64| (4.0 * v).round() / 4.0;
            let k = if sprite.smooth { k } else { near(k * px).max(near(zoom * px)).max(1.0) / px };
            (k, k)
        }
        _ => (zoom, zoom),
    };
    let (dw, dh) = (pw * sx, ph * sy);
    let (mut dx, mut dy) = (cx + (cw - dw) * align[0] as f64, cy + (ch - dh) * align[1] as f64);
    let all = |dx: f64, dy: f64| Rect::new(dx, dy, dx + dw, dy + dh);
    if fit == Fit::Whole {
        if let Some([x, y]) = sprite.middle {
            (dx, dy) = (cx + cw / 2.0 - x as f64 * sx, cy + ch / 2.0 - y as f64 * sy);
        }
        // (on whole pixels, where it isn't turned)
        let [a, b, c, d, e, f] = lv.t.as_coeffs();
        if b == 0.0 && c == 0.0 && a > 0.0 && d > 0.0 {
            (dx, dy) = (((dx * a + e).round() - e) / a, ((dy * d + f).round() - f) / d);
        }
        // (an icon's colour says how see-through it is)
        return put(all(dx, dy), [0.0; 4], [px, py, pw, ph], (dx, dy), (sx, sy), false, lv.color[3]);
    }
    put(all(dx, dy).intersect(whole), lv.radius, [px, py, pw, ph], (dx, dy), (sx, sy), false, alpha);
}

/// the place nearest to `v`, along x (0) or y (1), that's between two of the screen's pixels under `t`; `v` where it's turned
fn on_pixel(t: Affine, v: f64, axis: usize) -> f64 {
    let c = t.as_coeffs();
    let (k, by) = (c[axis * 3], c[4 + axis]);
    if c[1] != 0.0 || c[2] != 0.0 || k <= 0.0 { v } else { ((v * k + by).round() - by) / k }
}

/// how many pixels each of a picture's takes up, across and down, drawn `x` and `y` times its size under `t`
fn on_screen(t: Affine, x: f64, y: f64) -> (f64, f64) {
    let c = t.as_coeffs();
    (c[0].hypot(c[1]) * x, c[2].hypot(c[3]) * y)
}

/// how often a picture is halved to be drawn at `k` times its size: it's never drawn larger than that is
fn smaller(p: &Pixels, k: (f64, f64)) -> u32 {
    let k = k.0.max(k.1);
    if !k.is_finite() || k <= 0.0 {
        return 0;
    }
    // (a hair over, as half the size is to be exactly that)
    ((1.0 / k).log2() + 1e-6).floor().clamp(0.0, p.width.max(p.height).max(1).ilog2() as f64) as u32
}

/// draws a run's glyphs; those that are pictures (emoji) in their own colours, with the text's opacity
fn glyphs(scene: &mut Canvas, res: &mut Resources, textures: &mut Textures, run: &crate::ui::text::Run, t: Affine, c: Rgba, still: bool) {
    scene.letters(textures, res, run, t, c, None, still);
    for (_, p, [x, y, w, h]) in &run.pictures {
        let (x, y, w, h) = (*x as f64, *y as f64, *w as f64, *h as f64);
        let (tex, (tw, th)) = textures.get(p, on_screen(t, w / p.width as f64, h / p.height as f64));
        scene.picture(t, Rect::new(x, y, x + w, y + h), [0.0; 4], tex, (x, y), (w / tw, h / th), true, c[3]);
    }
}

/// whether a blinking caret shows, and when that changes. It stays on once nothing has
/// happened for a while (as GTK's does), so an idle window isn't drawn for it.
fn blink(since: Instant, now: Instant) -> (bool, Option<Instant>) {
    const HALF: Duration = Duration::from_millis(530);
    let n = (now.saturating_duration_since(since).as_secs_f64() / HALF.as_secs_f64()) as u32;
    (n.is_multiple_of(2) || n >= 20, (n < 20).then(|| since + HALF * (n + 1)))
}

/// runs a shader item (or, peeking, takes what it drew last) and draws its result in its
/// element's box; true while it animates. `at`: in the upper list or not, and which item
#[allow(clippy::too_many_arguments)]
fn draw_shader(scene: &mut Canvas, textures: &mut Textures, inputs: &Inputs, lv: &Level, items: &[Item], at: (bool, usize), display_scale: f64, pointer: Option<(f64, f64)>, now: Instant, peek: bool) -> bool {
    let item = &items[at.1];
    let Item::Shader { elem, content, from, running, .. } = item else { return false };
    let [cx, cy, cw, ch] = content.map(|v| v as f64);
    if cw <= 0.0 || ch <= 0.0 {
        return false;
    }
    let spot = Spot { upper: at.0, item: at.1, t: lv.t, radius: lv.radius, size: scene.size(), grow: textures.grow };
    let tex = if peek {
        textures.shaders.peek(*elem as u64)
    } else {
        let tex = run_shader(textures, inputs, item, &spot, display_scale, pointer, now);
        textures.steps.push(std::rc::Rc::new(Step::Shader(spot, tex)));
        tex
    };
    if let Some((tex, (tw, th))) = tex.zip(textures.shaders.size(*elem as u64)) {
        scene.picture(lv.t, Rect::new(cx, cy, cx + cw, cy + ch), lv.radius, tex, (cx, cy), (cw / tw as f64, ch / th as f64), false, 1.0);
    }
    let moving = from.as_ref().is_some_and(|(_, prog)| !prog.done(now));
    (*running || moving) && !peek
}

/// the size a shader is drawn at: as it's shown, with the element's own scale
fn shader_size(spot: &Spot, cw: f64, ch: f64) -> (u32, u32) {
    let k = det_scale(&(spot.grow * spot.t));
    // (the same wherever it's drawn, so what's worked out in another way mustn't come to a pixel more)
    let side = |x: f64| ((x * k - 1e-3).ceil() as u32).clamp(1, crate::ui::draw::shader::MAX_SIDE);
    (side(cw), side(ch))
}

/// runs a shader item, once a frame: its texture
pub(super) fn run_shader(textures: &mut Textures, inputs: &Inputs, item: &Item, spot: &Spot, display_scale: f64, pointer: Option<(f64, f64)>, now: Instant) -> Option<TextureId> {
    let Item::Shader { elem, content, program, params, from, inputs: pictures, clock, budget, backdrop, filter, layers, .. } = item else { return None };
    let [cx, cy, cw, ch] = content.map(|v| v as f64);
    let full = spot.grow * spot.t;
    let ptr = match pointer {
        Some((x, y)) if program.reads.pointer => {
            let p = full.inverse() * Point::new(x * display_scale, y * display_scale);
            [(p.x - cx) as f32, (p.y - cy) as f32]
        }
        _ => [-1.0e6, -1.0e6],
    };
    let reads = &program.reads;
    let time = clock.0 + clock.1.map(|t| now.saturating_duration_since(t).as_secs_f64()).unwrap_or(0.0);
    let words = match from {
        Some((a, prog)) if !prog.done(now) => program.lerp(a, params, prog.value(now).clamp(0.0, 1.0)),
        _ => params.to_vec(),
    };
    let pics: [Option<(wgpu::TextureView, u64)>; crate::ui::draw::shader::INPUTS] = std::array::from_fn(|n| pictures[n].as_ref().map(|p| (textures.texture(p, Sizes::Soft).1, p.id)));
    let mut extra: [Option<(wgpu::TextureView, u64)>; crate::ui::draw::shader::EXTRA] = Default::default();
    for (n, name) in layers.iter().enumerate().take(crate::ui::draw::shader::LAYERS) {
        extra[n] = inputs.layers.get(name).cloned();
    }
    let mut soft = 0.0;
    if let Some(b) = backdrop {
        extra[crate::ui::draw::shader::LAYERS] = inputs.backdrop.get(elem).cloned();
        extra[crate::ui::draw::shader::LAYERS + 2] = inputs.soft.get(elem).cloned();
        soft = if inputs.soft.contains_key(elem) { b.soft } else { 0.0 };
    }
    if *filter {
        extra[crate::ui::draw::shader::LAYERS + 1] = inputs.content.get(elem).cloned();
    }
    // element units to the surface's 0 to 1
    let m = (Affine::scale_non_uniform(1.0 / spot.size.0, 1.0 / spot.size.1) * spot.t).as_coeffs();
    let job = crate::ui::draw::shader::Job {
        elem: *elem as u64,
        program,
        size: shader_size(spot, cw, ch),
        info: [cw as f32, ch as f32, ptr[0], ptr[1], if reads.time { time as f32 } else { 0.0 }, if reads.scale { det_scale(&full) as f32 } else { 1.0 }],
        budget: *budget,
        params: &words,
        inputs: pics,
        extra,
        soft,
        screen: if reads.screen { m.map(|v| v as f32) } else { [0.0; 6] },
        radius: if reads.radius { spot.radius.map(|r| r as f32) } else { [0.0; 4] },
        fed: !layers.is_empty() || (backdrop.is_some() || *filter) && inputs.changed.contains(elem),
    };
    let Textures { shaders, bindings, next, .. } = textures;
    shaders.run(job, bindings, next)
}

#[allow(clippy::too_many_arguments)]
fn stroke_path(scene: &mut Canvas, textures: &mut Textures, t: Affine, s: &ResolvedStroke, p: &BezPath, alpha: f32, still: bool, now: Instant) {
    let color = faint(s.color.at(now), alpha);
    if s.width <= 0.0 || color[3] <= 0.0 {
        return;
    }
    let cap = match s.cap {
        1 => Cap::Round,
        2 => Cap::Square,
        _ => Cap::Butt,
    };
    let join = match s.join {
        1 => Join::Round,
        2 => Join::Bevel,
        _ => Join::Miter,
    };
    let mut st = Stroke::new(s.width as f64).with_caps(cap).with_join(join);
    if !s.dash.is_empty() {
        st = st.with_dashes(0.0, s.dash.iter().map(|d| *d as f64));
    }
    scene.shape(textures, t, p, &Fill::Color(color), Affine::IDENTITY, Some(&st), still);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squares_begin_on_the_screens_pixels() {
        let t = Affine::translate((0.0, 0.5)) * Affine::scale(1.5);
        for v in [0.0, 1.0, 7.0, 708.67] {
            for axis in [0, 1] {
                let at = on_pixel(t, v, axis);
                let on = at * 1.5 + if axis == 1 { 0.5 } else { 0.0 };
                assert!((on - on.round()).abs() < 1e-9 && (at - v).abs() <= 0.5 / 1.5 + 1e-9, "{v}: {at}");
            }
        }
        assert_eq!(on_pixel(Affine::rotate(0.3), 1.3, 0), 1.3);
    }
}
