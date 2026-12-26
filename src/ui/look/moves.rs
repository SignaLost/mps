//! Motion that follows from where things are: coming in one after another, gliding to a new place in
//! the layout, lying over another element, and text too long for its box that glides along.

use crate::ui::look::anim::{Amount, Anim, Ease, Motion, Pace, Round, Stop};
use crate::ui::text::Glide;
use crate::ui::{Elem, Id, Kind, Ui};
use std::sync::Arc;
use std::time::{Duration, Instant};
use taffy::prelude::*;

/// what's put in a box comes in one after another
pub struct Stagger {
    /// how long after the one before
    pub each: Duration,
    /// the longest any of them waits
    pub most: Duration,
    /// when the first of those coming in now began, and when it's the next one's turn
    turn: Option<(Instant, Instant)>,
}

impl Stagger {
    pub fn new(each: f32, most: f32) -> Stagger {
        let time = |s: f32| Duration::from_secs_f32(s.clamp(0.0, 86_400.0));
        Stagger { each: time(each), most: time(most), turn: None }
    }

    /// how long one that begins at `now` has to wait
    fn wait(&mut self, now: Instant) -> Duration {
        let (first, next) = self.turn.filter(|t| t.1 > now).unwrap_or((now, now));
        let at = next.min(first + self.most).max(now);
        self.turn = Some((first, at + self.each));
        at - now
    }
}

/// how far text goes between its end and its beginning coming round again, how fast it goes (per second),
/// and how much of it fades at each side: in sizes of its letters
const GAP: f32 = 3.0;
const SPEED: f32 = 4.0;
pub const FADES: [f32; 2] = [0.5, 1.8];
/// how long it rests at its beginning
const REST: f32 = 1.2;

impl Ui {
    /// an element with a `from` is coming in
    pub fn comes_in(&mut self, id: Id) {
        if let Some(e) = self.elems.get_mut(&id) {
            e.came = Some(Instant::now());
        }
        self.take_turn(id);
    }

    /// has it wait for those before it, once it's in a box whose elements come in one after another
    pub(in crate::ui) fn take_turn(&mut self, id: Id) {
        let Some(p) = self.elems.get(&id).and_then(|e| e.parent) else { return };
        let Some(came) = self.elems.get_mut(&id).and_then(|e| e.came.take()) else { return };
        let Some(wait) = self.elems.get_mut(&p).and_then(|p| p.stagger.as_mut()).map(|s| s.wait(came)) else { return };
        if !wait.is_zero() {
            Arc::make_mut(&mut self.elems.get_mut(&id).unwrap().anim).delay(wait, came);
        }
    }

    /// puts an element over another, in its place and as large (None: it's placed by itself again)
    pub fn set_over(&mut self, id: Id, over: Option<Id>) {
        let Some(e) = self.elems.get_mut(&id) else { return };
        e.over = over;
        self.overs.retain(|o| *o != id);
        if over.is_some() {
            self.overs.push(id);
        }
        self.dirty_layout();
    }

    /// what an element lies over, if that's still there
    pub fn over(&self, id: Id) -> Option<Id> {
        self.elems.get(&id)?.over.filter(|o| self.exists(*o))
    }

    /// gives those that lie over another its place and size, after a layout; whether that takes another one
    pub(in crate::ui) fn follow(&mut self) -> bool {
        let mut any = false;
        for id in self.overs.clone() {
            let Some(p) = self.elems.get(&id).and_then(|e| e.parent) else { continue };
            let Some(over) = self.over(id).filter(|o| self.laid_out(*o)) else { continue };
            // (what's in the same box, however deep)
            let Some([x, y, w, h]) = self.place_in(over, p) else { continue };
            let b = self.elems[&p].border;
            let was = self.elems[&id].style.clone();
            self.set_style(id, |s| {
                s.position = Position::Absolute;
                s.inset = taffy::Rect { left: LengthPercentageAuto::length(x - b), top: LengthPercentageAuto::length(y - b), right: LengthPercentageAuto::auto(), bottom: LengthPercentageAuto::auto() };
                s.size = Size { width: Dimension::length(w), height: Dimension::length(h) };
            });
            any |= self.elems[&id].style != was;
        }
        any
    }

