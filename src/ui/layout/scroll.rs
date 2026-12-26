//! Scrolling: a box's position, animated by the drawing thread, and bringing what's needed into sight.

use crate::ui::look::anim::{Anim, Motion};
use crate::ui::{Id, Ui};
use std::time::Instant;
use taffy::Overflow;

/// how far what's in a box is scrolled
pub struct Scroll {
    /// which ways it scrolls: x, y
    pub axes: [bool; 2],
    /// where it's going (a touchpad's small steps add up here)
    pub to: [f32; 2],
    /// where it is on its way there, in whole units, so text at rest stays sharp
    /// (x, y in the first two)
    pub pos: Anim<[f32; 4]>,
    /// the furthest it goes (from the last layout), and once the sizes in it have arrived
    pub max: [f32; 2],
    pub(in crate::ui) rest_max: [f32; 2],
    /// units per click of the wheel
    pub step: f32,
    /// the pointer can pull it
    pub drag: bool,
    /// what its "scroll" handlers were told last: position, content, box
    pub told: [f32; 6],
}

/// units a wheel click scrolls, unless the plugin says otherwise
pub const SCROLL_STEP: f32 = 60.0;

/// how scrolling moves, unless the plugin says otherwise. (A spring: more clicks on the
/// way keep its speed instead of starting over.)
pub const SCROLL_MOTION: Motion = Motion::Spring { duration: 0.3, bounce: 0.0, delay: 0.0 };

/// how far a box is scrolled now: no further than there's something to show yet, if it was sent
/// to what's still growing
pub fn scroll_at(pos: &Anim<[f32; 4]>, max: [f32; 2], now: Instant) -> [f32; 2] {
    let p = pos.value(now);
    std::array::from_fn(|i| if pos.to[i] > max[i] { p[i].min(max[i]) } else { p[i] })
}

impl Scroll {
    /// where it is now
    pub fn at(&self, now: Instant) -> [f32; 2] {
        scroll_at(&self.pos, self.max, now)
    }
    /// how far it may be sent: what's in it may still be growing
    pub(in crate::ui) fn limit(&self, i: usize) -> f32 {
        self.max[i].max(self.rest_max[i])
    }
    /// goes to `to`, no further than there is something to show (`known`: the last
    /// layout still holds, so `max` does)
    pub(in crate::ui) fn go(&mut self, to: [f32; 2], motion: Option<Motion>, known: bool, now: Instant) {
        for (i, to) in to.into_iter().enumerate() {
            let max = if known { self.limit(i) } else { f32::MAX };
            self.to[i] = if self.axes[i] { to.clamp(0.0, max) } else { 0.0 };
        }
        self.pos.retarget([self.to[0].round(), self.to[1].round(), 0.0, 0.0], motion, now);
    }
}

impl Ui {
    /// makes a box scroll (x, y), or not
    pub fn set_scroll(&mut self, id: Id, axes: [bool; 2]) {
        let Some(e) = self.elems.get_mut(&id) else { return };
        if axes == [false; 2] {
            e.scroll = None;
        } else if let Some(s) = &mut e.scroll {
            s.axes = axes;
            let to = s.to;
            s.go(to, None, false, Instant::now());
        } else {
            e.scroll = Some(Box::new(Scroll {
                axes,
                to: [0.0; 2],
                pos: Anim::still([0.0; 4]),
                max: [0.0; 2],
                rest_max: [0.0; 2],
                step: SCROLL_STEP,
                drag: false,
                told: [0.0; 6],
            }));
        }
        if e.scroll.is_some() {
            self.scrollers.insert(id);
        } else {
            self.scrollers.remove(&id);
        }
        let over = if e.scroll.is_some() { Overflow::Hidden } else { Overflow::Visible };
        self.set_style(id, move |st| st.overflow = taffy::Point { x: over, y: over });
        for c in self.elems[&id].children.clone() {
            self.give_style(c);
        }
    }

    /// scrolls a box to `to`; `motion`: None for its own transition. (Before a layout that's
    /// due, the end isn't known yet: the layout holds it back.)
    pub fn scroll_to(&mut self, id: Id, to: [f32; 2], motion: Option<Option<Motion>>) {
        let known = !self.layout_dirty;
        let Some(e) = self.elems.get_mut(&id) else { return };
        let m = motion.unwrap_or_else(|| match e.transitions.each.get("scroll") {
            Some(m) => *m,
            None => e.transitions.all.or(Some(SCROLL_MOTION)),
        });
        let m = e.transitions.amount().of(m);
        let fps = e.fps;
        let Some(s) = &mut e.scroll else { return };
        s.pos.fps = fps;
        s.go(to, m, known, Instant::now());
        self.dirty_paint();
    }

