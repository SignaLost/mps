//! Widths and heights on their way to a new one. What's beside them moves along and text wraps
//! anew, so unlike the other animations these are laid out again for every frame: the drawing
//! thread says when the next one is due (`Msg::Step`).
//!
//! The end of the way is whatever a layout gives the new size ("auto" and "50%" too); it's
//! worked out first, and again when something else changes meanwhile.
//!
//! The insets of an absolutely placed box (left, right, top, bottom) move the same way, in
//! pixels from the parent's inner edges, where the box is now to where a layout puts it.

use crate::ui::look::anim::{Anim, Motion};
use crate::ui::{Id, Ui};
use std::time::{Duration, Instant};
use taffy::prelude::*;

/// one of an element's two sizes, on its way
pub struct Sizing {
    anim: Anim<f32>,
    motion: Motion,
    /// `anim` goes to where it has to (a layout has told)
    known: bool,
    /// where it is in the layout that's being made
    at: f32,
    /// its content keeps its own size meanwhile, and is cut off or hangs out rather than
    /// squeezed: the way goes from or to the size of the content
    loose: bool,
}

/// the insets' names, in the order of `Elem::placing`
pub const INSETS: [&str; 4] = ["left", "right", "top", "bottom"];

fn sides(r: &taffy::Rect<LengthPercentageAuto>) -> [LengthPercentageAuto; 4] {
    [r.left, r.right, r.top, r.bottom]
}

fn side(r: &mut taffy::Rect<LengthPercentageAuto>, i: usize) -> &mut LengthPercentageAuto {
    match i {
        0 => &mut r.left,
        1 => &mut r.right,
        2 => &mut r.top,
        _ => &mut r.bottom,
    }
}

/// without a word from the drawing thread (a hidden window), sizes move on by themselves
const SILENCE: Duration = Duration::from_millis(50);

impl crate::ui::Elem {
    /// a size or an inset is on its way
    pub(in crate::ui) fn moving(&self) -> bool {
        self.sizing.iter().any(Option::is_some) || self.placing.is_some()
    }

    fn ways(&self) -> impl Iterator<Item = &Sizing> {
        self.sizing.iter().chain(self.placing.iter().flat_map(|p| p.iter())).flatten()
    }
}

impl Ui {
    /// something's size is on its way
    pub fn sizing(&self) -> bool {
        !self.sizers.is_empty()
    }

    /// a size or the scale is on its way: there's a layout for every frame
    pub fn moving_now(&self) -> bool {
        self.sizing() || self.scaling.is_some()
    }

    /// when they're due by themselves
    pub fn step_due(&self) -> Option<Instant> {
        self.moving_now().then(|| self.stepped + SILENCE)
    }

    /// the sizes for a frame that's drawn at `at`
    pub fn step(&mut self, at: Instant) {
        self.stepped = Instant::now();
        if self.moving_now() {
            self.step_at = self.step_at.max(at);
            self.sizes_due = true;
        }
    }

    /// (never back to before the last step, which may have been for a moment to come)
    pub(in crate::ui) fn size_clock(&self) -> Instant {
        self.step_at.max(Instant::now())
    }

    /// how long until an element's sizes have arrived (after a layout)
    pub fn sizes_arrive(&self, id: Id) -> Duration {
        let now = Instant::now();
        let mut t = Duration::ZERO;
        for s in self.elems.get(&id).iter().flat_map(|e| e.sizing.iter().chain(e.placing.iter().flat_map(|p| p.iter())).flatten()) {
            while !s.anim.done(now + t) && t < Duration::from_secs(30) {
                t += Duration::from_millis(5);
            }
        }
        t
    }

