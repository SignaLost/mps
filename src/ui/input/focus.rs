//! The keyboard's focus: the chain, Tab and the arrow keys, and what's active.

use crate::ui::draw::display::seen;
use crate::ui::{Id, Kind, Ui};
use std::time::Instant;

/// the keys that move the focus within a box
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct FocusKeys {
    /// Tab and Shift+Tab: to the next and the one before, in the tree's order
    pub tab: bool,
    /// to what's beside it, above it or below it, by where things are
    pub arrows: bool,
}

/// a way to move the focus
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Way {
    Left,
    Right,
    Up,
    Down,
}

impl Ui {
    /// can be seen: in a window, not hidden, and not faded out (nor anything it's in)
    pub(in crate::ui) fn shows(&self, mut id: Id) -> bool {
        loop {
            let Some(e) = self.elems.get(&id).filter(|e| seen(e)) else { return false };
            match e.parent {
                Some(p) => id = p,
                None => return id == self.root,
            }
        }
    }

    /// gives the keyboard's focus to an element, or to none. (Its parents count as focused
    /// too, as they do for hovering.)
    pub fn set_focus(&mut self, id: Option<Id>) {
        if self.focus.first().copied() == id {
            // (pressed where it already was: it's the pointer's now)
            if self.focus_by_key && !self.by_key {
                self.focus_by_key = false;
                self.focus_looks();
            }
            return;
        }
        self.focus_by_key = self.by_key;
        let mut chain = vec![];
        let mut cur = id;
        while let Some(i) = cur {
            chain.push(i);
            cur = self.elems.get(&i).and_then(|e| e.parent);
        }
        let old = std::mem::replace(&mut self.focus, chain.clone());
        for i in &old {
            if !chain.contains(i) {
                self.mark_focus(*i, false);
            }
        }
        for i in chain.iter().rev() {
            if let (Some(e), Some(id)) = (self.elems.get_mut(i), id) {
                e.last_focus = Some(id);
            }
            if !old.contains(i) {
                self.mark_focus(*i, true);
            }
        }
        // (what both are in hasn't been looked at)
        if self.focus_shows_keys {
            self.focus_looks();
        }
        for i in [old.first().copied(), id].into_iter().flatten() {
            self.shape_input(i);
        }
    }

    /// whether it looks focused: a focus that came by a click doesn't have to, but for what's typed into
    pub fn shows_focus(&self, id: Id) -> bool {
        self.elems.get(&id).is_some_and(|e| e.is_focused)
            && (!self.focus_shows_keys || self.focus_by_key || self.focus.first().is_some_and(|i| self.input(*i).is_some()))
    }
    pub fn focus_shows(&self) -> bool {
        self.focus_shows_keys
    }
    /// `keys`: only a focus that came by key is seen
    pub fn set_focus_shows(&mut self, keys: bool) {
        if std::mem::replace(&mut self.focus_shows_keys, keys) != keys {
            self.focus_looks();
        }
    }
    fn focus_looks(&mut self) {
        for i in self.focus.clone() {
            self.update_visual(i, false);
        }
    }

    pub(in crate::ui) fn mark_focus(&mut self, id: Id, on: bool) {
        let Some(e) = self.elems.get_mut(&id) else { return };
        e.is_focused = on;
        if let Kind::Input(i) = &mut e.kind {
            i.preedit = None;
            i.since = Instant::now();
        }
        self.focus_news.push((id, on));
        self.update_visual(id, false);
    }

    /// takes the focus from what can't have it any more (removed, hidden, moved elsewhere)
    pub fn check_focus(&mut self) {
        let Some(&id) = self.focus.first() else { return };
        if !self.shows(id) || !self.elems[&id].focusable {
            self.set_focus(None);
        } else if self.focus.windows(2).any(|w| self.elems.get(&w[0]).and_then(|e| e.parent) != Some(w[1])) {
            // (in another box now)
            let was = std::mem::take(&mut self.focus);
            for i in &was {
                if !(*i == id || self.is_inside(id, *i)) {
                    self.mark_focus(*i, false);
                }
            }
            self.focus = was.into_iter().filter(|i| *i == id || self.is_inside(id, *i)).collect();
            let mut chain = vec![id];
            while let Some(p) = self.elems.get(chain.last().unwrap()).and_then(|e| e.parent) {
                if !self.focus.contains(&p) {
                    self.mark_focus(p, true);
                }
                chain.push(p);
            }
            self.focus = chain;
        }
    }

