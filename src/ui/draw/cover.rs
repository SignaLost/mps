//! What fills the window and lets nothing through hides all that's under it: the video, the layers below, and what's before it in
//! its own. None of that is drawn then (`uncovered` gives the interface without it), so a page over the whole window costs what's on it.

use super::display::{Frame, Item};
use super::paint::{filters, scrolled};
use super::picture::{Fit, Pixels, Sprite};
use crate::ui::layout::layers::LayerRange;
use std::sync::Arc;
use std::time::Instant;
use vello_common::kurbo::{Affine, Rect};

/// `frame` without what can't be seen in a window of `size` (its own pixels; `display_scale` of them for each logical one). None:
/// nothing hides everything under it, or a shader reads some of that. What it gives holds until the interface or the window changes
pub fn uncovered(frame: &Frame, size: (u32, u32), display_scale: f64, now: Instant) -> Option<Frame> {
    // (a colour on its way may be see-through, or have been)
    if frame.glides_until.is_some_and(|t| now < t) {
        return None;
    }
    let at = cover(&frame.items, Affine::scale(display_scale * frame.scale as f64), size, now)?;
    // (what it's in stays, for where it is)
    let kept = |i: usize| i >= at || matches!(&frame.items[i], Item::Begin { end, .. } if *end > at);
    // (where each item goes; one more, for the ends of ranges)
    let mut to = Vec::with_capacity(frame.items.len() + 1);
    let mut n = 0;
    for i in 0..=frame.items.len() {
        to.push(n);
        n += (i < frame.items.len() && kept(i)) as usize;
    }
    let whole = |l: &LayerRange| !l.below && to[l.items.end] - to[l.items.start] == l.items.len();
    let left = || frame.items.iter().enumerate().filter(|(i, _)| kept(*i)).map(|(_, it)| it);
    let reads_hidden = |n: &String| n == "video" || frame.layers.iter().any(|l| l.name == *n && !whole(l));
    if left().any(|it| matches!(it, Item::Shader { layers, .. } if layers.iter().any(reads_hidden))) {
        return None;
    }
    let items = left().cloned().map(|mut it| {
        if let Item::Begin { end, .. } = &mut it {
            *end = to[*end];
        }
        it
    });
    Some(Frame {
        items: items.collect(),
        below: vec![],
        below_background: frame.below_background,
        layers: frame.layers.iter().map(|l| LayerRange { name: l.name.clone(), below: l.below, items: if l.below { 0..0 } else { to[l.items.start]..to[l.items.end] } }).collect(),
        scale: frame.scale,
        window: frame.window,
        sizing: frame.sizing,
        frames: frame.frames,
        glides_until: frame.glides_until,
        corners: frame.corners.clone(),
    })
}