    /// an element's style or state may ask for another size: at once, or with its transition
    /// (from where it is, if that's known). True: its style has to be given to taffy again
    pub(in crate::ui) fn aim_size(&mut self, id: Id, instant: bool) -> bool {
        let Some(e) = self.elems.get_mut(&id) else { return false };
        let mut changed = false;
        let mut leaves = vec![];
        for (a, name) in ["width", "height"].into_iter().enumerate() {
            let to = e.state_size[a].unwrap_or(if a == 0 { e.style.size.width } else { e.style.size.height });
            let was = std::mem::replace(&mut e.aimed[a], to);
            if was == to && !(instant && e.sizing[a].is_some()) {
                continue;
            }
            changed = true;
            let loose = was.is_auto() || to.is_auto();
            if was.is_auto() && e.sizing[a].is_none() {
                leaves.push(a);
            }
            let motion = if instant { None } else { e.transitions.get(name) };
            e.sizing[a] = match (motion, e.sizing[a].take()) {
                (None, _) => None,
                (Some(motion), Some(s)) => Some(Sizing { motion, known: false, loose: loose || s.loose, ..s }),
                (Some(motion), None) => {
                    let from = if e.sized { Some(e.local[2 + a]) } else { was.into_option() };
                    from.map(|from| {
                        let mut anim = Anim::still(from);
                        anim.fps = e.fps;
                        Sizing { anim, motion, known: false, at: from, loose }
                    })
                }
            };
        }
        if e.sizing.iter().any(Option::is_some) {
            if !self.moving_now() {
                self.stepped = Instant::now();
            }
            self.sizers.insert(id);
        }
        // (what's in it keeps the size it had)
        for a in leaves {
            let Some(e) = self.elems.get(&id) else { break };
            let known = e.sized;
            for c in e.children.clone() {
                if let Some(c) = self.elems.get_mut(&c) {
                    c.held[a] = known.then_some(c.local[2 + a]);
                }
            }
        }
        changed
    }

    /// where an absolutely placed element is in the last layout, as insets (`INSETS`'s order):
    /// from its parent's padding box to its margin box, as taffy places it
    fn insets_now(&self, id: Id) -> Option<[f32; 4]> {
        let e = self.elems.get(&id)?;
        let l = self.tree.layout(e.node).ok()?;
        let p = self.tree.layout(self.elems.get(&e.parent?)?.node).ok()?;
        let (x, y) = (l.location.x - p.border.left - l.margin.left, l.location.y - p.border.top - l.margin.top);
        let right = p.size.width - p.border.right - (l.location.x + l.size.width) - l.margin.right;
        let bottom = p.size.height - p.border.bottom - (l.location.y + l.size.height) - l.margin.bottom;
        Some([x, right, y, bottom])
    }

    /// an element's insets may have changed: they move with their transitions (`top`, ...,
    /// or `inset` for all four; never `all`), if it's absolutely placed and was in the last
    /// layout. True: its style has to be given to taffy again
    pub(in crate::ui) fn aim_insets(&mut self, id: Id) -> bool {
        let Some(e) = self.elems.get(&id) else { return false };
        let to = sides(&e.style.inset);
        if to == e.aimed_inset {
            return false;
        }
        let absolute = e.style.position == Position::Absolute && e.sized;
        let now = if absolute { self.insets_now(id) } else { None };
        let e = self.elems.get_mut(&id).unwrap();
        let was = std::mem::replace(&mut e.aimed_inset, to);
        let mut changed = false;
        for (i, name) in INSETS.into_iter().enumerate() {
            if was[i] == to[i] {
                continue;
            }
            let motion = now.and_then(|_| e.transitions.inset(name));
            let had = e.placing.as_mut().and_then(|p| p[i].take());
            changed |= had.is_some();
            let s = match (motion, had) {
                (None, _) => None,
                (Some(motion), Some(s)) => Some(Sizing { motion, known: false, ..s }),
                (Some(motion), None) => now.map(|n| {
                    let mut anim = Anim::still(n[i]);
                    anim.fps = e.fps;
                    Sizing { anim, motion, known: false, at: n[i], loose: false }
                }),
            };
            if let Some(s) = s {
                e.placing.get_or_insert_default()[i] = Some(s);
                changed = true;
            }
        }
        if e.placing.as_ref().is_some_and(|p| p.iter().all(Option::is_none)) {
            e.placing = None;
        }
        if e.placing.is_some() {
            if !self.moving_now() {
                self.stepped = Instant::now();
            }
            self.sizers.insert(id);
        }
        changed
    }