    /// what `el:focus()` goes to: the element itself, or the first in it that takes the focus
    pub fn focus_target(&self, id: Id) -> Option<Id> {
        if self.elems.get(&id)?.focusable {
            return Some(id);
        }
        let mut all = vec![];
        self.focusables(id, &mut all);
        all.first().copied()
    }

    /// everything in a box that takes the focus and can be seen, in the tree's order
    pub(in crate::ui) fn focusables(&self, id: Id, out: &mut Vec<Id>) {
        let Some(e) = self.elems.get(&id) else { return };
        for c in &e.children {
            let Some(ce) = self.elems.get(c).filter(|e| seen(e)) else { continue };
            if ce.focusable {
                out.push(*c);
            }
            self.focusables(*c, out);
        }
    }

    /// where Tab can go in a box. A box in it that the arrow keys move through is one stop:
    /// what had the focus last in there, or its first. (The second: such a box)
    pub(in crate::ui) fn tab_stops(&self, id: Id, out: &mut Vec<(Id, Option<Id>)>) {
        let Some(e) = self.elems.get(&id) else { return };
        for &c in &e.children {
            let Some(ce) = self.elems.get(&c).filter(|e| seen(e)) else { continue };
            if ce.focusable {
                out.push((c, None));
            }
            if ce.focus_keys.arrows && !ce.focus_keys.tab {
                let mut all = vec![];
                self.focusables(c, &mut all);
                if let Some(t) = ce.last_focus.filter(|l| all.contains(l)).or(all.first().copied()) {
                    out.push((t, Some(c)));
                }
            } else {
                self.tab_stops(c, out);
            }
        }
    }

    /// where Tab goes from `from` in a box; `wrap`: from the last to the first, instead of nowhere
    pub fn tab(&self, scope: Id, from: Id, back: bool, wrap: bool) -> Option<Id> {
        let mut all = vec![];
        self.tab_stops(scope, &mut all);
        let n = all.len();
        let at = all.iter().position(|(t, b)| *t == from || b.is_some_and(|b| self.is_inside(from, b)));
        let next = match (at, back) {
            (Some(i), false) if i + 1 < n => Some(i + 1),
            (Some(i), true) if i > 0 => Some(i - 1),
            (Some(_), _) if !wrap => None,
            // (from the box itself, too)
            (_, false) => Some(0),
            (_, true) => n.checked_sub(1),
        };
        next.and_then(|i| all.get(i)).map(|s| s.0)
    }

    /// where an arrow key goes from `from` in a box: the nearest that way. Left and right only
    /// to what's beside it; up and down also to what's nearest in a shorter row.
    pub fn beside(&mut self, scope: Id, from: Id, way: Way) -> Option<Id> {
        self.layout();
        let mut all = vec![];
        self.focusables(scope, &mut all);
        let r = self.absolute(from)?;
        let (along, forward) = match way {
            Way::Left => (0, false),
            Way::Right => (0, true),
            Way::Up => (1, false),
            Way::Down => (1, true),
        };
        let across = 1 - along;
        let span = |r: &[f32; 4], a: usize| (r[a], r[a] + r[a + 2]);
        let mut best: Option<(f32, Id)> = None;
        for id in all {
            if id == from || self.is_inside(id, from) || self.is_inside(from, id) {
                continue;
            }
            let Some(c) = self.absolute(id) else { continue };
            let ((a0, a1), (b0, b1)) = (span(&r, along), span(&c, along));
            let ahead = if forward { b0 - a1 } else { a0 - b1 };
            // (things may overlap a little)
            if ahead < -0.5 * r[along + 2].min(c[along + 2]) {
                continue;
            }
            let ((p0, p1), (q0, q1)) = (span(&r, across), span(&c, across));
            let aside = (q0 - p1).max(p0 - q1);
            if along == 0 && aside >= 0.0 {
                continue;
            }
            let off = ((q0 + q1) - (p0 + p1)).abs() / 2.0;
            let far = ahead.max(0.0) + 2.0 * aside.max(0.0) + 0.1 * off;
            if best.is_none_or(|b| far < b.0) {
                best = Some((far, id));
            }
        }
        best.map(|b| b.1)
    }

    /// the window got the keyboard, or lost it
    pub fn set_active(&mut self, on: bool) {
        if self.active != on {
            self.active = on;
            if let Some(i) = self.focus.first().copied() {
                self.touch_input(i);
            }
        }
    }
}
