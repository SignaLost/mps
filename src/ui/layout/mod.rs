//! Where everything is: the window's size and scale, taffy's layout, rounding, and what reaches how far.

pub mod layers;
pub mod popup;
pub mod scroll;

use crate::ui::draw::display::seen;
use crate::ui::input::focus::{FocusKeys, Way};
use crate::ui::input::typing::INPUT_WIDTH;
use crate::ui::look::anim::{Amount, Anim, Ease, Motion};
use crate::ui::look::color::ColorSpec;
use crate::ui::look::moves::glide_from;
use crate::ui::look::Visual;
use crate::ui::text::{Glide, TextStyle};
use crate::ui::{Elem, Id, IdMap, Kind, Ui};
use std::sync::Arc;
use std::time::Instant;
use taffy::prelude::*;
use taffy::LayoutOutput;

/// how far an element's drawing reaches, with everything in it: left, top, right and bottom,
/// in its parent's units, from its last drawing on. None: not known (a shape), so never skipped.
pub type Reach = Option<[f32; 4]>;

pub(super) const NOWHERE: Reach = Some([f32::MAX, f32::MAX, f32::MIN, f32::MIN]);

/// how a new shell.ui.scale, and new corners, are eased to
const SCALE_MOTION: Motion = Motion::Ease { duration: 0.28, ease: Ease::Out, delay: 0.0 };

impl Ui {
    /// the interface's size in its units (the window's logical pixels over `scale`), once a
    /// change of scale has arrived
    pub fn size(&self) -> (f32, f32) {
        (self.window.0 / self.scale_to, self.window.1 / self.scale_to)
    }

    pub fn set_window(&mut self, w: f32, h: f32) {
        if (w, h) != self.window {
            self.window = (w, h);
            self.popups_room_changed();
            self.dirty_layout();
        }
    }

    /// how round corners are in the whole interface (shell.ui.corners)
    pub fn corners(&self) -> f32 {
        self.corners.to
    }

    /// other corners: eased there (`gently`, and as much as shell.ui.motion lets), or at once
    pub fn set_corners(&mut self, c: f32, gently: bool) {
        let c = c.clamp(0.0, 4.0);
        if c == self.corners.to {
            return;
        }
        let now = std::time::Instant::now();
        let motion = Amount::now().of(Some(SCALE_MOTION)).filter(|_| gently);
        self.corners.retarget(c, motion, now);
        if let Some(m) = motion {
            let end = now + crate::ui::look::anim::time(m);
            self.glides_until = Some(self.glides_until.map_or(end, |t| t.max(end)));
        }
        self.dirty_paint();
    }

    /// how much moves (shell.ui.motion): what goes round starts or stops at once
    pub fn set_motion(&mut self, m: crate::ui::look::anim::Amount) {
        if m == crate::ui::look::anim::Amount::now() {
            return;
        }
        m.set();
        let round: Vec<Id> = self.elems.iter().filter(|(_, e)| !e.loops.is_empty()).map(|(i, _)| *i).collect();
        // (from where they are, by their transitions)
        for id in round {
            self.update_visual(id, false);
        }
    }

    /// shell.ui.scale: eased there with a layout for every frame (`gently`, and as much as
    /// shell.ui.motion lets), or at once
    pub fn set_scale(&mut self, s: f32, gently: bool) {
        let s = s.clamp(0.25, 8.0);
        if s == self.scale_to {
            return;
        }
        self.scale_to = s;
        match Amount::now().of(Some(SCALE_MOTION)).filter(|_| gently) {
            Some(m) => {
                if !self.moving_now() {
                    self.stepped = std::time::Instant::now();
                }
                let mut a = self.scaling.take().unwrap_or_else(|| Anim::still(self.scale));
                a.retarget(s, Some(m), self.size_clock());
                self.scaling = Some(a);
            }
            None => {
                self.scaling = None;
                self.rescale(s);
            }
        }
    }

    /// how many pixels of the screen a logical one is
    pub fn set_density(&mut self, d: f32) {
        if d != self.density {
            self.density = d;
            self.sharpen();
        }
    }

    /// fonts made of pixels go by those of the screen
    fn sharpen(&mut self) {
        self.fonts.sharp = self.scale * self.density;
        if self.fonts.has_pixels() {
            self.fonts.sizes_changed();
            self.relayout_text();
        }
    }

    fn rescale(&mut self, s: f32) {
        if s != self.scale {
            self.scale = s;
            self.sharpen();
            self.popups_room_changed();
            self.dirty_layout();
        }
    }