    /// what's different about an element's style while sizes are on their way
    pub(in crate::ui) fn sizing_style(&self, id: Id, st: &mut Style) {
        let Some(e) = self.elems.get(&id) else { return };
        (st.size.width, st.size.height) = (e.aimed[0], e.aimed[1]);
        if self.bare || self.sizers.is_empty() {
            return;
        }
        let parent = e.parent.and_then(|p| self.elems.get(&p));
        let along = parent.map(|p| matches!(p.style.flex_direction, FlexDirection::Column | FlexDirection::ColumnReverse) as usize);
        for a in 0..2 {
            if !parent.is_some_and(|p| p.sizing[a].as_ref().is_some_and(|s| s.known && s.loose)) {
                continue;
            }
            if along == Some(a) && !e.raw.contains_key("shrink") {
                st.flex_shrink = 0.0;
            }
            if let Some(held) = e.held[a].filter(|_| e.aimed[a].into_option().is_none()) {
                *(if a == 0 { &mut st.size.width } else { &mut st.size.height }) = Dimension::length(held);
            }
        }
        for (i, s) in e.placing.iter().flat_map(|p| p.iter()).enumerate() {
            if let Some(s) = s.as_ref().filter(|s| s.known) {
                *side(&mut st.inset, i) = LengthPercentageAuto::length(s.at);
            }
        }
        for (a, s) in e.sizing.iter().enumerate() {
            let Some(s) = s.as_ref().filter(|s| s.known) else { continue };
            let at = s.at.max(0.0);
            if a == 0 {
                (st.size.width, st.min_size.width, st.max_size.width) = (Dimension::length(at), LengthPercentageAuto::length(0.0), LengthPercentageAuto::auto());
            } else {
                (st.size.height, st.min_size.height, st.max_size.height) = (Dimension::length(at), LengthPercentageAuto::length(0.0), LengthPercentageAuto::auto());
            }
            // (it's exactly that size: neither a share of the free room nor squeezed)
            if along == Some(a) {
                (st.flex_grow, st.flex_shrink, st.flex_basis) = (0.0, 0.0, Dimension::auto());
            }
        }
    }

    fn give_size(&mut self, id: Id) {
        self.give_style(id);
        for c in self.elems.get(&id).map(|e| e.children.clone()).unwrap_or_default() {
            self.give_style(c);
        }
    }

    /// before a layout: puts every size on its way where it is now. `other`: more than these
    /// changed, so they may have to go elsewhere. `only`: nothing outside these can (see
    /// `only_placed`)
    pub(in crate::ui) fn move_sizes(&mut self, other: bool, only: Option<&[Id]>) {
        if self.sizers.is_empty() {
            return;
        }
        let now = self.size_clock();
        let mut ids: Vec<Id> = std::mem::take(&mut self.sizers).into_iter().filter(|i| self.elems.contains_key(i)).collect();
        // (what isn't shown is there at once)
        for id in &ids {
            if !self.laid_out(*id) {
                let e = self.elems.get_mut(id).unwrap();
                (e.sizing, e.placing) = ([None, None], None);
                self.give_size(*id);
            }
        }
        ids.retain(|i| self.elems[i].moving());
        self.sizers = ids.iter().copied().collect();
        if ids.is_empty() {
            return;
        }
        if other || ids.iter().any(|i| self.elems[i].ways().any(|s| !s.known)) {
            // where they go: a layout as if they were there
            self.bare = true;
            for id in &ids {
                self.give_size(*id);
            }
            self.compute();
            self.bare = false;
            // (the rest stays where it is: `rest` is `local` there)
            let around = only.map(|o| self.scrolling_around(o)).unwrap_or_default();
            for (id, max) in around {
                if let Some(s) = self.elems.get_mut(&id).and_then(|e| e.scroll.as_mut()) {
                    s.rest_max = max;
                }
            }
            let from = match only {
                Some(o) => self.parents_at(o),
                None => vec![(self.root, 0.0, 0.0)],
            };
            let Ui { tree, elems, .. } = self;
            crate::ui::layout::each_rounded_in(tree, elems, from, |_, e, l| {
                e.rest = [l.location.x, l.location.y, l.size.width, l.size.height];
                let to = [l.size.width, l.size.height];
                if let Some(s) = &mut e.scroll {
                    s.rest_max = [l.scroll_width().round(), l.scroll_height().round()];
                }
                for (a, s) in e.sizing.iter_mut().enumerate() {
                    if let Some(s) = s {
                        s.anim.retarget(to[a], Some(s.motion), now);
                        s.known = true;
                    }
                }
            });
            for id in &ids {
                let Some(to) = self.elems[id].placing.is_some().then(|| self.insets_now(*id)).flatten() else { continue };
                for (i, s) in self.elems.get_mut(id).unwrap().placing.iter_mut().flat_map(|p| p.iter_mut()).enumerate() {
                    if let Some(s) = s {
                        s.anim.retarget(to[i], Some(s.motion), now);
                        s.known = true;
                    }
                }
            }
            // (what's in a box that goes to the size of its content has that size already)
            for id in &ids {
                let e = &self.elems[id];
                for a in (0..2).filter(|a| e.sizing[*a].is_some() && e.aimed[*a].is_auto()).collect::<Vec<_>>() {
                    for c in self.elems[id].children.clone() {
                        if let Some(c) = self.elems.get_mut(&c) {
                            c.held[a] = Some(c.rest[2 + a]);
                        }
                    }
                }
            }
        }
        for id in &ids {
            let e = self.elems.get_mut(id).unwrap();
            for s in e.sizing.iter_mut().chain(e.placing.iter_mut().flat_map(|p| p.iter_mut())) {
                match s {
                    Some(x) if x.anim.done(now) => *s = None,
                    Some(x) => x.at = x.anim.value(now),
                    None => {}
                }
            }
            if e.placing.as_ref().is_some_and(|p| p.iter().all(Option::is_none)) {
                e.placing = None;
            }
        }
        for id in &ids {
            self.give_size(*id);
        }
        self.sizers.retain(|i| self.elems[i].moving());
    }
}