    /// where layout put an element within a box it's in
    fn place_in(&self, id: Id, within: Id) -> Option<[f32; 4]> {
        let e = self.elems.get(&id)?;
        let mut r = e.local;
        let mut at = e.parent?;
        while at != within {
            let p = self.elems.get(&at)?;
            let by = p.scroll.as_ref().map_or([0.0; 2], |s| s.to);
            (r[0], r[1]) = (r[0] + p.local[0] - by[0], r[1] + p.local[1] - by[1]);
            at = p.parent?;
        }
        Some(r)
    }

    /// it's on its way out: the pointer goes through it, and the focus isn't in it
    pub fn set_leaving(&mut self, id: Id) {
        if self.focus.contains(&id) {
            self.set_focus(None);
        }
        let mut all = vec![id];
        while let Some(i) = all.pop() {
            let Some(e) = self.elems.get_mut(&i) else { continue };
            (e.leaving, e.focusable) = (true, false);
            all.extend(&e.children);
        }
        if let Some(e) = self.elems.get_mut(&id) {
            e.interactive = Some(false);
        }
    }

    pub fn set_glide(&mut self, id: Id, on: bool) {
        self.gliders.retain(|g| *g != id);
        if on {
            self.gliders.push(id);
        } else if let Some(e) = self.elems.get_mut(&id) {
            e.gliding = None;
        }
    }

    /// has the texts that are too long for their box glide, or stop
    pub(in crate::ui) fn glide_texts(&mut self) {
        let now = Instant::now();
        for i in 0..self.gliders.len() {
            let id = self.gliders[i];
            let on = self.elems.get(&id).is_some_and(|e| e.transitions.amount().loops() && match &e.kind {
                Kind::Text { style, .. } => style.glide == Glide::Always || style.glide == Glide::Hover && self.pointed_at(e),
                _ => false,
            });
            let Some(e) = self.elems.get_mut(&id) else { continue };
            let Kind::Text { style, laid, .. } = &e.kind else { continue };
            if laid.width <= e.content[2] + 0.5 {
                self.paint_dirty |= e.gliding.take().is_some();
                continue;
            }
            let far = laid.width + style.size * GAP;
            let to = [far, 0.0, 0.0, 0.0];
            let g = e.gliding.get_or_insert_with(|| {
                self.paint_dirty = true;
                Box::new((Anim::still([0.0; 4]), far))
            });
            let goes = g.0.round.as_ref().is_some_and(|r| r.stops[0].to == to);
            if on && !goes {
                let motion = Some(Motion::Ease { duration: far / (style.size * SPEED).max(1.0), ease: Ease::Linear, delay: REST });
                let stops = vec![Stop { to, motion, pace: Pace::of(motion, 0.0) }];
                g.0.go_round(Round { begin: [0.0; 4], rest: [0.0; 4], stops, times: 0 }, now, now);
            } else if !on && g.0.round.is_some() {
                // (back the way it came, or on if that's shorter: its beginning is there too)
                let at = g.0.value(now);
                let (from, to) = if at[0] > far / 2.0 { ([at[0] - far, 0.0, 0.0, 0.0], [0.0; 4]) } else { (at, [0.0; 4]) };
                g.0 = Anim::still(from);
                g.0.retarget(to, Amount::now().of(Some(Motion::Ease { duration: 0.25, ease: Ease::Out, delay: 0.0 })), now);
            } else if g.1 == far {
                continue;
            }
            g.1 = far;
            self.paint_dirty = true;
        }
    }

    /// the pointer is on what an element belongs to: the nearest thing round it that takes the pointer
    fn pointed_at(&self, e: &Elem) -> bool {
        let mut at = Some(e);
        while let Some(e) = at {
            if self.hoverable(e) {
                return e.is_hovered;
            }
            at = e.parent.and_then(|p| self.elems.get(&p)).map(|e| &**e);
        }
        false
    }
}