    /// the scale is on its way; once it has arrived (by the clock the layout goes by), it's
    /// where it was going and this says so
    pub fn scale_moving(&mut self) -> bool {
        match &self.scaling {
            Some(a) if a.done(self.size_clock()) => {
                self.scaling = None;
                self.rescale(self.scale_to);
                false
            }
            Some(_) => true,
            None => false,
        }
    }

    pub fn layout(&mut self) {
        if !self.layout_dirty && !self.sizes_due && self.placed.is_empty() {
            return;
        }
        // (the scale on its way: where it is for this frame)
        if let Some(a) = &self.scaling {
            let s = a.value(self.size_clock());
            self.rescale(s);
        }
        let other = std::mem::take(&mut self.layout_dirty);
        self.sizes_due = false;
        let placed = std::mem::take(&mut self.placed);
        let only = self.only_placed(other, &placed);
        self.move_sizes(other, only.as_deref());
        self.lay(only.as_deref());
        // (those that lie over another go where it is now)
        if self.follow() {
            self.layout_dirty = false;
            let placed = std::mem::take(&mut self.placed);
            let only = self.only_placed(false, &placed);
            self.lay(only.as_deref());
        }
        self.laid_in = (self.window.0, self.window.1, self.scale);
        self.glide_texts();
        self.place_popups();
    }

    fn lay(&mut self, only: Option<&[Id]>) {
        self.compute();
        // (what only moved a hair, or not at all, is drawn as it was)
        if self.take_layout(only) {
            self.dirty_paint();
        }
    }

    /// has taffy work out every element's place and size
    pub(super) fn compute(&mut self) {
        let (w, h) = (self.window.0 / self.scale, self.window.1 / self.scale);
        let root = self.elems[&self.root].node;
        let Ui { tree, elems, fonts, .. } = self;
        let _ = tree.compute_layout_with_measure(
            root,
            Size { width: AvailableSpace::Definite(w), height: AvailableSpace::Definite(h) },
            |input, _node, ctx, _style| {
                let Some(id) = ctx.copied() else { return LayoutOutput::HIDDEN };
                let Some(e) = elems.get(&id) else { return LayoutOutput::HIDDEN };
                let kw = input.known_dimensions.width;
                match &e.kind {
                    Kind::Box | Kind::Shader { .. } => LayoutOutput::from_outer_size(Size { width: kw.unwrap_or(0.0), height: input.known_dimensions.height.unwrap_or(0.0) }),
                    Kind::Text { spans, style, .. } => {
                        let avail = match input.available_space.width {
                            AvailableSpace::Definite(v) => Some(v),
                            AvailableSpace::MinContent => Some(0.0),
                            AvailableSpace::MaxContent => None,
                        };
                        let limit = kw.or(avail);
                        let glides = style.glide != Glide::No;
                        let laid = fonts.layout(spans, style, if (style.wrap || style.ellipsis) && !glides { limit } else { None });
                        // (text that is cut with … can shrink to nothing)
                        let width = kw.unwrap_or(if (glides || style.ellipsis && !style.wrap) && input.available_space.width == AvailableSpace::MinContent { 0.0 } else { laid.width.ceil() });
                        LayoutOutput::from_outer_size(Size { width, height: input.known_dimensions.height.unwrap_or(laid.height.ceil()) })
                    }
                    Kind::Input(i) => {
                        let width = kw.unwrap_or(INPUT_WIDTH);
                        LayoutOutput::from_outer_size(Size { width, height: input.known_dimensions.height.unwrap_or_else(|| i.height(fonts, width).ceil()) })
                    }
                    Kind::Icon { family, name, size, tight, .. } => LayoutOutput::from_outer_size(Size { width: kw.unwrap_or_else(|| {
                        let drawn = if *tight { fonts.icon(family.as_deref(), name, *size) } else { None };
                        drawn.map_or(*size, |(_, ink, _)| ink[2] - ink[0])
                    }), height: input.known_dimensions.height.unwrap_or(*size) }),
                    // pictures and shapes have a size of their own (in units: a picture's pixels,
                    // a shape's view box), and keep its shape when only one side is given
                    Kind::Image { .. } | Kind::Shape { .. } => {
                        let (nw, nh) = match &e.kind {
                            Kind::Image { pixels: Some(p), sprite, .. } => sprite.size(p),
                            Kind::Shape { view_box, .. } => (view_box[2], view_box[3]),
                            _ => (0.0, 0.0),
                        };
                        let kh = input.known_dimensions.height;
                        let (w, h) = match (kw, kh) {
                            (Some(w), Some(h)) => (w, h),
                            (Some(w), None) if nw > 0.0 => (w, w * nh / nw),
                            (None, Some(h)) if nh > 0.0 => (h * nw / nh, h),
                            (w, h) => (w.unwrap_or(nw), h.unwrap_or(nh)),
                        };
                        LayoutOutput::from_outer_size(Size { width: w, height: h })
                    }
                }
            },
        );
    }