#[cfg(test)]
mod tests {
    use crate::ui::look::anim::Ease;
    use crate::ui::{Kind, Visual};
    use super::*;

    const SECOND: Motion = Motion::Ease { duration: 1.0, ease: Ease::Linear, delay: 0.0 };

    fn boxed(ui: &mut Ui, parent: Id, w: Dimension, h: Dimension) -> Id {
        let b = ui.create(Kind::Box, 0);
        ui.set_style(b, |s| {
            s.size = Size { width: w, height: h };
            s.flex_direction = FlexDirection::Column;
        });
        ui.adopt(parent, b, None).unwrap();
        b
    }
    /// a column with a section of three 30-high rows (in a second), and something under it
    fn fold() -> (Ui, Id, Vec<Id>, Id) {
        let mut ui = Ui::new();
        ui.set_window(400.0, 400.0);
        let root = ui.root;
        let (px, auto) = (Dimension::length, Dimension::auto());
        let col = boxed(&mut ui, root, px(200.0), px(400.0));
        let section = boxed(&mut ui, col, auto, auto);
        let rows = (0..3).map(|_| boxed(&mut ui, section, auto, px(30.0))).collect();
        let below = boxed(&mut ui, col, auto, px(20.0));
        ui.elems.get_mut(&section).unwrap().transitions.all = Some(SECOND);
        ui.layout();
        (ui, section, rows, below)
    }
    fn height(ui: &mut Ui, id: Id, h: Dimension) {
        ui.set_style(id, |s| s.size.height = h);
        ui.layout();
    }
    /// `s` seconds after the sizes were last asked for
    fn after(ui: &mut Ui, id: Id, s: f32) {
        let start = ui.elems[&id].ways().next().unwrap().anim.start;
        ui.step(start + Duration::from_secs_f32(s));
        ui.layout();
    }
    fn near(a: f32, b: f32) {
        assert!((a - b).abs() <= 1.0, "{a} isn't {b}");
    }

