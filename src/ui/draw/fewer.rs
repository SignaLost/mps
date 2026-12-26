//! Fewer layers. Each of Vello's layers (see-through groups, fades, filters) is a texture of its own that's drawn first and
//! mixed in after: what a picture of the interface costs goes by their number more than by what's in them. So a layer is only
//! taken where it makes a difference to the pixels:
//!
//! - one thing by itself is as see-through as its group (`alone`)
//! - letters fade at an edge by themselves (`letters`)
//! - a picture that's blurred is blurred once, and so is the shadow shaped like a text; they're kept (`Textures::blur_once`)

use super::canvas::Canvas;
use super::display::Item;
use super::paint::{walk, Drawn, Gpu, Inputs, Purpose, Textures, UNSEEN};
use std::hash::{Hash, Hasher};
use std::time::Instant;
use vello_common::filter_effects::{EdgeMode, Filter, FilterPrimitive};
use vello_common::kurbo::{Affine, Rect};
use vello_gpu::{Resources, TextureId};

/// whether at most one thing is drawn in `items[from..to]` (with nothing that reads or mixes with what's under it). `begun`:
/// what's drawn already. `kept`: for an element drawn through a filter, how many things it is besides what's in it, if that's kept
pub(super) fn alone(items: &[Item], from: usize, to: usize, begun: usize, kept: &dyn Fn(usize) -> Option<usize>, now: Instant) -> bool {
    let mut n = begun;
    let mut i = from;
    while i < to && n < 2 {
        match &items[i] {
            Item::Begin { end, anim: a, border, draw_box, gradient, blend, backdrop_blur, .. } => {
                if a.opacity.value(now) <= UNSEEN {
                    i = end + 1;
                    continue;
                }
                if blend.is_some() || *backdrop_blur > 0.0 {
                    return false;
                }
                if super::paint::filters(&items[i], now) {
                    let Some(more) = kept(i) else { return false };
                    n += more;
                }
                n += (a.shadow_color.value(now)[3] > 0.0) as usize + boxes(*draw_box, gradient.is_some(), a, *border, now);
            }
            // (its letters don't overlap; lines and outlines lie under them. So does the interface's shadow, hard and dark: seen
            // through them a little, as in one with a see-through colour, it isn't worth a texture for every label)
            Item::Text { laid, outline, .. } => n += 1 + (lined(items, i, laid, now) || outline.is_some()) as usize,
            Item::Icon { .. } | Item::Image { .. } => n += 1,
            Item::Shape { stroke, morph: None, .. } => n += 1 + stroke.is_some() as usize,
            Item::End => {}
            _ => return false,
        }
        i += 1;
    }
    n < 2
}

/// how many things an element's own box is: its fill, its border
pub(super) fn boxes(draw_box: bool, gradient: bool, a: &crate::ui::look::Animated, border: f32, now: Instant) -> usize {
    if !draw_box {
        return 0;
    }
    (gradient || a.fill.value(now)[3] > 0.0) as usize + (border > 0.0 && a.border_color.value(now)[3] > 0.0) as usize
}

/// whether a line shows under or through the text at `i`. (Every text has one of its own, as long as its `underline`: mostly 0)
fn lined(items: &[Item], i: usize, laid: &crate::ui::text::TextLayout, now: Instant) -> bool {
    let under = matches!(i.checked_sub(1).map(|b| &items[b]), Some(Item::Begin { anim, .. }) if anim.underline.value(now) <= 0.0 && anim.underline.done(now));
    laid.lines.iter().any(|l| l.line.is_none() || !under)
}

/// whether there are only letters in `items[from..to]`, each in one colour and none through a layer of its own
pub(super) fn letters(items: &[Item], from: usize, to: usize, now: Instant) -> bool {
    (from..to).all(|i| match &items[i] {
        Item::Begin { anim: a, draw_box, blend, backdrop_blur, fade, scroll, .. } => {
            let o = a.opacity.value(now);
            (o <= UNSEEN || o >= 0.999) && !draw_box && blend.is_none() && *backdrop_blur <= 0.0 && fade.iter().all(|f| *f <= 0.0) && scroll.is_none()
                && a.shadow_color.value(now)[3] <= 0.0 && !super::paint::filters(&items[i], now)
        }
        Item::Text { laid, outline, .. } => !lined(items, i, laid, now) && outline.is_none() && laid.runs.iter().all(|r| r.2.pictures.is_empty()),
        Item::End => true,
        _ => false,
    })
}