    /// the sizes on their way are only those of absolutely placed boxes, and nothing else
    /// changed: then nothing but what's in them can be elsewhere (such a box doesn't move what's
    /// beside it or the box it's in), and only they are walked. The outermost of them
    pub(in crate::ui) fn only_placed(&self, other: bool, changed: &[Id]) -> Option<Vec<Id>> {
        let mut all: Vec<Id> = self.sizers.iter().copied().chain(changed.iter().copied().filter(|i| self.elems.contains_key(i))).collect();
        all.sort();
        all.dedup();
        if other || all.is_empty() {
            return None;
        }
        let placed = |i: &Id| self.elems.get(i).is_some_and(|e| e.style.position == Position::Absolute && e.popup.is_none());
        if !all.iter().all(placed) {
            return None;
        }
        Some(all.iter().copied().filter(|i| !all.iter().any(|o| o != i && self.is_inside(*i, *o))).collect())
    }

    /// where these elements' parents are in the window, as taffy has it
    pub(in crate::ui) fn parents_at(&self, ids: &[Id]) -> Vec<(Id, f32, f32)> {
        ids.iter()
            .map(|id| {
                let (mut x, mut y) = (0.0, 0.0);
                let mut at = self.elems.get(id).and_then(|e| e.parent);
                while let Some(e) = at.and_then(|p| self.elems.get(&p)) {
                    if let Ok(l) = self.tree.layout(e.node) {
                        (x, y) = (x + l.location.x, y + l.location.y);
                    }
                    at = e.parent;
                }
                (*id, x, y)
            })
            .collect()
    }

    /// the boxes that scroll that these are in: what's in them may reach further now
    pub(in crate::ui) fn scrolling_around(&mut self, ids: &[Id]) -> Vec<(Id, [f32; 2])> {
        let mut boxes: Vec<Id> = vec![];
        for id in ids {
            let mut at = self.elems.get(id).and_then(|e| e.parent);
            while let Some(p) = at {
                let Some(e) = self.elems.get(&p) else { break };
                if e.scroll.is_some() && !boxes.contains(&p) {
                    boxes.push(p);
                }
                at = e.parent;
            }
        }
        let from = self.parents_at(&boxes);
        let mut out = vec![];
        for (id, x, y) in from {
            let Some(e) = self.elems.get(&id) else { continue };
            let Ok(l) = self.tree.layout(e.node) else { continue };
            let (l, ..) = rounded(l, x, y, round(x), round(y));
            out.push((id, [l.scroll_width().round(), l.scroll_height().round()]));
        }
        out
    }