    #[test]
    fn folds_and_unfolds() {
        let (mut ui, section, rows, below) = fold();
        assert_eq!(ui.elems[&below].local[1], 90.0);
        height(&mut ui, section, Dimension::length(0.0));
        near(ui.elems[&below].local[1], 90.0);
        after(&mut ui, section, 0.5);
        near(ui.elems[&below].local[1], 45.0);
        assert_eq!(ui.elems[&rows[2]].local, [0.0, 60.0, 200.0, 30.0]);
        after(&mut ui, section, 1.1);
        assert_eq!(ui.elems[&below].local[1], 0.0);
        assert!(!ui.sizing());
        height(&mut ui, section, Dimension::auto());
        near(ui.elems[&below].local[1], 0.0);
        after(&mut ui, section, 0.5);
        near(ui.elems[&below].local[1], 45.0);
        assert_eq!(ui.elems[&rows[2]].local[3], 30.0);
        after(&mut ui, section, 1.1);
        assert_eq!(ui.elems[&below].local[1], 90.0);
        assert!(!ui.sizing());
    }

    #[test]
    fn turns_around_where_it_is() {
        let (mut ui, section, _, below) = fold();
        height(&mut ui, section, Dimension::length(0.0));
        after(&mut ui, section, 0.5);
        height(&mut ui, section, Dimension::auto());
        near(ui.elems[&below].local[1], 45.0);
        after(&mut ui, section, 0.5);
        near(ui.elems[&below].local[1], 67.0);
    }

    #[test]
    fn goes_where_the_content_ends_now() {
        let (mut ui, section, _, below) = fold();
        height(&mut ui, section, Dimension::length(0.0));
        after(&mut ui, section, 1.1);
        height(&mut ui, section, Dimension::auto());
        after(&mut ui, section, 0.5);
        boxed(&mut ui, section, Dimension::auto(), Dimension::length(60.0));
        ui.layout();
        near(ui.elems[&below].local[1], 45.0);
        after(&mut ui, section, 1.1);
        assert_eq!(ui.elems[&below].local[1], 150.0);
    }

    #[test]
    fn hidden_is_there_at_once() {
        let (mut ui, section, _, below) = fold();
        ui.set_visible(section, false);
        height(&mut ui, section, Dimension::length(50.0));
        assert!(!ui.sizing());
        ui.set_visible(section, true);
        ui.layout();
        assert_eq!(ui.elems[&below].local[1], 50.0);
    }

    #[test]
    fn content_keeps_its_width() {
        let mut ui = Ui::new();
        ui.set_window(400.0, 400.0);
        let root = ui.root;
        let side = boxed(&mut ui, root, Dimension::auto(), Dimension::length(100.0));
        let inner = boxed(&mut ui, side, Dimension::auto(), Dimension::auto());
        boxed(&mut ui, inner, Dimension::length(120.0), Dimension::length(10.0));
        ui.elems.get_mut(&side).unwrap().transitions.all = Some(SECOND);
        ui.layout();
        ui.set_style(side, |s| s.size.width = Dimension::length(0.0));
        ui.layout();
        after(&mut ui, side, 0.5);
        near(ui.elems[&side].local[2], 60.0);
        assert_eq!(ui.elems[&inner].local[2], 120.0);
    }

    #[test]
    fn states_ask_for_sizes() {
        let (mut ui, section, _, below) = fold();
        ui.elems.get_mut(&section).unwrap().hover = Visual { size: [None, Some(Dimension::length(190.0))], ..Default::default() };
        ui.set_hovered(vec![section]);
        ui.layout();
        after(&mut ui, section, 0.5);
        near(ui.elems[&below].local[1], 140.0);
        ui.set_hovered(vec![]);
        ui.layout();
        after(&mut ui, section, 1.1);
        assert_eq!(ui.elems[&below].local[1], 90.0);
    }

    #[test]
    fn lists_go_to_what_is_unfolding() {
        let (mut ui, section, rows, _) = fold();
        let list = ui.elems[&section].parent.unwrap();
        ui.set_style(list, |s| s.size.height = Dimension::length(50.0));
        ui.set_scroll(list, [false, true]);
        ui.elems.get_mut(&section).unwrap().clip = true;
        ui.set_style(section, |s| s.size.height = Dimension::length(0.0));
        ui.layout();
        after(&mut ui, section, 1.1);
        ui.set_style(section, |s| s.size.height = Dimension::auto());
        let to = ui.scroll_place(list, rows[2], None, "end").unwrap();
        ui.scroll_to(list, to, Some(None));
        let at = |ui: &Ui| ui.elems[&list].scroll.as_ref().unwrap().at(Instant::now())[1];
        assert_eq!(at(&ui), 0.0);
        after(&mut ui, section, 0.5);
        near(at(&ui), 15.0);
        after(&mut ui, section, 1.1);
        assert_eq!(at(&ui), 40.0);
    }