/// the last item that hides everything before it: a box, or a picture. When in doubt, it doesn't
fn cover(items: &[Item], base: Affine, size: (u32, u32), now: Instant) -> Option<usize> {
    // (within half a pixel: a window's size in its own pixels is rounded)
    let fills = |t: Affine, r: Rect| {
        let r = t.transform_rect_bbox(r);
        r.x0 < 0.51 && r.y0 < 0.51 && r.x1 > size.0 as f64 - 0.51 && r.y1 > size.1 as f64 - 0.51
    };
    let mut found = None;
    let mut stack = vec![(base, true)];
    let mut i = 0;
    while i < items.len() {
        match &items[i] {
            Item::Begin { end, rect, anim: a, clip, scroll, draw_box, gradient, origin, blend, fade, .. } => {
                let mixes = blend.is_some() || filters(&items[i], now) || matches!(items.get(i + 1), Some(Item::Shader { filter: true, .. }));
                let moves = a.moving(now) != (false, None) || scroll.as_ref().is_some_and(|(p, _)| !p.done(now));
                let [x, y, w, h] = a.at(rect, now).map(f64::from);
                let whole = Rect::new(0.0, 0.0, w, h);
                let square = a.radius.value(now) == [0.0; 4];
                let mut t = stack.last().unwrap().0 * Affine::translate((x, y));
                let [sx, sy, ..] = a.scale.value(now).map(f64::from);
                if sx != 1.0 || sy != 1.0 {
                    let (ox, oy) = (w * origin[0] as f64, h * origin[1] as f64);
                    t = t * Affine::translate((ox, oy)) * Affine::scale_non_uniform(sx, sy) * Affine::translate((-ox, -oy));
                }
                let out = mixes || moves || a.opacity.value(now) < 1.0 || a.rotate.value(now) != 0.0 || *fade != [0.0; 4] || *clip && !(square && fills(t, whole));
                if out {
                    i = end + 1;
                    continue;
                }
                if *draw_box && gradient.is_none() && square && a.fill.value(now)[3] >= 1.0 && fills(t, whole) {
                    found = Some(i);
                }
                stack.push((scrolled(t, scroll, now), square));
            }
            Item::End if stack.len() > 1 => {
                stack.pop();
            }
            Item::Image { content: [x, y, w, h], pixels, fit, sprite, .. } => {
                let (t, square) = *stack.last().unwrap();
                if square && solid(pixels, *fit, sprite) && fills(t, Rect::new(*x as f64, *y as f64, (*x + *w) as f64, (*y + *h) as f64)) {
                    found = Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    found
}

/// whether a picture leaves nothing of its box see-through
fn solid(p: &Arc<Pixels>, fit: Fit, sprite: &Sprite) -> bool {
    p.opaque && !sprite.tint && sprite.slice == [0.0; 4] && matches!(fit, Fit::Tile | Fit::Cover | Fit::Fill)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::look::anim::Anim;
    use crate::ui::Ui;

    fn begin(end: usize, rect: [f32; 4], fill: [f32; 4], opacity: f32) -> Item {
        let mut look = Ui::new().blank_look();
        (look.fill, look.opacity) = (Anim::still(fill), Anim::still(opacity));
        let (fade, origin) = ([0.0; 4], [0.5; 2]);
        Item::Begin { end, rect, reach: None, anim: Arc::new(look), border: 0.0, clip: false, scroll: None, draw_box: fill[3] > 0.0, gradient: None, origin, blend: None, fade, backdrop_blur: 0.0 }
    }
    fn frame(items: Vec<Item>, ranges: &[(&str, std::ops::Range<usize>)]) -> Frame {
        let layers = ranges.iter().map(|(n, r)| LayerRange { name: n.to_string(), below: false, items: r.clone() }).collect();
        Frame { items, below: vec![], below_background: None, layers, scale: 1.0, window: (100.0, 50.0), sizing: false, frames: false, glides_until: None, corners: Anim::still(1.0) }
    }
    fn picture(alpha: u8) -> Arc<Pixels> {
        Arc::new(Pixels::new(image::RgbaImage::from_pixel(2, 2, image::Rgba([9, 9, 9, alpha]))))
    }
    const ALL: [f32; 4] = [0.0, 0.0, 100.0, 50.0];
    const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
    const NONE: [f32; 4] = [0.0; 4];

    /// what's left of: a small box, then a full one in another with a small one after it
    fn left(outer: Item, inner: Item) -> Option<Frame> {
        let small = |end| begin(end, [1.0, 1.0, 5.0, 5.0], RED, 1.0);
        let items = vec![small(1), Item::End, outer, small(4), Item::End, inner, Item::End, small(8), Item::End, Item::End];
        uncovered(&frame(items, &[("a", 0..2), ("b", 2..10)]), (100, 50), 1.0, Instant::now())
    }

    #[test]
    fn what_fills_the_window_hides_the_rest() {
        let f = left(begin(9, ALL, NONE, 1.0), begin(6, ALL, RED, 1.0)).unwrap();
        // (what it's in stays, and so does what comes after)
        assert_eq!(f.items.len(), 6);
        let ends: Vec<_> = f.items.iter().filter_map(|i| if let Item::Begin { end, .. } = i { Some(*end) } else { None }).collect();
        assert_eq!(ends, [5, 2, 4]);
        assert_eq!(f.layers.iter().map(|l| l.items.clone()).collect::<Vec<_>>(), [0..0, 0..6]);
        // (its size in the screen's pixels is rounded)
        assert!(left(begin(9, ALL, NONE, 1.0), begin(6, [0.0, 0.0, 99.6, 50.0], RED, 1.0)).is_some());
    }

    #[test]
    fn what_shows_through_hides_nothing() {
        let all = || begin(9, ALL, NONE, 1.0);
        assert!(left(all(), begin(6, ALL, [1.0, 0.0, 0.0, 0.99], 1.0)).is_none());
        assert!(left(all(), begin(6, ALL, RED, 0.9)).is_none());
        assert!(left(begin(9, ALL, NONE, 0.5), begin(6, ALL, RED, 1.0)).is_none());
        assert!(left(all(), begin(6, [0.0, 0.0, 98.0, 50.0], RED, 1.0)).is_none());
        let changed = |f: &dyn Fn(&mut Item)| {
            let mut it = begin(9, ALL, NONE, 1.0);
            f(&mut it);
            left(it, begin(6, ALL, RED, 1.0))
        };
        assert!(changed(&|_| {}).is_some());
        assert!(changed(&|i| if let Item::Begin { blend, .. } = i { *blend = Some(crate::ui::Blend::Multiply) }).is_none());
        assert!(changed(&|i| if let Item::Begin { fade, .. } = i { fade[0] = 10.0 }).is_none());
        assert!(changed(&|i| if let Item::Begin { rect, clip, .. } = i { (*rect, *clip) = ([0.0, 0.0, 50.0, 50.0], true) }).is_none());
        assert!(changed(&|i| if let Item::Begin { anim, .. } = i { Arc::make_mut(anim).rotate = Anim::still(3.0) }).is_none());
        assert!(changed(&|i| if let Item::Begin { anim, .. } = i { Arc::make_mut(anim).offset_x = Anim::still(3.0) }).is_none());
    }

    #[test]
    fn pictures_hide_what_they_cover() {
        let with = |pixels: Arc<Pixels>, fit: Fit| {
            let items = vec![begin(1, ALL, RED, 0.5), Item::End, begin(4, ALL, NONE, 1.0), Item::Image { content: ALL, pixels, fit, align: [0.5; 2], sprite: Sprite::default() }, Item::End];
            uncovered(&frame(items, &[("a", 0..5)]), (100, 50), 1.0, Instant::now()).map(|f| f.items.len())
        };
        assert_eq!(with(picture(255), Fit::Tile), Some(3));
        assert_eq!(with(picture(255), Fit::Cover), Some(3));
        assert_eq!(with(picture(255), Fit::Contain), None);
        assert_eq!(with(picture(254), Fit::Tile), None);
    }
}
