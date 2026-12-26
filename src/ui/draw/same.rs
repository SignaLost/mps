//! What's behind a pane, or in a filter, often is what it was a picture ago: while something small moves (a button under the
//! pointer, a long title), the rest stands still, and a video has fewer frames than the screen shows pictures. So those textures
//! are kept with what they were made from, and a shader that reads nothing new isn't run again.

use super::display::{Frame, Ink, Item, ResolvedGradient, ResolvedStroke};
use super::paint::{Purpose, Textures};
use super::replay::{Made, Step};
use crate::ui::look::color::Tone;
use crate::ui::look::Animated;
use crate::ui::text::TextLayout;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

/// what the picture being drawn is made from: the same items and the same frame of the video make the same textures, of what's at rest
#[derive(Clone)]
pub struct Source {
    pub made: Made,
    /// the video's frame
    pub serial: u64,
    /// a theme is on its way: no colour is at rest
    pub gliding: bool,
}

/// which texture it is
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Of {
    /// the first, second, ... backdrop of a list (upper: true)
    Backdrop(bool, usize),
    /// one of those softened
    Soft(bool, usize),
    /// a filter's content: its shader's element
    Content(crate::ui::Id),
}

/// a texture that was made of things at rest: what else decided it, the steps that made it, and the pictures in them
pub(super) struct Seal {
    how: String,
    steps: Vec<Rc<Step>>,
    pictures: Vec<Picture>,
}

/// a texture that's let go when nothing has used it for a while
#[derive(Clone, PartialEq)]
pub(super) enum Picture {
    Given(u64),
    Drawn(Purpose),
}

/// what's kept from one picture to the next
#[derive(Default)]
pub(super) struct Same {
    source: Option<Source>,
    /// the last picture's, if this one is of the same video, subtitles and window
    was: Option<Source>,
    /// the last picture's, and this one's
    before: std::collections::HashMap<Of, Seal>,
    seals: std::collections::HashMap<Of, Seal>,
    /// the pictures this one has used so far
    pub used: Vec<Picture>,
}

impl Textures {
    /// a picture of `source` is about to be worked out
    pub fn source(&mut self, source: Source) {
        let s = &mut self.same;
        s.was = s.source.take().filter(|o| !self.renewed && !source.gliding && o.serial == source.serial && o.made.but_for_frame(&source.made));
        s.before = std::mem::take(&mut s.seals);
        s.used.clear();
        s.source = Some(source);
    }

    /// the last picture's steps were done again with another frame of the video: its textures show that one
    pub(super) fn source_is_now(&mut self, serial: u64) {
        if let Some(s) = &mut self.same.source {
            s.serial = serial;
        }
    }

    /// whether the texture is there already, made the same `how` of the same items (`from` to `to`, but for `skip`). Its steps
    /// are part of this picture's then: the video's next frame needs them
    #[allow(clippy::too_many_arguments)]
    pub(super) fn is_same(&mut self, of: Of, how: &str, upper: bool, from: usize, to: usize, skip: &[(usize, usize)], now: Instant) -> bool {
        let frame = |s: &Option<Source>| s.as_ref().and_then(|s| s.made.frame.clone());
        let (Some(a), Some(b)) = (frame(&self.same.was), frame(&self.same.source)) else { return false };
        if !Arc::ptr_eq(&a, &b) && !(if upper { same_items(&a.items, &b.items, from, to, skip, now) } else { same_items(&a.below, &b.below, from, to, skip, now) }) {
            return false;
        }
        let Some(s) = self.same.before.remove(&of).filter(|s| s.how == how) else { return false };
        for p in &s.pictures {
            self.keep(p);
        }
        self.steps.extend(s.steps.iter().cloned());
        self.same.seals.insert(of, s);
        true
    }

    /// where a texture's steps begin
    pub(super) fn mark(&self) -> (usize, usize) {
        (self.steps.len(), self.same.used.len())
    }

    /// the texture has been made by the steps since `from`, of nothing but things at rest
    pub(super) fn seal(&mut self, of: Of, how: String, from: (usize, usize)) {
        if self.same.source.as_ref().is_some_and(|s| !s.gliding) {
            let (steps, pictures) = (self.steps[from.0..].to_vec(), self.same.used[from.1..].to_vec());
            self.same.seals.insert(of, Seal { how, steps, pictures });
        }
    }
}