    /// a 100x20 box placed at (10, 30) in a 400x400 parent with a border of 5, insets moving
    fn placed() -> (Ui, Id) {
        let mut ui = Ui::new();
        ui.set_window(400.0, 400.0);
        let root = ui.root;
        let parent = boxed(&mut ui, root, Dimension::length(400.0), Dimension::length(400.0));
        ui.set_style(parent, |s| s.border = taffy::Rect::length(5.0));
        let b = boxed(&mut ui, parent, Dimension::length(100.0), Dimension::length(20.0));
        ui.set_style(b, |s| {
            s.position = Position::Absolute;
            (s.inset.left, s.inset.top) = (LengthPercentageAuto::length(10.0), LengthPercentageAuto::length(30.0));
        });
        ui.elems.get_mut(&b).unwrap().transitions.each.insert("inset".into(), Some(SECOND));
        ui.layout();
        (ui, b)
    }

    #[test]
    fn insets_move() {
        let (mut ui, b) = placed();
        assert_eq!(ui.elems[&b].local, [15.0, 35.0, 100.0, 20.0]);
        ui.set_style(b, |s| s.inset.top = LengthPercentageAuto::length(130.0));
        ui.layout();
        near(ui.elems[&b].local[1], 35.0);
        // (where it'll be is known at once)
        assert_eq!(ui.at_rest(&ui.elems[&b])[1], 135.0);
        after(&mut ui, b, 0.5);
        near(ui.elems[&b].local[1], 85.0);
        after(&mut ui, b, 1.1);
        assert_eq!(ui.elems[&b].local[1], 135.0);
        assert!(!ui.sizing());
        assert!(ui.elems[&b].placing.is_none());
    }

    #[test]
    fn from_one_side_to_the_other() {
        let (mut ui, b) = placed();
        // (the right edge 40 from the parent's: x = 400 - 5 - 40 - 100)
        ui.set_style(b, |s| (s.inset.left, s.inset.right) = (LengthPercentageAuto::auto(), LengthPercentageAuto::length(40.0)));
        ui.layout();
        near(ui.elems[&b].local[0], 15.0);
        after(&mut ui, b, 0.5);
        near(ui.elems[&b].local[0], (15.0 + 255.0) / 2.0);
        assert_eq!(ui.elems[&b].local[2], 100.0);
        after(&mut ui, b, 1.1);
        assert_eq!(ui.elems[&b].local[0], 255.0);
    }

    #[test]
    fn both_sides_stretch_it() {
        let (mut ui, b) = placed();
        ui.set_style(b, |s| {
            s.size.height = Dimension::auto();
            s.inset.bottom = LengthPercentageAuto::length(300.0);
        });
        ui.layout();
        // (top 30, bottom 300: 60 high; bottom was where its 20 ended)
        after(&mut ui, b, 1.1);
        assert_eq!(ui.elems[&b].local[3], 60.0);
        ui.set_style(b, |s| (s.inset.top, s.inset.bottom) = (LengthPercentageAuto::length(70.0), LengthPercentageAuto::length(200.0)));
        ui.layout();
        after(&mut ui, b, 0.5);
        let l = ui.elems[&b].local;
        near(l[1], 5.0 + 50.0);
        near(l[3], 60.0 + (120.0 - 60.0) / 2.0);
    }

    #[test]
    fn only_named_insets_move() {
        let (mut ui, b) = placed();
        let e = ui.elems.get_mut(&b).unwrap();
        e.transitions.each.clear();
        e.transitions.all = Some(SECOND);
        ui.set_style(b, |s| s.inset.top = LengthPercentageAuto::length(130.0));
        ui.layout();
        assert_eq!(ui.elems[&b].local[1], 135.0);
        // (nor in a box that isn't absolutely placed)
        let (mut ui, b) = placed();
        ui.set_style(b, |s| (s.position, s.inset.top) = (Position::Relative, LengthPercentageAuto::length(0.0)));
        ui.layout();
        assert!(!ui.sizing());
    }

