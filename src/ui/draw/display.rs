//! The display list: what the drawing thread gets for each frame, and making it from the tree.

use crate::ui::draw::picture::{Fit, Pixels, Sprite};
use crate::ui::draw::shader;
use crate::ui::layout::layers::{LayerRange, SUBS};
use crate::ui::layout::Reach;
use crate::ui::look::anim::{self, Anim};
use crate::ui::look::color::{ColorSpec, Tone};
use crate::ui::look::moves::FADES;
use crate::ui::look::{Animated, GradientKind};
use crate::ui::text::{self, Echo, TextLayout};
use crate::ui::{Elem, Id, Kind, Rgba, Theme, Ui};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use vello_common::kurbo::BezPath;

/// the display list the interface layer draws
pub struct Frame {
    /// the layers above the video
    pub items: Vec<Item>,
    /// the layers under the video, on `below_background`
    pub below: Vec<Item>,
    pub below_background: Option<Rgba>,
    pub layers: Vec<LayerRange>,
    pub scale: f32,
    /// the window it was laid out for, in logical pixels
    pub window: (f32, f32),
    /// sizes are on their way: the host has to be told when the next frame is due
    pub sizing: bool,
    /// a plugin wants to hear of every frame
    pub frames: bool,
    /// until when colours or corners are on their way
    pub glides_until: Option<Instant>,
    /// how round corners are (shell.ui.corners)
    pub corners: Anim<f32>,
}