/// whether two interfaces with nothing under the video show the same, and go on doing so
pub fn same_frame(a: &Frame, b: &Frame, now: Instant) -> bool {
    let n = a.items.len();
    n == b.items.len()
        && (a.scale, a.window, a.below_background) == (b.scale, b.window, b.below_background)
        && a.below.is_empty() && b.below.is_empty()
        && ![a, b].iter().any(|f| f.sizing || f.frames || !f.corners.done(now) || !resting(&f.items, 0, n, &[], now))
        && a.corners.value(now) == b.corners.value(now)
        && same_items(&a.items, &b.items, 0, n, &[], now)
}

/// whether nothing in `items[from..to]` but for `skip` moves, or will by itself. (A shader that reads what's behind it does as that does)
pub(super) fn resting(items: &[Item], from: usize, to: usize, skip: &[(usize, usize)], now: Instant) -> bool {
    shown(from, to, skip).all(|i| match &items[i] {
        Item::Begin { anim, scroll, .. } => anim.moving(now) == (false, None) && scroll.as_ref().is_none_or(|(p, _)| p.done(now)),
        Item::Shape { morph, .. } => morph.as_ref().is_none_or(|(_, way)| way.done(now)),
        // (its caret blinks)
        Item::Input { caret, .. } => caret.is_none(),
        Item::Shader { program, running, from, layers, .. } => !running && !program.reads.pointer && from.as_ref().is_none_or(|(_, way)| way.done(now)) && layers.is_empty(),
        _ => true,
    })
}

/// whether two lists draw the same up to `to`, once they're at rest (but for `skip`: elements that aren't in it, in order)
fn same_items(a: &[Item], b: &[Item], from: usize, to: usize, skip: &[(usize, usize)], now: Instant) -> bool {
    if a.len() < to || b.len() < to {
        return false;
    }
    shown(from, to, skip).all(|i| {
        // (what holds something else further on is the same as far as that)
        let as_long = match (&a[i], &b[i]) {
            (Item::Begin { end: x, reach: p, .. }, Item::Begin { end: y, reach: q, .. }) => x == y && p == q || *x.min(y) >= to,
            _ => true,
        };
        as_long && alike(&a[i], &b[i], now)
    })
}

/// the items from `from` to `to` that aren't in `skip`
fn shown(from: usize, to: usize, skip: &[(usize, usize)]) -> impl Iterator<Item = usize> + '_ {
    let mut at = 0;
    (from..to).filter(move |i| {
        while at < skip.len() && skip[at].1 < *i {
            at += 1;
        }
        !skip.get(at).is_some_and(|s| s.0 <= *i)
    })
}