    /// positions, and text laid out at its final width; whether anything is drawn differently
    /// now. `only`: these elements and what's in them (see `only_placed`)
    pub(super) fn take_layout(&mut self, only: Option<&[Id]>) -> bool {
        let mut scrolls = only.map(|o| self.scrolling_around(o)).unwrap_or_default();
        let mut moved = false;
        let whole = only.is_none();
        // where things will be, for what's on no way of its own: where they are. With nothing on
        // its way, that's everything; it stays so for what a box that moves by itself leaves
        // alone (see `only_placed`). (What's in a moving box has its `rest` from `move_sizes`)
        let (moving, still): (Vec<Id>, Vec<Id>) = match only {
            Some(o) => o.iter().partition(|i| self.sizers.contains(i)),
            None if self.sizing() => (vec![self.root], vec![]),
            None => (vec![], vec![self.root]),
        };
        let now = Instant::now();
        let glides = !self.sizing() && self.laid_in == (self.window.0, self.window.1, self.scale);
        let groups = [(self.parents_at(&moving), false), (self.parents_at(&still), true)];
        let Ui { elems, fonts, tree, .. } = self;
        let mut take = |id: Id, e: &mut Elem, l: Layout, rest: bool| {
            let local = [l.location.x, l.location.y, l.size.width, l.size.height];
            let inset_l = l.padding.left + l.border.left;
            let inset_t = l.padding.top + l.border.top;
            let content = [inset_l, inset_t, (l.size.width - inset_l - l.padding.right - l.border.right).max(0.0), (l.size.height - inset_t - l.padding.bottom - l.border.bottom).max(0.0)];
            // (a popup has its place from place_popups, only its size from the layout)
            let local = if e.popup.is_some() { [e.local[0], e.local[1], local[2], local[3]] } else { local };
            moved |= e.local != local || e.content != content;
            let was = std::mem::replace(&mut e.local, local);
            // (not where the window or something in it is changing its size: it goes along with that)
            if e.sized && glides && e.placed_in == e.parent && e.popup.is_none() {
                glide_from(e, was, now);
            }
            e.placed_in = e.parent;
            e.content = content;
            if rest && !e.moving() {
                e.rest = local;
            }
            // (the rest of the window is as it was, shown or not)
            if whole {
                e.sized = false;
            }
            if e.scroll.is_some() {
                scrolls.push((id, [l.scroll_width().round(), l.scroll_height().round()]));
            }
            match &mut e.kind {
                Kind::Text { spans, style, laid } => {
                    // (aligned text needs the width it aligns in)
                    let limit = if style.wrap || style.ellipsis || style.align != 0 { Some(content[2]) } else { None };
                    if std::mem::take(&mut e.stale) || limit != e.laid_for {
                        // (what glides is one line, as long as it is; where it fits, it's aligned as any)
                        let line = (style.glide != Glide::No).then(|| fonts.layout(spans, &TextStyle { align: 0, ..style.clone() }, None)).filter(|l| l.width > content[2]);
                        *laid = Arc::new(line.unwrap_or_else(|| fonts.layout(spans, style, limit)));
                        e.laid_for = limit;
                        moved = true;
                    }
                }
                Kind::Icon { .. } if !e.stale => {}
                Kind::Icon { family, name, size, drawn, .. } => {
                    e.stale = false;
                    *drawn = fonts.icon(family.as_deref(), name, *size).map(|(r, ink, _)| Arc::new((r, ink)));
                    moved = true;
                }
                Kind::Input(i) => {
                    i.shape(fonts, content[2], e.is_focused);
                    moved |= std::mem::take(&mut e.stale) || e.is_focused;
                }
                Kind::Box | Kind::Image { .. } | Kind::Shape { .. } | Kind::Shader { .. } => {}
            }
        };
        for (from, rest) in groups {
            each_rounded_in(tree, elems, from, |id, e, l| take(id, e, l, rest));
        }
        let mut shown = if whole { vec![self.root] } else { vec![] };
        shown.extend(self.layers.iter().filter_map(|l| l.root).filter(|_| whole));
        while let Some(id) = shown.pop() {
            let Some(e) = self.elems.get_mut(&id).filter(|e| e.visible) else { continue };
            e.sized = true;
            shown.extend(&e.children);
        }
        // (no further than the content goes now; a hidden box keeps its place)
        let still = !self.sizing();
        for (id, max) in scrolls {
            if !self.laid_out(id) {
                continue;
            }
            if let Some(s) = self.elems.get_mut(&id).and_then(|e| e.scroll.as_mut()) {
                moved |= s.max != max;
                s.max = max;
                if still {
                    s.rest_max = max;
                }
                let now = Instant::now();
                let motion = s.pos.motion.filter(|_| !s.pos.done(now));
                s.go(s.to, motion, true, now);
            }
        }
        moved
    }

    /// an element's rectangle in the window (units), with its offsets and as far as it's
    /// scrolled at the moment, but not its scale
    pub fn absolute(&self, id: Id) -> Option<[f32; 4]> {
        let now = Instant::now();
        let e = self.elems.get(&id)?;
        let mut r = [e.local[0] + e.anim.offset_x.rest(), e.local[1] + e.anim.offset_y.rest(), e.local[2], e.local[3]];
        let mut p = e.parent;
        while let Some(pi) = p {
            let pe = self.elems.get(&pi)?;
            let by = pe.scroll.as_ref().map_or([0.0; 2], |s| s.at(now));
            r[0] += pe.local[0] + pe.anim.offset_x.rest() - by[0];
            r[1] += pe.local[1] + pe.anim.offset_y.rest() - by[1];
            p = pe.parent;
        }
        Some(r)
    }

    /// where an element is once the sizes have arrived (a popup has its place from elsewhere)
    pub(super) fn at_rest(&self, e: &Elem) -> [f32; 4] {
        if self.sizing() && e.popup.is_none() { e.rest } else { e.local }
    }