    /// where a box has to scroll to so `inner` (somewhere in it) shows; None: it isn't in it.
    /// `part`: only that part of it has to. `place`: "nearest" (no further than needed), "start", "center" or "end"
    pub fn scroll_place(&mut self, id: Id, inner: Id, part: Option<[f32; 4]>, place: &str) -> Option<[f32; 2]> {
        self.layout();
        let i = self.elems.get(&inner)?;
        let i = self.at_rest(i);
        let [x, y, w, h] = part.unwrap_or([0.0, 0.0, i[2], i[3]]);
        let (mut at, size) = ([x, y], [w, h]);
        let mut cur = inner;
        while cur != id {
            let e = self.elems.get(&cur)?;
            let place = self.at_rest(e);
            at[0] += place[0];
            at[1] += place[1];
            cur = e.parent?;
            if cur != id {
                if let Some(s) = &self.elems.get(&cur)?.scroll {
                    at[0] -= s.to[0];
                    at[1] -= s.to[1];
                }
            }
        }
        let e = self.elems.get(&id)?;
        let s = e.scroll.as_ref()?;
        let room = self.at_rest(e);
        let mut to = s.to;
        for a in 0..2 {
            // (as far from the edges as the box's padding keeps its content)
            let (pad0, pad1) = (e.content[a], (e.local[a + 2] - e.content[a] - e.content[a + 2]).max(0.0));
            // (and clear of its faded edges: top, right, bottom, left)
            let (pad0, pad1) = (pad0.max(e.fade[if a == 0 { 3 } else { 0 }]), pad1.max(e.fade[if a == 0 { 1 } else { 2 }]));
            let (first, last) = (at[a] - pad0, at[a] + size[a] + pad1 - room[a + 2]);
            to[a] = match place {
                "start" => first,
                "end" => last,
                "center" => (first + last) / 2.0,
                // (bigger than the box: its start)
                _ if first < last => {
                    if to[a] < first || to[a] > last { first } else { to[a] }
                }
                _ => to[a].clamp(last, first),
            };
        }
        Some(to)
    }

    /// the wheel over `id`: scrolls it by `d` units if it can go that way
    pub fn scroll_by(&mut self, id: Id, d: [f32; 2], motion: Option<Option<Motion>>) -> bool {
        self.layout();
        let Some(s) = self.elems.get(&id).and_then(|e| e.scroll.as_ref()) else { return false };
        let mut to = s.to;
        for a in 0..2 {
            if s.axes[a] {
                to[a] = (to[a] + d[a]).clamp(0.0, s.limit(a));
            }
        }
        if to == s.to {
            return false;
        }
        self.scroll_to(id, to, motion);
        true
    }

    /// something is still scrolling: what's under the pointer changes by itself
    pub fn scrolling(&self) -> bool {
        let now = Instant::now();
        self.scrollers.iter().filter_map(|i| self.elems.get(i)).any(|e| e.scroll.as_ref().is_some_and(|s| s.pos.motion.is_some() && !s.pos.done(now)))
    }

    /// the boxes whose scrolling changed since the last call: where it's going, how much
    /// there is, or how much shows
    pub fn scrolled(&mut self) -> Vec<Id> {
        self.layout();
        let Ui { scrollers, elems, .. } = self;
        scrollers.retain(|i| elems.contains_key(i));
        let out: Vec<(Id, [f32; 6])> = self
            .scrollers
            .iter()
            .filter_map(|id| {
                let e = self.elems.get(id)?;
                let s = e.scroll.as_ref()?;
                let is = [s.to[0].round(), s.to[1].round(), s.max[0], s.max[1], e.local[2], e.local[3]];
                // (a hidden one has no size: it's told once it shows, if anything is different then)
                (is != s.told && self.laid_out(*id)).then_some((*id, is))
            })
            .collect();
        for (id, is) in &out {
            if let Some(s) = self.elems.get_mut(id).and_then(|e| e.scroll.as_mut()) {
                s.told = *is;
            }
        }
        out.into_iter().map(|o| o.0).collect()
    }

    /// scrolls what an element is in, as far as needed for it to show
    pub fn reveal(&mut self, id: Id) {
        self.reveal_part(id, None);
    }

    /// `part`: of the element, from its top left
    pub(in crate::ui) fn reveal_part(&mut self, id: Id, part: Option<[f32; 4]>) {
        let mut cur = self.elems.get(&id).and_then(|e| e.parent);
        while let Some(p) = cur {
            if self.elems.get(&p).is_some_and(|e| e.scroll.is_some()) {
                if let Some(to) = self.scroll_place(p, id, part, "nearest") {
                    if self.elems[&p].scroll.as_ref().is_some_and(|s| s.to != to) {
                        self.scroll_to(p, to, None);
                    }
                }
            }
            cur = self.elems.get(&p).and_then(|e| e.parent);
        }
    }
}