    #[test]
    fn the_scale_eases() {
        let (mut ui, b) = placed();
        let t0 = Instant::now();
        ui.set_scale(2.0, true);
        // (the size it'll have is known at once; the layout goes along frame by frame)
        assert_eq!(ui.size(), (200.0, 200.0));
        assert!(ui.moving_now());
        ui.step(t0 + Duration::from_millis(100));
        ui.layout();
        let mid = ui.scale;
        assert!(mid > 1.2 && mid < 2.0, "{mid}");
        assert!(ui.scale_moving());
        ui.step(t0 + Duration::from_millis(400));
        ui.layout();
        assert_eq!(ui.scale, 2.0);
        assert!(!ui.scale_moving() && !ui.moving_now());
        assert_eq!(ui.elems[&b].local[1], 35.0);
        // (at once while loading; motion "none" is the same, by `Amount::of`)
        ui.set_scale(1.0, false);
        assert_eq!((ui.scale, ui.moving_now()), (1.0, false));
    }

    /// a list in a scrolling box, with a 10-wide trail placed absolutely beside its rows
    fn trail() -> (Ui, Id, Id, Vec<Id>) {
        let mut ui = Ui::new();
        ui.set_window(400.0, 400.0);
        let root = ui.root;
        let list = boxed(&mut ui, root, Dimension::length(200.0), Dimension::length(100.0));
        ui.set_scroll(list, [false, true]);
        ui.set_style(list, |s| s.padding.left = LengthPercentage::length(5.0));
        let rows = (0..20).map(|_| boxed(&mut ui, list, Dimension::auto(), Dimension::length(30.0))).collect();
        let t = boxed(&mut ui, list, Dimension::length(10.0), Dimension::length(30.0));
        let lpa = LengthPercentageAuto::length;
        ui.set_style(t, |s| {
            s.position = Position::Absolute;
            (s.inset.left, s.inset.top) = (lpa(0.0), lpa(0.0));
        });
        ui.layout();
        (ui, list, t, rows)
    }

    #[test]
    fn a_placed_box_alone_is_laid_out() {
        let (mut ui, list, t, rows) = trail();
        assert_eq!(ui.elems[&t].local, [0.0, 0.0, 10.0, 30.0]);
        let lpa = LengthPercentageAuto::length;
        // (at once: only the trail is walked, and it's where a whole layout puts it)
        ui.set_style(t, |s| s.inset.top = lpa(60.0));
        assert!(!ui.layout_dirty && ui.placed == vec![t]);
        assert_eq!(ui.only_placed(false, &[t]), Some(vec![t]));
        ui.layout();
        assert_eq!(ui.elems[&t].local, [0.0, 60.0, 10.0, 30.0]);
        assert_eq!(ui.elems[&rows[3]].local, [5.0, 90.0, 195.0, 30.0]);
        // (the box it's in may scroll further now: as far as a whole layout says)
        let max = |ui: &Ui| ui.elems[&list].scroll.as_ref().unwrap().max[1];
        let before = max(&ui);
        ui.set_style(t, |s| s.inset.top = lpa(800.0));
        ui.layout();
        let (partial, far) = ([t, list, rows[5]].map(|i| ui.elems[&i].local), max(&ui));
        assert!(far > before, "{far}");
        ui.dirty_layout();
        ui.layout();
        assert_eq!(partial, [t, list, rows[5]].map(|i| ui.elems[&i].local));
        assert_eq!(far, max(&ui));
    }