/// how an element's drawing mixes with what's under it
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Blend {
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl Blend {
    pub const NAMES: [(&'static str, Blend); 15] = [
        ("multiply", Blend::Multiply),
        ("screen", Blend::Screen),
        ("overlay", Blend::Overlay),
        ("darken", Blend::Darken),
        ("lighten", Blend::Lighten),
        ("color_dodge", Blend::ColorDodge),
        ("color_burn", Blend::ColorBurn),
        ("hard_light", Blend::HardLight),
        ("soft_light", Blend::SoftLight),
        ("difference", Blend::Difference),
        ("exclusion", Blend::Exclusion),
        ("hue", Blend::Hue),
        ("saturation", Blend::Saturation),
        ("color", Blend::Color),
        ("luminosity", Blend::Luminosity),
    ];
}

/// a gradient with its colours worked out
pub struct ResolvedGradient {
    pub kind: GradientKind,
    pub stops: Vec<(f32, Tone)>,
}

/// a stroke with its colour worked out
pub struct ResolvedStroke {
    pub width: f32,
    pub color: Tone,
    pub cap: u8,
    pub join: u8,
    pub dash: Vec<f32>,
}

/// a colour of its own, or the text's with this much of its opacity
#[derive(Clone)]
pub enum Ink {
    Own(Tone),
    Text(f32),
}

// (Begin is the commonest item: boxing it would allocate for every element in every display list)
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
pub enum Item {
    /// an element: everything up to `end` is inside it
    Begin {
        end: usize,
        rect: [f32; 4],
        reach: Reach,
        anim: Arc<Animated>,
        border: f32,
        clip: bool,
        /// how far what's in it is scrolled, and the furthest it goes
        scroll: Option<(Anim<[f32; 4]>, [f32; 2])>,
        draw_box: bool,
        /// set when the box is filled with a gradient instead of `anim.fill`
        gradient: Option<Arc<ResolvedGradient>>,
        origin: [f32; 2],
        blend: Option<Blend>,
        fade: [f32; 4],
        backdrop_blur: f32,
    },
    /// (`echo`: the interface's shadow under it)
    Text { x: f32, y: f32, laid: Arc<TextLayout>, colors: Arc<Vec<Option<Tone>>>, span_opacity: Arc<Vec<f32>>, outline: Option<(f32, Tone)>, echo: Option<Echo> },
    /// a picture placed in the content box (x, y, w, h)
    Image { content: [f32; 4], pixels: Arc<Pixels>, fit: Fit, align: [f32; 2], sprite: Sprite },
    /// a path scaled from its view box into the content box; filled like the box
    Shape {
        content: [f32; 4],
        view_box: [f32; 4],
        path: Arc<BezPath>,
        morph: Option<(Arc<BezPath>, Anim<f32>)>,
        stroke: Option<Arc<ResolvedStroke>>,
    },
    Icon { x: f32, y: f32, drawn: Arc<(text::Run, [f32; 4])> },
    /// text that's typed into, cut off at the content box (x, y, w, h)
    Input {
        content: [f32; 4],
        laid: Arc<TextLayout>,
        /// the letters' top and bottom in their row: the caret's and the selection's
        tall: [f32; 2],
        shift: f32,
        ink: Ink,
        /// the selection, row by row: the row's top, from x to x
        marked: (Vec<(f32, f32, f32)>, Ink),
        /// text being composed, underlined
        composed: Vec<(f32, f32, f32)>,
        /// its row's top, and x
        caret: Option<(f32, f32, Ink)>,
        /// when the caret's blinking started
        since: Instant,
        echo: Option<Echo>,
    },
    /// a shader run into the content box
    Shader {
        elem: Id,
        content: [f32; 4],
        program: Arc<shader::Program>,
        params: Arc<Vec<u32>>,
        from: Option<(Arc<Vec<u32>>, Anim<f32>)>,
        inputs: [Option<Arc<Pixels>>; shader::INPUTS],
        running: bool,
        clock: (f64, Option<Instant>),
        budget: u32,
        backdrop: Option<crate::ui::Behind>,
        filter: bool,
        layers: Arc<Vec<String>>,
    },
    /// the subtitles of one of the two tracks (see crate::subs), over the whole window
    Subtitles(usize),
    End,
}

pub static FRAME: Mutex<Option<Arc<Frame>>> = Mutex::new(None);

/// (not hidden, nor faded out: `hit` goes by the same)
pub(in crate::ui) fn seen(e: &Elem) -> bool {
    e.visible && e.anim.opacity.rest() > 0.01
}

impl Ui {
    /// a new display list for the layer, if anything changed
    pub fn publish(&mut self) -> bool {
        self.layout();
        if !self.popups.is_empty() {
            // (what they're beside may have moved)
            self.place_popups();
        }
        if !self.paint_dirty {
            return false;
        }
        self.paint_dirty = false;
        crate::subs::avoid(self.avoided());
        self.fresh_reach();
        let (mut items, mut below, mut ranges) = (Vec::new(), Vec::new(), Vec::new());
        for l in &self.layers {
            let under = self.below_video(&l.name);
            let list = if under { &mut below } else { &mut items };
            let start = list.len();
            if let Some(r) = l.root {
                self.emit(r, list, &self.theme);
            } else if let Some(i) = SUBS.iter().position(|n| *n == l.name) {
                list.push(Item::Subtitles(i));
            }
            ranges.push(LayerRange { name: l.name.clone(), below: under, items: start..list.len() });
        }
        // (once mpv's bars are see-through, the surface under the video stays in use)
        let below_background = self.below_background;
        *FRAME.lock().unwrap() = Some(Arc::new(Frame { items, below, below_background, layers: ranges, scale: self.scale, window: self.window, sizing: self.moving_now(), frames: self.frames, glides_until: self.glides_until, corners: self.corners.clone() }));
        true
    }

    /// the boxes subtitles keep clear of, where they come to rest (x, y, right, bottom as
    /// fractions of the window); one that's fading out: until when
    pub(in crate::ui) fn avoided(&self) -> Vec<crate::subs::Avoid> {
        let now = Instant::now();
        let (w, h) = (self.window.0 / self.scale, self.window.1 / self.scale);
        let mut out = vec![];
        'elems: for (id, e) in self.elems.iter().filter(|(_, e)| e.push_subs) {
            let (mut x, mut y) = (0.0, 0.0);
            let mut until: Option<Instant> = None;
            let (mut at, mut top) = (Some(*id), *id);
            while let Some(a) = at.and_then(|i| self.elems.get(&i)) {
                let o = &a.anim.opacity;
                if !a.visible || (o.rest() <= 0.0 && o.done(now)) {
                    continue 'elems;
                }
                if o.rest() <= 0.0 {
                    let (Some(anim::Motion::Ease { duration, .. }) | Some(anim::Motion::Spring { duration, .. })) = o.motion else { continue 'elems };
                    let end = o.start + std::time::Duration::from_secs_f32(duration);
                    until = Some(until.map_or(end, |u| u.min(end)));
                }
                // (gone in a moment: where it is, not where it's leaving to)
                let moving = |v: &anim::Anim<f32>| if o.rest() <= 0.0 { v.from } else { v.rest() };
                let at_rest = self.at_rest(a);
                x += at_rest[0] + moving(&a.anim.offset_x);
                y += at_rest[1] + moving(&a.anim.offset_y);
                top = at.unwrap();
                at = a.parent;
                if let Some(s) = at.and_then(|p| self.elems.get(&p)).and_then(|p| p.scroll.as_ref()) {
                    x -= s.to[0];
                    y -= s.to[1];
                }
            }
            // (in no layer: not shown)
            let size = self.at_rest(e);
            if w > 0.0 && h > 0.0 && size[2] > 0.0 && size[3] > 0.0 && (top == self.root || self.layers.iter().any(|l| l.root == Some(top))) {
                out.push(crate::subs::Avoid { rect: [x / w, y / h, (x + size[2]) / w, (y + size[3]) / h], until });
            }
        }
        out.sort_by(|a, b| a.rect.partial_cmp(&b.rect).unwrap_or(std::cmp::Ordering::Equal));
        out
    }

    pub(in crate::ui) fn emit(&self, id: Id, out: &mut Vec<Item>, theme: &Theme) {
        let Some(e) = self.elems.get(&id) else { return };
        let theme = e.scope.as_ref().map_or(theme, |s| &s.all);
        if !e.visible {
            return;
        }
        // (fully see-through and staying so: nothing to draw)
        if e.anim.opacity.to <= 0.0 && e.anim.opacity.motion.is_none() {
            return;
        }
        let now = Instant::now();
        if let Some(dim) = e.popup.as_ref().and_then(|p| p.dim.as_ref()) {
            // (over everything below it, in and out with the popup)
            let mut anim = self.blank_look();
            anim.opacity = e.anim.opacity.clone();
            anim.fill = theme.tone(dim, now).anim();
            let at = out.len();
            out.push(Item::Begin {
                end: at + 1,
                rect: [0.0, 0.0, self.window.0 / self.scale, self.window.1 / self.scale],
                reach: None,
                anim: Arc::new(anim),
                border: 0.0,
                clip: false,
                scroll: None,
                draw_box: true,
                gradient: None,
                origin: [0.5, 0.5],
                blend: None,
                fade: [0.0; 4],
                backdrop_blur: 0.0,
            });
            out.push(Item::End);
        }
        let at = out.len();
        let gradient = e.gradient.as_ref().map(|g| {
            Arc::new(ResolvedGradient { kind: g.kind.clone(), stops: g.stops.iter().map(|(o, c)| (*o, theme.tone(c, now))).collect() })
        });
        let is_shape = matches!(e.kind, Kind::Shape { .. });
        // (a shape's fill colours the shape, not its box)
        let draw_box = !is_shape
            && (gradient.is_some()
                || e.anim.fill.span(3, now).1 > 0.0
                || (e.border > 0.0 && e.anim.border_color.span(3, now).1 > 0.0));
        out.push(Item::Begin {
            end: 0,
            rect: e.local,
            reach: e.reach,
            anim: e.anim.clone(),
            border: e.border,
            clip: e.clip || e.scroll.is_some(),
            scroll: e.scroll.as_ref().map(|s| (s.pos.clone(), s.max)),
            draw_box,
            gradient: if is_shape { None } else { gradient.clone() },
            origin: e.origin,
            blend: e.blend,
            fade: e.fade,
            backdrop_blur: e.backdrop_blur,
        });
        match &e.kind {
            Kind::Text { spans, laid, style } => {
                let colors: Vec<Option<Tone>> = spans.iter().map(|s| s.color.as_ref().map(|c| theme.tone(c, now))).collect();
                let op: Vec<f32> = spans.iter().map(|s| s.opacity).collect();
                let outline = e.outline.as_ref().map(|(w, c)| (*w, theme.tone(c, now)));
                let (colors, span_opacity) = (Arc::new(colors), Arc::new(op));
                // (one with a shadow of its own has that)
                let echo = self.fonts.echo.filter(|_| style.family.is_none() && e.anim.drop_color.rest()[3] <= 0.0);
                let text = |x: f32, y: f32| Item::Text { x, y, laid: laid.clone(), colors: colors.clone(), span_opacity: span_opacity.clone(), outline: outline.clone(), echo };
                match e.gliding.as_deref() {
                    None => out.push(text(e.content[0], e.content[1])),
                    // (in a box that scrolls sideways, with its beginning again behind its end. It reaches out a
                    // little to the left, so nothing of it has faded while it rests)
                    Some((pos, far)) => {
                        let out_by = style.size * FADES[0];
                        let [x, y, w, h] = e.content;
                        let rect = [x - out_by, y - style.size, w + out_by, h + style.size * 2.0];
                        let begin = |end: usize, rect: [f32; 4], anim: Animated, scroll: Option<(Anim<[f32; 4]>, [f32; 2])>| Item::Begin {
                            end,
                            rect,
                            reach: None,
                            anim: Arc::new(anim),
                            border: 0.0,
                            clip: scroll.is_some(),
                            fade: if scroll.is_some() { [0.0, style.size * FADES[1], 0.0, out_by] } else { [0.0; 4] },
                            scroll,
                            draw_box: false,
                            gradient: None,
                            origin: [0.5, 0.5],
                            blend: None,
                            backdrop_blur: 0.0,
                        };
                        let first = out.len();
                        // (as if there were always more to see)
                        out.push(begin(first + 5, rect, self.blank_look(), Some((pos.clone(), [far * 2.0 + w, 0.0]))));
                        let mut anim = self.blank_look();
                        (anim.color, anim.underline) = (e.anim.color.clone(), e.anim.underline.clone());
                        out.push(begin(first + 4, [out_by, style.size, laid.width, laid.height], anim, None));
                        out.push(text(0.0, 0.0));
                        out.push(text(*far, 0.0));
                        out.push(Item::End);
                        out.push(Item::End);
                    }
                }
            }
            Kind::Image { pixels: Some(p), fit, align, sprite, .. } => {
                out.push(Item::Image { content: e.content, pixels: p.clone(), fit: *fit, align: *align, sprite: *sprite });
            }
            Kind::Shape { path, view_box, stroke, morph } => {
                let stroke = stroke.as_ref().map(|s| {
                    Arc::new(ResolvedStroke { width: s.width, color: theme.tone(&s.color, now), cap: s.cap, join: s.join, dash: s.dash.clone() })
                });
                out.push(Item::Shape { content: e.content, view_box: *view_box, path: path.clone(), morph: morph.clone(), stroke });
                // (the shape's fill: a gradient rides along on its Begin)
                if let (Some(g), Some(Item::Begin { gradient: slot, .. })) = (gradient, out.get_mut(at)) {
                    *slot = Some(g);
                }
            }
            Kind::Input(i) => {
                let on = e.is_focused && self.active;
                let or = |c: &Option<ColorSpec>, opacity: f32| match c {
                    Some(c) => Ink::Own(theme.tone(c, now)),
                    None => Ink::Text(opacity),
                };
                out.push(Item::Input {
                    content: e.content,
                    laid: Arc::new(i.rows.laid.clone()),
                    tall: i.rows.tall,
                    shift: i.shift,
                    ink: if i.empty() { or(&i.placeholder_color, 0.5) } else { Ink::Text(1.0) },
                    marked: (if e.is_focused { i.marked() } else { vec![] }, or(&i.selection_color, 0.3)),
                    composed: i.composed(),
                    caret: i.caret().filter(|_| on).map(|(row, x)| (i.top(row), x, or(&i.caret_color, 1.0))),
                    since: i.since,
                    echo: self.fonts.echo.filter(|_| i.style.family.is_none()),
                });
            }
            Kind::Icon { family: None, name, size, .. } if self.icon_picture(name, *size).is_some() => {
                let (pixels, sprite, _) = self.icon_picture(name, *size).unwrap();
                out.push(Item::Image { content: e.content, pixels: pixels.clone(), fit: Fit::Whole, align: [0.5, 0.5], sprite: *sprite });
            }
            Kind::Icon { drawn: Some(d), .. } => {
                // centred by its ink, not its advance
                let ink = d.1;
                let x = e.content[0] + (e.content[2] - (ink[2] - ink[0])) / 2.0 - ink[0];
                let y = e.content[1] + (e.content[3] - (ink[3] - ink[1])) / 2.0 - ink[1];
                out.push(Item::Icon { x, y, drawn: d.clone() });
            }
            Kind::Shader { program: Some(p), values, from, inputs, running, clock, budget, stopped: None, backdrop, filter, layers, .. } => {
                // (its params may be on a way of their own, which ends in the theme's new colours)
                let from = from.clone().filter(|(_, way)| !way.done(now)).or_else(|| theme.gliding(now).map(|(f, way)| (Arc::new(p.layout(values, f)), (**way).clone())));
                // (only what it reads)
                let reads = &p.reads;
                let layers = if reads.layers { layers.clone() } else { vec![] };
                out.push(Item::Shader {
                    elem: id,
                    // (a shader covers the element's whole box)
                    content: [0.0, 0.0, e.local[2], e.local[3]],
                    program: p.clone(),
                    params: Arc::new(p.layout(values, theme.colours())),
                    from,
                    inputs: std::array::from_fn(|n| inputs[n].clone().filter(|_| reads.inputs[n])),
                    running: *running && (reads.time || !layers.is_empty()),
                    clock: *clock,
                    budget: *budget,
                    backdrop: backdrop.filter(|_| reads.backdrop).map(|b| crate::ui::Behind { soft: if reads.soft { b.soft } else { 0.0 }, ..b }),
                    filter: *filter,
                    layers: Arc::new(layers),
                });
            }
            _ => {}
        }
        for c in &e.children {
            self.emit(*c, out, theme);
        }
        let end = out.len();
        out.push(Item::End);
        if let Item::Begin { end: ref mut en, .. } = out[at] {
            *en = end;
        }
    }
}