/// how far a blur reaches beyond the box, in its deviations
const REACH: f64 = 3.0;

/// a blurred picture that's kept: its texture, and where that goes in the element's units
#[derive(Clone, Copy)]
pub(super) struct Blurred {
    pub tex: TextureId,
    pub size: (u32, u32),
    pub at: Rect,
}

impl Textures {
    /// how many things an element's filter is that's kept: a blurred picture is one with the picture, a shadow is one more
    pub(super) fn kept(&self, upper: bool, i: usize) -> Option<usize> {
        self.blurred.contains_key(&(upper, i)).then_some(0).or_else(|| self.shadows.contains_key(&(upper, i)).then_some(1))
    }

    /// makes the blurred pictures of a list that aren't there yet: of elements that are a picture and nothing else, whose blur
    /// isn't moving
    #[allow(clippy::too_many_arguments)]
    pub(super) fn blur_once(&mut self, res: &mut Resources, gpu: &mut Gpu, inputs: &Inputs, items: &[Item], upper: bool, base: Affine, now: Instant) {
        self.blurred.retain(|k, _| k.0 != upper);
        self.shadows.retain(|k, _| k.0 != upper);
        self.shadows_once(res, gpu, items, upper, base, now);
        let candidate = |i: usize| -> Option<f32> {
            let (Item::Begin { end, anim: a, draw_box: false, .. }, Item::Image { sprite, .. }) = (&items[i], &items[i + 1]) else { return None };
            // (its colour can change)
            if sprite.tint {
                return None;
            }
            let b = a.blur.value(now);
            (*end == i + 2 && b[0] == b[1] && b[0] > 0.01 && a.blur.done(now) && a.radius.done(now) && a.drop_color.value(now)[3] <= 0.0).then_some(b[0])
        };
        if !(0..items.len().saturating_sub(1)).any(|i| candidate(i).is_some()) {
            return;
        }
        let shown = super::backdrop::shown(items, now, true);
        let ts = super::paint::transforms(items, base, now);
        for i in 0..items.len() - 1 {
            let (Some(blur), Some((t, w, h)), true) = (candidate(i), ts[i], shown[i]) else { continue };
            let Item::Image { content, pixels, fit, align, sprite } = &items[i + 1] else { continue };
            let Item::Begin { anim: a, .. } = &items[i] else { continue };
            if w <= 0.0 || h <= 0.0 {
                continue;
            }
            let sigma = blur as f64 / 2.0;
            // (as fine as the screen for a slight blur, coarser for a wide one: there's nothing fine left in it. In steps, so
            // one that grows a little under the pointer stays the same picture)
            let sharp = super::paint::det_scale(&t) * (3.0 / (sigma * super::paint::det_scale(&t))).min(1.0);
            let k = 2f64.powf((sharp.log2() * 2.0).ceil() / 2.0);
            let edge = (sigma * REACH).ceil();
            let size = |x: f64| (((x + 2.0 * edge) * k).ceil() as u32).clamp(1, super::shader::MAX_SIDE);
            let (tw, th) = (size(w), size(h));
            let mut key = std::hash::DefaultHasher::new();
            (pixels.id, content.map(f32::to_bits), align.map(f32::to_bits), *fit as u8, sprite.part.unwrap_or_default().map(f32::to_bits), sprite.slice.map(f32::to_bits), sprite.zoom.to_bits(), blur.to_bits(), a.radius.value(now).map(f32::to_bits), k.to_bits(), (w.to_bits(), h.to_bits()), self.corners.to_bits()).hash(&mut key);
            let purpose = Purpose::Blurred(key.finish());
            let there = self.has_offscreen(&purpose, (tw, th));
            let (view, _, tex) = self.offscreen(purpose, tw, th, gpu.format);
            if !there {
                let to = Affine::scale_non_uniform(tw as f64 / (w + 2.0 * edge), th as f64 / (h + 2.0 * edge)) * Affine::translate((edge, edge));
                let mut sc = Canvas::new((tw, th), true);
                sc.filter(to, Filter::from_primitive(FilterPrimitive::GaussianBlur { std_deviation_x: sigma as f32, std_deviation_y: sigma as f32, edge_mode: EdgeMode::None }), None);
                let _: Drawn = walk(&mut sc, res, self, inputs, items, i, i + 3, to, Some(i), true, upper, 1.0, None, now);
                sc.pop();
                self.draw_into(gpu, res, &sc, &view, false);
            }
            self.blurred.insert((upper, i), Blurred { tex, size: (tw, th), at: Rect::new(-edge, -edge, w + edge, h + edge) });
        }
    }