fn alike(a: &Item, b: &Item, now: Instant) -> bool {
    use Item::*;
    let tone = |a: &Tone, b: &Tone| a.at(now) == b.at(now);
    match (a, b) {
        (
            Begin { rect, anim, border, clip, scroll, draw_box, gradient, origin, blend, fade, backdrop_blur, .. },
            Begin { rect: rect2, anim: anim2, border: border2, clip: clip2, scroll: scroll2, draw_box: draw_box2, gradient: gradient2, origin: origin2, blend: blend2, fade: fade2, backdrop_blur: blur2, .. },
        ) => {
            (rect, border, clip, draw_box, origin, blend, fade, backdrop_blur) == (rect2, border2, clip2, draw_box2, origin2, blend2, fade2, blur2)
                && (Arc::ptr_eq(anim, anim2) || looks(anim, anim2, now))
                && scroll.as_ref().map(|(p, most)| (p.value(now), *most)) == scroll2.as_ref().map(|(p, most)| (p.value(now), *most))
                && both(gradient, gradient2, |a: &ResolvedGradient, b| a.kind == b.kind && a.stops.len() == b.stops.len() && a.stops.iter().zip(&b.stops).all(|(a, b)| a.0 == b.0 && tone(&a.1, &b.1)))
        }
        (Text { x, y, laid, colors, span_opacity, outline, echo }, Text { x: x2, y: y2, laid: laid2, colors: colors2, span_opacity: opacity2, outline: outline2, echo: echo2 }) => {
            (x, y, echo) == (x2, y2, echo2)
                && Arc::ptr_eq(laid, laid2)
                && colors.len() == colors2.len()
                && colors.iter().zip(colors2.iter()).all(|(a, b)| a.as_ref().map(|t| t.at(now)) == b.as_ref().map(|t| t.at(now)))
                && span_opacity == opacity2
                && outline.as_ref().map(|(w, t)| (*w, t.at(now))) == outline2.as_ref().map(|(w, t)| (*w, t.at(now)))
        }
        (Image { content, pixels, fit, align, sprite }, Image { content: content2, pixels: pixels2, fit: fit2, align: align2, sprite: sprite2 }) => (content, pixels.id, fit, align, sprite) == (content2, pixels2.id, fit2, align2, sprite2),
        (Shape { content, view_box, path, morph, stroke }, Shape { content: content2, view_box: box2, path: path2, morph: morph2, stroke: stroke2 }) => {
            (content, view_box) == (content2, box2)
                && Arc::ptr_eq(path, path2)
                && match (morph, morph2) {
                    (Some((a, x)), Some((b, y))) => Arc::ptr_eq(a, b) && x.value(now) == y.value(now),
                    (a, b) => a.is_none() && b.is_none(),
                }
                && both(stroke, stroke2, |a: &ResolvedStroke, b| (a.width, a.cap, a.join, &a.dash) == (b.width, b.cap, b.join, &b.dash) && tone(&a.color, &b.color))
        }
        (Icon { x, y, drawn }, Icon { x: x2, y: y2, drawn: drawn2 }) => (x, y) == (x2, y2) && Arc::ptr_eq(drawn, drawn2),
        (
            Shader { elem, content, program, params, inputs, clock, budget, backdrop, filter, .. },
            Shader { elem: elem2, content: content2, program: program2, params: params2, inputs: inputs2, clock: clock2, budget: budget2, backdrop: backdrop2, filter: filter2, .. },
        ) => {
            (elem, content, program.key, params, clock, budget, backdrop, filter) == (elem2, content2, program2.key, params2, clock2, budget2, backdrop2, filter2)
                && inputs.iter().zip(inputs2).all(|(a, b)| a.as_ref().map(|p| p.id) == b.as_ref().map(|p| p.id))
        }
        (Subtitles(a), Subtitles(b)) => a == b,
        (End, End) => true,
        (
            Input { content, laid, tall, shift, ink, marked, composed, caret, since, echo },
            Input { content: content2, laid: laid2, tall: tall2, shift: shift2, ink: ink2, marked: marked2, composed: composed2, caret: caret2, since: since2, echo: echo2 },
        ) => {
            let own = |i: &Ink| match i {
                Ink::Own(t) => Ok(t.at(now)),
                Ink::Text(o) => Err(*o),
            };
            let at = |c: &Option<(f32, f32, Ink)>| c.as_ref().map(|(y, x, i)| (*y, *x, own(i)));
            (content, tall, shift, &marked.0, composed, echo) == (content2, tall2, shift2, &marked2.0, composed2, echo2)
                && (own(ink), own(&marked.1), at(caret)) == (own(ink2), own(&marked2.1), at(caret2))
                && (caret.is_none() || since == since2)
                && letters(laid, laid2)
        }
        _ => false,
    }
}

/// whether two layouts have the same letters in the same places (a line that's typed into is laid out anew each time)
fn letters(a: &TextLayout, b: &TextLayout) -> bool {
    a.lines.is_empty() && b.lines.is_empty()
        && a.runs.len() == b.runs.len()
        && a.runs.iter().zip(&b.runs).all(|((x, y, a), (x2, y2, b))| {
            (x, y, a.span, a.em, a.pixels, &a.font) == (x2, y2, b.span, b.em, b.pixels, &b.font)
                && a.glyphs.len() == b.glyphs.len()
                && a.glyphs.iter().zip(&b.glyphs).all(|(a, b)| (a.id, a.x, a.y) == (b.id, b.x, b.y))
                && a.pictures.len() == b.pictures.len()
                && a.pictures.iter().zip(&b.pictures).all(|(a, b)| (a.0, a.1.id, a.2) == (b.0, b.1.id, b.2))
        })
}

fn both<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>, same: impl Fn(&T, &T) -> bool) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b) || same(a, b),
        (a, b) => a.is_none() && b.is_none(),
    }
}

/// whether two elements have the same values now
fn looks(a: &Animated, b: &Animated, now: Instant) -> bool {
    macro_rules! same { ($($f:ident),*) => { $( a.$f.value(now) == b.$f.value(now) )&&* }; }
    same!(opacity, fill, border_color, color, radius, offset_x, offset_y, scale, rotate, shadow, shadow_color, blur, drop, drop_color, underline, place)
}