    /// works out how far an element's drawing reaches (see `Reach`), and what's in it
    /// works out how far everything reaches, if anything changed since: for a picture, and so
    /// that looking for what's under the pointer can skip what doesn't reach it
    pub fn fresh_reach(&mut self) {
        if !self.reach_fresh {
            self.measure(self.root, Instant::now());
            self.reach_fresh = true;
        }
    }

    pub(super) fn measure(&mut self, id: Id, now: Instant) -> Reach {
        let Some(e) = self.elems.get(&id) else { return NOWHERE };
        let a = &e.anim;
        let hidden = !e.visible || (a.opacity.to <= 0.0 && a.opacity.motion.is_none());
        let clip = e.clip || e.scroll.is_some();
        let (w, h) = (e.local[2] + a.place.span(2, now).1.max(0.0), e.local[3] + a.place.span(3, now).1.max(0.0));
        let grow = |r: [f32; 4], x: f32, y: f32| [r[0] - x, r[1] - y, r[2] + x, r[3] + y];
        let far = |v: &Anim<[f32; 4]>, i: usize| { let s = v.span(i, now); s.0.abs().max(s.1.abs()) };
        // its own drawing, from its top left corner
        let mut own = match &e.kind {
            Kind::Box | Kind::Image { .. } | Kind::Shader { .. } | Kind::Input(_) => Some([0.0, 0.0, w, h]),
            // (letters can hang out of their line, and text that isn't cut out of its box)
            Kind::Text { style, .. } if e.gliding.is_some() => Some(grow([0.0, 0.0, w, h], style.size, style.size)),
            Kind::Text { style, laid, .. } => {
                let out = style.size + e.outline.as_ref().map_or(0.0, |o| o.0);
                Some(grow([0.0, 0.0, w.max(e.content[0] + laid.width), h.max(e.content[1] + laid.height)], out, out))
            }
            Kind::Icon { size, .. } => Some(grow([0.0, 0.0, w, h], *size, *size)),
            // (a path may leave its view box)
            Kind::Shape { .. } => None,
        };
        // (a blur reaches three deviations, each half its radius)
        if a.shadow_color.span(3, now).1 > 0.0 {
            let s = [0, 1, 2, 3].map(|i| far(&a.shadow, i));
            let out = s[2] * 1.5 + s[3];
            own = own.map(|r| grow(r, out + s[0], out + s[1]));
        }
        let mut after = [far(&a.blur, 0) * 1.5, far(&a.blur, 1) * 1.5];
        if a.drop_color.span(3, now).1 > 0.0 {
            let d = [0, 1, 2].map(|i| far(&a.drop, i));
            after = [after[0] + d[2] * 1.5 + d[0], after[1] + d[2] * 1.5 + d[1]];
        }
        // (anywhere it can be while it moves; its box as it is counts too, as that's what the
        // pointer goes by)
        let more = |s: (f32, f32), i: usize| { let p = a.place.span(i, now); (s.0 + p.0, s.1 + p.1) };
        let (dx, dy) = (more(a.offset_x.span(0, now), 0), more(a.offset_y.span(0, now), 1));
        let (sx, sy, turn) = (a.scale.span(0, now), a.scale.span(1, now), a.rotate.span(0, now));
        let about = [w * e.origin[0], h * e.origin[1]];
        let at = [e.local[0], e.local[1]];
        let placed = move |r: [f32; 4]| {
            let side = |lo: f32, hi: f32, o: f32, s: (f32, f32)| {
                let all = [lo, hi, o + (lo - o) * s.0, o + (lo - o) * s.1, o + (hi - o) * s.0, o + (hi - o) * s.1];
                (all.iter().copied().fold(f32::MAX, f32::min), all.iter().copied().fold(f32::MIN, f32::max))
            };
            let ((l, r), (t, b)) = (side(r[0], r[2], about[0], sx), side(r[1], r[3], about[1], sy));
            let mut at_most = [l, t, r, b];
            if turn != (0.0, 0.0) {
                let d = (l - about[0]).abs().max((r - about[0]).abs()).hypot((t - about[1]).abs().max((b - about[1]).abs()));
                at_most = [about[0] - d, about[1] - d, about[0] + d, about[1] + d];
            }
            [at_most[0] + at[0] + dx.0, at_most[1] + at[1] + dy.0, at_most[2] + at[0] + dx.1, at_most[3] + at[1] + dy.1]
        };
        if !hidden {
            // (by place, not a copy of the list: this runs for every element in every picture)
            for i in 0.. {
                let Some(c) = self.elems.get(&id).and_then(|e| e.children.get(i)).copied() else { break };
                let r = self.measure(c, now);
                if !clip {
                    own = match (own, r) {
                        (Some(o), Some(r)) => Some([o[0].min(r[0]), o[1].min(r[1]), o[2].max(r[2]), o[3].max(r[3])]),
                        _ => None,
                    };
                }
            }
        }
        let reach = if hidden {
            NOWHERE
        } else {
            own.map(|r| if r[0] > r[2] { r } else { placed(grow(r, after[0], after[1])) })
        };
        self.elems.get_mut(&id).unwrap().reach = reach;
        reach
    }
}