    /// the shadows shaped like a text that aren't there yet: of elements that are a text and nothing else, while neither moves
    #[allow(clippy::too_many_arguments)]
    fn shadows_once(&mut self, res: &mut Resources, gpu: &mut Gpu, items: &[Item], upper: bool, base: Affine, now: Instant) {
        let candidate = |i: usize| {
            let Item::Begin { end, anim: a, draw_box: false, .. } = &items[i] else { return false };
            let plain = match &items[i + 1] {
                Item::Text { laid, outline: None, echo: None, .. } => !lined(items, i + 1, laid, now) && laid.runs.iter().all(|r| r.2.pictures.is_empty()),
                _ => false,
            };
            plain && *end == i + 2 && a.drop_color.value(now)[3] > 0.0 && a.drop_color.done(now) && a.drop.done(now) && a.color.done(now) && a.blur.value(now)[..2].iter().all(|b| *b <= 0.01)
        };
        if !(0..items.len().saturating_sub(1)).any(candidate) {
            return;
        }
        let shown = super::backdrop::shown(items, now, true);
        let ts = super::paint::transforms(items, base, now);
        for i in 0..items.len() - 1 {
            let (true, Some((t, ..)), true) = (candidate(i), ts[i], shown[i]) else { continue };
            let (Item::Text { x, y, laid, colors, span_opacity, .. }, Item::Begin { anim: a, .. }) = (&items[i + 1], &items[i]) else { continue };
            let (drop, color, own) = (a.drop.value(now), a.drop_color.value(now), a.color.value(now));
            let sigma = drop[2] as f64 / 2.0;
            let k = 2f64.powf((super::paint::det_scale(&t).log2() * 2.0).ceil() / 2.0);
            // (letters hang out of their lines a little)
            let edge = (sigma * REACH).ceil() + 0.4 * laid.runs.iter().map(|r| r.2.em as f64).fold(0.0, f64::max).ceil();
            let at = Rect::new(*x as f64 - edge, *y as f64 - edge, *x as f64 + laid.width as f64 + edge, *y as f64 + laid.height as f64 + edge);
            let size = |v: f64| ((v * k).ceil() as u32).clamp(1, super::shader::MAX_SIDE);
            let (tw, th) = (size(at.width()), size(at.height()));
            let alpha = |span: usize| color[3] * span_opacity.get(span).copied().unwrap_or(1.0) * colors.get(span).and_then(|c| c.as_ref()).map_or(own[3], |c| c.at(now)[3]);
            let mut key = std::hash::DefaultHasher::new();
            (color.map(f32::to_bits), drop[2].to_bits(), k.to_bits(), x.to_bits(), y.to_bits(), tw, th).hash(&mut key);
            for (rx, ry, run) in &laid.runs {
                (run.font.data.id(), run.font.index, run.em.to_bits(), rx.to_bits(), ry.to_bits(), alpha(run.span).to_bits()).hash(&mut key);
                run.glyphs.iter().for_each(|g| (g.id, g.x.to_bits(), g.y.to_bits()).hash(&mut key));
            }
            let purpose = Purpose::Blurred(key.finish());
            let there = self.has_offscreen(&purpose, (tw, th));
            let (view, _, tex) = self.offscreen(purpose, tw, th, gpu.format);
            if !there {
                let to = Affine::scale_non_uniform(tw as f64 / at.width(), th as f64 / at.height()) * Affine::translate((-at.x0, -at.y0));
                let mut sc = Canvas::new((tw, th), true);
                sc.filter(to, Filter::from_primitive(FilterPrimitive::GaussianBlur { std_deviation_x: sigma as f32, std_deviation_y: sigma as f32, edge_mode: EdgeMode::None }), None);
                for (rx, ry, run) in &laid.runs {
                    let t = to * Affine::translate(((*x + *rx) as f64, (*y + *ry) as f64));
                    sc.letters(self, res, run, t, [color[0], color[1], color[2], alpha(run.span)], None, true);
                }
                sc.pop();
                self.draw_into(gpu, res, &sc, &view, false);
            }
            let by = vello_common::kurbo::Vec2::new(drop[0] as f64, drop[1] as f64);
            self.shadows.insert((upper, i), Blurred { tex, size: (tw, th), at: at + by });
        }
    }
}