    #[test]
    fn a_placed_box_moves_alone() {
        let (mut ui, list, t, rows) = trail();
        ui.elems.get_mut(&t).unwrap().transitions.each.insert("inset".into(), Some(SECOND));
        let lpa = LengthPercentageAuto::length;
        ui.set_style(t, |s| s.inset.top = lpa(300.0));
        ui.layout();
        after(&mut ui, t, 0.5);
        assert_eq!(ui.only_placed(false, &[]), Some(vec![t]));
        near(ui.elems[&t].local[1], 150.0);
        // (where things will be: the trail's end, and everything else where it is)
        assert_eq!(ui.at_rest(&ui.elems[&t])[1], 300.0);
        assert_eq!(ui.at_rest(&ui.elems[&rows[4]]), ui.elems[&rows[4]].local);
        assert_eq!(ui.at_rest(&ui.elems[&list]), ui.elems[&list].local);
        // (turned while it moves, and something else changes meanwhile)
        ui.set_style(t, |s| s.inset.top = lpa(0.0));
        ui.set_style(rows[0], |s| s.size.height = Dimension::length(40.0));
        ui.layout();
        assert_eq!(ui.elems[&rows[1]].local[1], 40.0);
        after(&mut ui, t, 1.1);
        assert_eq!(ui.elems[&t].local, [0.0, 0.0, 10.0, 30.0]);
        assert!(!ui.sizing());
    }

    /// a panel kept in the window by insets alone: as wide and high as it may be, never past
    /// the edges, and in the middle of what's left, at any interface size on the way
    #[test]
    fn panels_fit_by_insets() {
        for popup in [false, true] {
            panel_fits(popup);
        }
    }
    fn panel_fits(popup: bool) {
        let mut ui = Ui::new();
        ui.set_window(400.0, 400.0);
        let root = if popup { ui.add_layer("panels", 0, Some("subs-2"), None).unwrap() } else { ui.root };
        let panel = ui.create(Kind::Box, 0);
        if popup {
            ui.make_popup(panel);
        }
        ui.adopt(root, panel, None).unwrap();
        let lpa = LengthPercentageAuto::length;
        ui.set_style(panel, |s| {
            s.position = Position::Absolute;
            s.inset = taffy::Rect { left: lpa(20.0), right: lpa(20.0), top: lpa(10.0), bottom: lpa(50.0) };
            s.margin = taffy::Rect { left: LengthPercentageAuto::auto(), right: LengthPercentageAuto::auto(), top: LengthPercentageAuto::auto(), bottom: LengthPercentageAuto::auto() };
            s.max_size = Size { width: lpa(300.0), height: lpa(200.0) };
        });
        if popup {
            ui.layout();
            ui.open_popup(panel, [0.0; 2]).unwrap();
        }
        ui.layout();
        assert_eq!(ui.elems[&panel].local, [50.0, 80.0, 300.0, 200.0]);
        // (a larger interface: fewer units in the window)
        ui.set_scale(2.0, false);
        ui.layout();
        assert_eq!(ui.elems[&panel].local, [20.0, 10.0, 160.0, 140.0]);
    }

    #[test]
    fn popups_take_the_side_they_fit_in_the_end() {
        use crate::ui::layout::popup::{At, Side};
        let mut ui = Ui::new();
        ui.set_window(400.0, 400.0);
        let root = ui.add_layer("menus", 0, Some("subs-2"), None).unwrap();
        let anchor = boxed(&mut ui, root, Dimension::length(50.0), Dimension::length(20.0));
        ui.set_style(anchor, |s| s.margin.top = LengthPercentageAuto::length(300.0));
        let menu = ui.create(Kind::Box, 0);
        ui.make_popup(menu);
        let p = ui.popup_mut(menu).unwrap();
        (p.at, p.side, p.at_gap) = (At::Elem(anchor), Side::Bottom, 0.0);
        p.closed.size[1] = Some(Dimension::length(0.0));
        boxed(&mut ui, menu, Dimension::length(80.0), Dimension::length(200.0));
        ui.elems.get_mut(&menu).unwrap().transitions.all = Some(SECOND);
        ui.update_visual(menu, true);
        ui.adopt(root, menu, None).unwrap();
        ui.layout();
        ui.open_popup(menu, [0.0; 2]).unwrap();
        ui.layout();
        for s in [0.25, 0.5] {
            after(&mut ui, menu, s);
            let l = ui.elems[&menu].local;
            near(l[3], 200.0 * s);
            near(l[1], 300.0 - l[3]);
        }
        after(&mut ui, menu, 1.1);
        ui.close_popup(menu, None);
        ui.layout();
        after(&mut ui, menu, 0.5);
        let l = ui.elems[&menu].local;
        near(l[3], 100.0);
        near(l[1], 200.0);
    }
}