/// layout put an element elsewhere than it was: it glides there, if its transition says so for its `place`.
/// (One with nothing in it, as a highlight, goes to its new size with it)
pub(in crate::ui) fn glide_from(e: &mut Elem, was: [f32; 4], now: Instant) {
    let Some(m) = e.transitions.place() else { return };
    if was == e.local || e.anim.opacity.value(now) <= 0.01 {
        return;
    }
    let is = e.anim.place.value(now);
    let mut from = [0, 1, 2, 3].map(|i| was[i] - e.local[i] + is[i]);
    if !matches!(e.kind, Kind::Box) || !e.children.is_empty() {
        (from[2], from[3]) = (0.0, 0.0);
    }
    Arc::make_mut(&mut e.anim).place.go(from, [0.0; 4], m, now);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Transitions;

    fn sized(ui: &mut Ui, w: f32, h: f32) -> Id {
        let id = ui.create(Kind::Box, 0);
        ui.set_style(id, |s| s.size = Size { width: Dimension::length(w), height: Dimension::length(h) });
        id
    }
    /// a column with three rows
    fn column() -> (Ui, Id, Vec<Id>) {
        let mut ui = Ui::new();
        ui.set_window(400.0, 400.0);
        let list = sized(&mut ui, 200.0, 200.0);
        ui.set_style(list, |s| s.flex_direction = FlexDirection::Column);
        let rows: Vec<Id> = (0..3).map(|_| sized(&mut ui, 200.0, 30.0)).collect();
        for r in &rows {
            let m = Some(Motion::Ease { duration: 10.0, ease: Ease::Linear, delay: 0.0 });
            ui.elems.get_mut(r).unwrap().transitions = Transitions { each: [("place".to_string(), m)].into(), ..Default::default() };
            ui.adopt(list, *r, None).unwrap();
        }
        let root = ui.root;
        ui.adopt(root, list, None).unwrap();
        ui.layout();
        (ui, list, rows)
    }
    fn y(ui: &Ui, id: Id) -> f32 {
        let e = &ui.elems[&id];
        e.anim.at(&e.local, Instant::now())[1]
    }

    #[test]
    fn glides_to_its_new_place() {
        let (mut ui, list, rows) = column();
        assert_eq!(y(&ui, rows[2]), 60.0);
        // the last goes first: drawn where they were, and there in the layout at once
        ui.adopt(list, rows[2], Some(0)).unwrap();
        ui.layout();
        assert_eq!(ui.elems[&rows[2]].local[1], 0.0);
        assert!((y(&ui, rows[2]) - 60.0).abs() < 2.0 && (y(&ui, rows[0]) - 0.0).abs() < 2.0);
        // (out of the way of another size of the window)
        let before = ui.elems[&rows[1]].anim.place.start;
        ui.set_style(list, |s| s.margin.top = LengthPercentageAuto::length(9.0));
        ui.set_window(500.0, 300.0);
        ui.layout();
        assert_eq!(ui.elems[&rows[1]].anim.place.start, before);
    }

    #[test]
    fn moves_as_much_as_it_says_itself() {
        let (mut ui, list, rows) = column();
        ui.elems.get_mut(&rows[2]).unwrap().transitions.amount = Some(Amount::None);
        ui.adopt(list, rows[2], Some(0)).unwrap();
        ui.layout();
        assert_eq!(y(&ui, rows[2]), 0.0);
        assert!((y(&ui, rows[0]) - 0.0).abs() < 2.0);
    }

    #[test]
    fn a_highlight_lies_over_a_row() {
        let (mut ui, list, rows) = column();
        let h = ui.create(Kind::Box, 0);
        ui.adopt(list, h, Some(0)).unwrap();
        ui.set_over(h, Some(rows[1]));
        ui.layout();
        assert_eq!(ui.elems[&h].local, [0.0, 30.0, 200.0, 30.0]);
        assert_eq!(ui.elems[&rows[0]].local[1], 0.0);
        ui.set_over(h, Some(rows[2]));
        ui.layout();
        assert_eq!(ui.elems[&h].local, [0.0, 60.0, 200.0, 30.0]);
        // (its row is gone: it stays)
        ui.remove(rows[2]);
        ui.layout();
        assert_eq!(ui.over(h), None);
        assert_eq!(ui.elems[&h].local, [0.0, 60.0, 200.0, 30.0]);
    }

    #[test]
    fn comes_in_by_turns() {
        let mut s = Stagger::new(0.125, 0.3125);
        let t0 = Instant::now();
        let us = Duration::from_micros;
        let ms = Duration::from_millis;
        let waits: Vec<_> = (0..5).map(|_| s.wait(t0)).collect();
        assert_eq!(waits, [ms(0), ms(125), ms(250), us(312_500), us(312_500)]);
        // (one that comes when the others are in waits for nobody)
        assert_eq!(s.wait(t0 + ms(500)), ms(0));
    }
}