/// rounds to the nearest whole number, halves up: `(v + 0.5).floor()` without a call into libm
/// (floor is one on x86-64 without SSE4.1, and a layout rounds each element's edges)
fn round(v: f32) -> f32 {
    let v = v + 0.5;
    // (from 2^23 on every float is whole; NaN stays NaN)
    if v.is_nan() || v.abs() >= 8_388_608.0 {
        return v;
    }
    let t = v as i32 as f32;
    if t > v { t - 1.0 } else { t }
}

/// visits these elements and what's in them (the root: every element in the window), each
/// given with where its parent is in the window as taffy has it, with what taffy worked out for
/// it, in whole units: edges that touch still do. (Taffy can do this itself, but it goes by lists
/// of the absolutely placed children that it doesn't always renew: once the only child of a box,
/// or one in a hidden box, was removed, it looked for what's gone and panicked.)
pub(in crate::ui) fn each_rounded_in(tree: &TaffyTree<Id>, elems: &mut IdMap<Box<Elem>>, from: Vec<(Id, f32, f32)>, mut each: impl FnMut(Id, &mut Elem, Layout)) {
    // (with where the parent is, as taffy has it and rounded)
    let mut todo: Vec<(Id, f32, f32, f32, f32)> = from.into_iter().map(|(id, x, y)| (id, x, y, round(x), round(y))).collect();
    while let Some((id, px, py, rpx, rpy)) = todo.pop() {
        let Some(e) = elems.get_mut(&id) else { continue };
        let Ok(l) = tree.layout(e.node) else { continue };
        let (r, x, y, rx, ry) = rounded(l, px, py, rpx, rpy);
        todo.extend(e.children.iter().map(|c| (*c, x, y, rx, ry)));
        each(id, e, r);
    }
}

/// a layout in whole units, for a parent at (px, py) in the window, rounded (rpx, rpy); and where
/// it is itself, as taffy has it and rounded
fn rounded(l: &Layout, px: f32, py: f32, rpx: f32, rpy: f32) -> (Layout, f32, f32, f32, f32) {
    {
        let (x, y) = (px + l.location.x, py + l.location.y);
        let (right, bottom) = (x + l.size.width, y + l.size.height);
        let (rx, ry, rr, rb) = (round(x), round(y), round(right), round(bottom));
        let mut r = *l;
        r.location = taffy::Point { x: rx - rpx, y: ry - rpy };
        r.size = Size { width: rr - rx, height: rb - ry };
        let edges = |e: taffy::Rect<f32>| taffy::Rect {
            left: round(x + e.left) - rx,
            right: rr - round(right - e.right),
            top: round(y + e.top) - ry,
            bottom: rb - round(bottom - e.bottom),
        };
        r.border = edges(l.border);
        r.padding = edges(l.padding);
        let o = l.scrollable_overflow_rect.rect();
        let edge = |from: f32, v: f32| {
            let n = round(from + v) - round(from);
            if n == 0.0 { n.copysign(v) } else { n }
        };
        r.scrollable_overflow_rect = taffy::tree::ScrollableOverflow::new(
            taffy::Rect { left: edge(x, o.left), right: edge(x, o.right), top: edge(y, o.top), bottom: edge(y, o.bottom) },
            l.scrollable_overflow_rect.is_reversed(),
        );
        (r, x, y, rx, ry)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn rounds_as_floor_does() {
        for i in -40_000..40_000 {
            let v = i as f32 * 0.37 + 0.125;
            assert_eq!(super::round(v), (v + 0.5).floor(), "{v}");
        }
        for v in [0.5, -0.5, 1.5, -1.5, 1e9, -1e9, f32::MAX, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(super::round(v), (v + 0.5).floor(), "{v}");
        }
        assert!(super::round(f32::NAN).is_nan());
    }
}

