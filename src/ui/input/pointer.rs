//! The pointer: what's under it, hovered and pressed.

use crate::ui::look::Visual;
use crate::ui::{Elem, Id, Ui};
use std::time::Instant;

impl Ui {
    pub fn hoverable(&self, e: &Elem) -> bool {
        match e.interactive {
            Some(v) => v,
            // (a box that scrolls takes the wheel)
            None => e.handlers > 0 || e.popup.is_some() || e.focusable || e.cursor.is_some() || e.scroll.is_some() || e.hover != Visual::default() || e.pressed != Visual::default(),
        }
    }

    /// the topmost element under a point (units) that takes the pointer, and the chain of
    /// its parents (innermost first)
    pub fn hit(&self, x: f32, y: f32) -> Vec<Id> {
        self.hit_by(x, y, &|_, e| self.hoverable(e))
    }

    /// the same, for elements that `takes` says take it
    pub fn hit_by(&self, x: f32, y: f32, takes: &dyn Fn(Id, &Elem) -> bool) -> Vec<Id> {
        let now = Instant::now();
        #[allow(clippy::too_many_arguments)]
        fn walk(ui: &Ui, id: Id, ox: f32, oy: f32, x: f32, y: f32, clip: Option<[f32; 4]>, now: Instant, takes: &dyn Fn(Id, &Elem) -> bool, best: &mut Option<Id>) {
            let Some(e) = ui.elems.get(&id) else { return };
            // (nothing of it reaches here; what a change since `fresh_reach` does isn't known)
            if ui.reach_fresh && e.reach.is_some_and(|r| x < ox + r[0] || y < oy + r[1] || x > ox + r[2] || y > oy + r[3]) {
                return;
            }
            if !e.visible || e.interactive == Some(false) || e.anim.opacity.rest() <= 0.01 || e.popup.as_ref().is_some_and(|p| !p.open) {
                return;
            }
            let r = [ox + e.local[0] + e.anim.offset_x.rest(), oy + e.local[1] + e.anim.offset_y.rest(), e.local[2], e.local[3]];
            let inside = |r: &[f32; 4]| x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3];
            if clip.is_some_and(|c| !inside(&c)) {
                return;
            }
            if inside(&r) && takes(id, e) {
                *best = Some(id);
            }
            let clip = if e.clip || e.scroll.is_some() { Some(r) } else { clip };
            // (what's under the pointer now, also halfway through scrolling)
            let by = e.scroll.as_ref().map_or([0.0; 2], |s| s.at(now));
            for c in &e.children {
                walk(ui, *c, r[0] - by[0], r[1] - by[1], x, y, clip, now, takes, best);
            }
        }
        let mut best = None;
        walk(self, self.root, 0.0, 0.0, x, y, None, now, takes, &mut best);
        let best = best.filter(|b| self.may_point(*b));
        let mut chain = vec![];
        let mut cur = best;
        while let Some(i) = cur {
            chain.push(i);
            cur = self.elems.get(&i).and_then(|e| e.parent);
        }
        chain
    }

    /// marks hover on a new chain; returns (left, entered)
    pub fn set_hovered(&mut self, chain: Vec<Id>) -> (Vec<Id>, Vec<Id>) {
        let left: Vec<Id> = self.hovered.iter().filter(|i| !chain.contains(i)).copied().collect();
        let entered: Vec<Id> = chain.iter().filter(|i| !self.hovered.contains(i)).copied().collect();
        for i in &left {
            if let Some(e) = self.elems.get_mut(i) {
                e.is_hovered = false;
            }
            self.update_visual(*i, false);
        }
        for i in &entered {
            if let Some(e) = self.elems.get_mut(i) {
                e.is_hovered = true;
            }
            self.update_visual(*i, false);
        }
        self.hovered = chain;
        if !left.is_empty() || !entered.is_empty() {
            self.glide_texts();
        }
        (left, entered)
    }

    pub fn set_pressed(&mut self, chain: Vec<Id>) {
        for i in std::mem::take(&mut self.pressed) {
            if let Some(e) = self.elems.get_mut(&i) {
                e.is_pressed = false;
            }
            self.update_visual(i, false);
        }
        for i in &chain {
            if let Some(e) = self.elems.get_mut(i) {
                e.is_pressed = true;
            }
            self.update_visual(*i, false);
        }
        self.pressed = chain;
    }
}
