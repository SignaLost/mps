//! The pointer on plugins' elements: presses, drags, pulling to scroll, the wheel, hovering, selecting text, and
//! clicks on the video.

use crate::host::msg::{Cmd, PointerKind};
use crate::host::{api, Host};
use crate::ui::look::anim::{Ease, Motion};
use std::time::{Duration, Instant};

/// the pointer held down in an input, selecting
pub(in crate::host) struct Selecting {
    pub(in crate::host) elem: crate::ui::Id,
    /// by whole words, from this one
    pub(in crate::host) word: Option<(usize, usize)>,
}

pub(in crate::host) struct UiPress {
    pub(in crate::host) chain: Vec<crate::ui::Id>,
    pub(in crate::host) button: &'static str,
    /// how much of the chain looks pressed: with the left button all of it, with another only
    /// from the first element that has something for that button
    pub(in crate::host) shown: Vec<crate::ui::Id>,
}

pub(in crate::host) struct VideoPress {
    pub(in crate::host) button: &'static str,
    pub(in crate::host) at: Instant,
    pub(in crate::host) x: f64,
    pub(in crate::host) y: f64,
    pub(in crate::host) clicked: bool,
}

/// the pointer held down where a box can be pulled (`scroll_drag`)
pub(in crate::host) struct UiPull {
    /// what was pressed, innermost first
    pub(in crate::host) chain: Vec<crate::ui::Id>,
    pub(in crate::host) x0: f32,
    pub(in crate::host) y0: f32,
    /// the box being pulled and where it was scrolled to, once the pointer has moved enough
    /// to show which way
    pub(in crate::host) pulling: Option<(crate::ui::Id, [f32; 2])>,
    pub(in crate::host) trail: Trail,
}

/// where the pointer was lately, for its speed on letting go
#[derive(Default)]
pub(in crate::host) struct Trail(std::collections::VecDeque<(Instant, f32, f32)>);

impl Trail {
    fn add(&mut self, now: Instant, x: f32, y: f32) {
        self.0.push_back((now, x, y));
        while self.0.front().is_some_and(|t| now - t.0 > Duration::from_millis(80)) {
            self.0.pop_front();
        }
    }

    /// units a second, each way
    fn speed(&self) -> Option<[f32; 2]> {
        let (a, b) = (self.0.front()?, self.0.back()?);
        let t = (b.0 - a.0).as_secs_f32();
        (t > 0.01).then(|| [(b.1 - a.1) / t, (b.2 - a.2) / t])
    }
}

/// units the pointer moves before a press becomes a pull
pub(in crate::host) const PULL_START: f32 = 6.0;

/// wheel clicks this close together go to the same box, also once it's at its end (the box
/// around it would otherwise suddenly move off with the rest of them)
pub(in crate::host) const SAME_WHEEL: Duration = Duration::from_millis(250);

pub(in crate::host) struct UiDrag {
    pub(in crate::host) button: &'static str,
    pub(in crate::host) elem: crate::ui::Id,
    pub(in crate::host) x0: f32,
    pub(in crate::host) y0: f32,
    pub(in crate::host) trail: Trail,
}

/// clicks closer together than this make a double click
pub(in crate::host) const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// Whether the host knows where the pointer is in the window. When the window changes its size by
/// itself, the compositor may move it under a still pointer and say nothing (KWin 6.8.4 sends no
/// motion, and the next press comes without a position): what was under the pointer may be
/// elsewhere now. So from `Msg::PointerLost` the position counts again only with a move or an
/// enter after `Msg::PointerSettled` (the compositor has the change). Meanwhile nothing is
/// hovered, and presses go nowhere, nor do their releases.
#[derive(Default)]
pub(in crate::host) struct Whereabouts {
    lost: Lost,
    /// buttons pressed while it wasn't known
    dropped: Vec<&'static str>,
}

#[derive(Default, Clone, Copy, PartialEq, Debug)]
enum Lost {
    #[default]
    No,
    /// the compositor may not have moved the window yet: a move can still be from before
    Settling,
    /// the next move or enter tells where it is
    UntilMove,
}

/// what becomes of a pointer event
#[derive(PartialEq, Debug)]
pub(in crate::host) enum Heed {
    /// as always
    Yes,
    /// a move whose position may be out of date: it changes nothing under the pointer
    Blind,
    /// it goes nowhere
    No,
}

impl Whereabouts {
    /// the window changed its size by itself; true if the position was known until now
    pub(in crate::host) fn lose(&mut self) -> bool {
        std::mem::replace(&mut self.lost, Lost::Settling) == Lost::No
    }
    /// the compositor has taken the change in
    pub(in crate::host) fn settled(&mut self) {
        if self.lost == Lost::Settling {
            self.lost = Lost::UntilMove;
        }
    }
    pub(in crate::host) fn known(&self) -> bool {
        self.lost == Lost::No
    }
    pub(in crate::host) fn heed(&mut self, kind: PointerKind, button: &'static str) -> Heed {
        match kind {
            PointerKind::Enter | PointerKind::Move => {
                if self.lost == Lost::UntilMove {
                    self.lost = Lost::No;
                }
                if self.known() { Heed::Yes } else { Heed::Blind }
            }
            PointerKind::Press if !self.known() => {
                self.dropped.push(button);
                Heed::No
            }
            PointerKind::Release => match self.dropped.iter().position(|b| *b == button) {
                Some(i) => {
                    self.dropped.remove(i);
                    Heed::No
                }
                None => Heed::Yes,
            },
            _ => Heed::Yes,
        }
    }
}

impl Host {
    /// "click" or "double_click" when a press or release makes one on the video itself. As in
    /// mpv, and by its time, a double click is there with the second press, and no click follows
    pub(in crate::host) fn video_click(&mut self, kind: PointerKind, which: &'static str, x: f64, y: f64, over_ui: bool) -> Option<&'static str> {
        match kind {
            PointerKind::Press => {
                let last = self.video_press.take();
                if over_ui {
                    return None;
                }
                let time = self.st.borrow().mpv.property("input-doubleclick-time").and_then(|t| t.parse().ok()).map_or(DOUBLE_CLICK, Duration::from_millis);
                let double = last.is_some_and(|l| l.clicked && l.button == which && l.at.elapsed() < time);
                if !double {
                    self.video_press = Some(VideoPress { button: which, at: Instant::now(), x, y, clicked: false });
                }
                double.then_some("double_click")
            }
            PointerKind::Release => {
                let p = self.video_press.as_mut().filter(|p| p.button == which && !p.clicked)?;
                // (else it was dragged)
                if over_ui || (x - p.x).abs() > 6.0 || (y - p.y).abs() > 6.0 {
                    self.video_press = None;
                    return None;
                }
                p.clicked = true;
                Some("click")
            }
            _ => None,
        }
    }

    /// a press on an input: puts the caret there, or selects. Two: the word; three: the line
    pub(in crate::host) fn ui_press_input(&mut self, id: crate::ui::Id, button: Option<&'static str>, shift: bool) {
        let x = self.ui_ptr;
        if button == Some("middle") {
            let mut st = self.st.borrow_mut();
            let at = st.ui.input_at(id, x);
            if let Some(i) = st.ui.input_mut(id) {
                i.field.go(at, false);
            }
            st.ui.touch_input(id);
            st.out.send(Cmd::Paste { elem: id, selection: true });
            return;
        }
        let now = Instant::now();
        let n = match self.last_press {
            Some((i, t, n)) if i == id && now - t < DOUBLE_CLICK => n % 3 + 1,
            _ => 1,
        };
        self.last_press = Some((id, now, n));
        let mut st = self.st.borrow_mut();
        let at = st.ui.input_at(id, x);
        let Some(f) = st.ui.input_mut(id).map(|i| &mut i.field) else { return };
        let mut word = None;
        match n {
            1 => f.go(at, shift),
            2 => {
                let w = f.word(at);
                f.select(w.0, w.1);
                word = Some(w);
            }
            _ => {
                let (a, b) = f.paragraph(at);
                f.select(a, b)
            }
        }
        st.ui.touch_input(id);
        drop(st);
        self.selecting = (n < 3).then_some(Selecting { elem: id, word });
        if n == 3 {
            self.ui_share(id);
        }
    }

    pub(in crate::host) fn ui_select_to(&mut self, to: (f32, f32)) {
        let Some(Selecting { elem, word }) = &self.selecting else { return };
        let mut st = self.st.borrow_mut();
        let at = st.ui.input_at(*elem, to);
        let Some(f) = st.ui.input_mut(*elem).map(|i| &mut i.field) else { return };
        let before = (f.caret(), f.anchor());
        match *word {
            Some((a, b)) => {
                let w = f.word(at);
                if at < a {
                    f.select(b, w.0)
                } else {
                    f.select(a, if at >= b { w.1 } else { b })
                }
            }
            None => f.go(at, true),
        }
        if (f.caret(), f.anchor()) != before {
            st.ui.touch_input(*elem);
            st.ui.show_caret(*elem);
        }
    }

    /// starts to pull a box that scrolls, once the pointer has moved far enough to tell
    /// which way; then the box follows it. True while one is being pulled.
    pub(in crate::host) fn ui_pull(&mut self, x: f32, y: f32) -> bool {
        let Some(p) = &mut self.pull else { return false };
        let now = Instant::now();
        p.trail.add(now, x, y);
        let (dx, dy) = (x - p.x0, y - p.y0);
        if p.pulling.is_none() {
            if dx.abs().max(dy.abs()) < PULL_START {
                return false;
            }
            let along = (dy.abs() > dx.abs()) as usize;
            let st = self.st.borrow();
            p.pulling = p.chain.iter().find_map(|i| st.ui.elems.get(i)?.scroll.as_ref().filter(|s| s.drag && s.axes[along] && s.max[along] > 0.0).map(|s| (*i, s.to)));
            drop(st);
            if p.pulling.is_none() {
                self.pull = None;
                return false;
            }
            // (from here, so it doesn't jump by the distance it took; and no click on letting go)
            (p.x0, p.y0) = (x, y);
            self.presses.retain(|p| p.button != "left");
            self.ui_show_pressed();
            return true;
        }
        let Some((id, from)) = p.pulling else { return false };
        self.st.borrow_mut().ui.scroll_to(id, [from[0] - dx, from[1] - dy], Some(None));
        true
    }

    /// lets go of a pulled box: it runs on with the speed it had. True if one was pulled.
    pub(in crate::host) fn ui_let_go(&mut self, x: f32, y: f32) -> bool {
        self.ui_pull(x, y);
        let Some(UiPull { pulling: Some((id, _)), trail, .. }) = self.pull.take() else { return false };
        if let Some([vx, vy]) = trail.speed() {
            // (easing out starts at three times its average speed: that makes it start at the
            // pointer's)
            let time = 0.9;
            let run = |v: f32| -v * time / 3.0;
            let m = Some(Motion::Ease { duration: time, ease: Ease::Out, delay: 0.0 });
            self.st.borrow_mut().ui.scroll_by(id, [run(vx), run(vy)], Some(m));
        }
        true
    }

    /// the wheel over a chain of elements, innermost first: its handlers, then the box's own
    /// scrolling, then the next one out
    pub(in crate::host) fn ui_wheel(&mut self, chain: &[crate::ui::Id], dx: f64, dy: f64, fine: bool, shift: bool) {
        let now = Instant::now();
        let latest = self.wheel.filter(|(id, t)| now - *t < SAME_WHEEL && chain.contains(id)).map(|w| w.0);
        // Shift turns the wheel sideways, as elsewhere. So does having nothing here that
        // scrolls down: a row on its own moves with a plain wheel, one in a page leaves it to
        // the page, also at the page's end. (A touchpad goes sideways by itself.)
        let sideways = shift || {
            let st = self.st.borrow();
            let any = |a: usize| chain.iter().filter_map(|i| st.ui.elems.get(i)?.scroll.as_ref()).any(|s| s.axes[a] && s.max[a] > 0.0);
            !fine && any(0) && !any(1)
        };
        let (sx, sy) = if sideways && dx == 0.0 { (dy, 0.0) } else { (dx, dy) };
        for &id in chain {
            let stop = self.ui_fire_on(id, chain[0], "wheel", &|_, e| {
                e.set("dx", dx)?;
                e.set("dy", dy)
            });
            if stop {
                return;
            }
            let mut st = self.st.borrow_mut();
            let scale = st.ui.scale as f64;
            let Some((step, axes)) = st.ui.elems.get(&id).and_then(|e| e.scroll.as_ref()).map(|s| (s.step as f64, s.axes)) else { continue };
            // (a touchpad moves it as far as the fingers went: 10 pixels were counted as a click)
            let k = if fine { 10.0 / scale } else { step };
            let moved = st.ui.scroll_by(id, [(sx * k) as f32, (sy * k) as f32], if fine { Some(None) } else { None });
            if moved || (latest == Some(id) && ((axes[0] && sx != 0.0) || (axes[1] && sy != 0.0))) {
                self.wheel = Some((id, now));
                drop(st);
                if moved {
                    self.ui_cue(chain, "scroll");
                }
                return;
            }
        }
    }

    pub(in crate::host) fn ui_scrolled(&self, id: crate::ui::Id) {
        let Some(v) = self.st.borrow().ui.elems.get(&id).and_then(|e| e.scroll.as_ref()).map(|s| s.told) else { return };
        self.ui_fire(&[id], "scroll", false, &|_, e| {
            e.set("scroll_x", v[0])?;
            e.set("scroll_y", v[1])?;
            e.set("content_width", v[2] + v[4])?;
            e.set("content_height", v[3] + v[5])
        });
    }

    pub(in crate::host) fn ui_hover(&mut self, chain: Vec<crate::ui::Id>) {
        let (left, entered) = self.st.borrow_mut().ui.set_hovered(chain);
        for id in left {
            self.ui_fire(&[id], "leave", false, &|_, _| Ok(()));
        }
        for id in entered.into_iter().rev() {
            self.ui_fire(&[id], "enter", false, &|_, _| Ok(()));
        }
    }

    pub(in crate::host) fn has_button(&self, id: crate::ui::Id, events: &[&str], button: &str) -> bool {
        self.st.borrow().ui_handlers.iter().any(|h| h.elem == id && events.contains(&h.event.as_str()) && h.hears(button))
    }

    /// the sound of what happened to an element (`chain`: it and what it's in)
    pub(in crate::host) fn ui_cue(&self, chain: &[crate::ui::Id], event: &'static str) {
        let st = &mut *self.st.borrow_mut();
        st.sounds.of_element(&st.ui, chain, event);
    }

    /// the innermost of a chain that a mouse button does something to
    fn takes(&self, chain: &[crate::ui::Id], button: &str) -> Option<crate::ui::Id> {
        chain.iter().copied().find(|i| self.has_button(*i, &["press", "click", "drag_start", "drag"], button))
    }

    /// the pressed look is the first held button's
    pub(in crate::host) fn ui_show_pressed(&mut self) {
        let shown = self.presses.iter().find(|p| !p.shown.is_empty()).map(|p| p.shown.clone()).unwrap_or_default();
        self.st.borrow_mut().ui.set_pressed(shown);
    }

    /// the pointer, for the interface; true if it is over (or held by) an element
    #[allow(clippy::too_many_arguments)]
    pub(in crate::host) fn ui_pointer(&mut self, kind: PointerKind, x: f64, y: f64, button: Option<&'static str>, dx: f64, dy: f64, fine: bool, shift: bool) -> bool {
        let scale = {
            let mut st = self.st.borrow_mut();
            st.ui.layout();
            st.ui.scale
        };
        if kind != PointerKind::Scroll && kind != PointerKind::Leave {
            self.ui_ptr = ((x as f32) / scale, (y as f32) / scale);
        }
        let (ux, uy) = self.ui_ptr;
        let which = button.unwrap_or("other");
        let hit = |h: &Host| {
            let mut st = h.st.borrow_mut();
            st.ui.fresh_reach();
            st.ui.hit(ux, uy)
        };
        match kind {
            PointerKind::Leave => {
                self.ui_inside = false;
                {
                    let st = &mut *self.st.borrow_mut();
                    st.sounds.over(&st.ui, &[], None);
                }
                if self.drag.is_none() {
                    self.ui_hover(vec![]);
                }
                false
            }
            PointerKind::Enter | PointerKind::Move => {
                self.ui_inside = true;
                if let Some(d) = &mut self.drag {
                    d.trail.add(Instant::now(), ux, uy);
                    let (elem, held, ddx, ddy) = (d.elem, d.button, ux - d.x0, uy - d.y0);
                    self.ui_fire_button(&[elem], "drag", held, false, &|_, e| {
                        e.set("button", held)?;
                        e.set("dx", ddx)?;
                        e.set("dy", ddy)
                    });
                    return true;
                }
                if self.selecting.is_some() {
                    self.ui_select_to((ux, uy));
                    return true;
                }
                if self.ui_pull(ux, uy) {
                    return true;
                }
                let chain = hit(self);
                {
                    let on = self.takes(&chain, "left");
                    let st = &mut *self.st.borrow_mut();
                    st.sounds.over(&st.ui, &chain, on);
                }
                self.ui_hover(chain.clone());
                if !chain.is_empty() {
                    self.ui_fire(&chain, "move", true, &|_, _| Ok(()));
                }
                !chain.is_empty() || self.st.borrow().ui.covered()
            }
            PointerKind::Press => {
                self.press_used = true;
                let mut chain = hit(self);
                self.st.borrow_mut().ui.by_key = false;
                if !self.st.borrow().ui.popups.is_empty() {
                    let only = self.st.borrow_mut().ui.press_outside(&chain);
                    self.ui_popup_news();
                    chain = hit(self);
                    if only || (chain.is_empty() && self.st.borrow().ui.covered()) {
                        self.ui_hover(chain);
                        self.swallowed = Some(which);
                        return true;
                    }
                }
                self.ui_hover(chain.clone());
                let input = chain.first().is_some_and(|i| self.st.borrow().ui.input(*i).is_some());
                self.press_used = (which == "middle" && input) || chain.iter().any(|i| self.has_button(*i, &api::ui::BUTTON_EVENTS, which));
                if chain.is_empty() {
                    if button == Some("left") {
                        self.st.borrow_mut().ui.set_focus(None);
                    }
                    return false;
                }
                let from = if which == "left" { Some(0) } else { chain.iter().position(|i| self.has_button(*i, &api::ui::BUTTON_EVENTS, which)) };
                self.presses.retain(|p| p.button != which);
                self.presses.push(UiPress { chain: chain.clone(), button: which, shown: from.map_or(vec![], |f| chain[f..].to_vec()) });
                self.ui_show_pressed();
                if self.takes(&chain, which).is_some() {
                    self.ui_cue(&chain, "press");
                }
                let had = self.st.borrow().ui.focus.clone();
                let stopped = chain.iter().position(|&id| self.ui_fire_button_on(id, chain[0], "press", which, &|_, e| e.set("button", button)));
                // the focus goes where the press was: the innermost that takes it, or nothing. Not
                // if a handler returned true before it got there, or moved the focus itself.
                let input = input && stopped != Some(0);
                if (button == Some("left") || (button == Some("middle") && input)) && self.st.borrow().ui.focus == had {
                    let takes = chain.iter().position(|i| self.st.borrow().ui.elems.get(i).is_some_and(|e| e.focusable));
                    match (takes, stopped) {
                        (Some(t), s) if s.is_none_or(|s| t <= s) => self.st.borrow_mut().ui.set_focus(Some(chain[t])),
                        (_, None) => self.st.borrow_mut().ui.set_focus(None),
                        _ => {}
                    }
                    if input && self.st.borrow().ui.focus.first() == Some(&chain[0]) {
                        self.ui_press_input(chain[0], button, shift);
                        if self.selecting.is_some() {
                            return true;
                        }
                    }
                }
                let grab = chain.iter().copied().find(|i| self.has_button(*i, &["drag", "drag_start", "drag_end"], which));
                if let (Some(g), true) = (grab, self.drag.is_none()) {
                    self.ui_cue(&chain, "drag_start");
                    self.drag = Some(UiDrag { elem: g, button: which, x0: ux, y0: uy, trail: Default::default() });
                    self.ui_fire_button(&[g], "drag_start", which, false, &|_, e| {
                        e.set("button", button)?;
                        e.set("dx", 0.0)?;
                        e.set("dy", 0.0)
                    });
                } else if grab.is_none() && self.drag.is_none() && button == Some("left") {
                    self.pull = Some(UiPull { chain, x0: ux, y0: uy, pulling: None, trail: Default::default() });
                }
                true
            }
            PointerKind::Release => {
                // (its press only closed a popup)
                if self.swallowed.take_if(|b| *b == which).is_some() {
                    return true;
                }
                if button == Some("left") && self.ui_let_go(ux, uy) {
                    return true;
                }
                if button == Some("left") {
                    if let Some(s) = self.selecting.take() {
                        self.ui_share(s.elem);
                    }
                }
                let press = self.presses.iter().position(|p| p.button == which).map(|i| self.presses.remove(i));
                self.ui_show_pressed();
                let chain = hit(self);
                let held = press.is_some();
                if let Some(mut d) = self.drag.take_if(|d| d.button == which) {
                    d.trail.add(Instant::now(), ux, uy);
                    let [vx, vy] = d.trail.speed().unwrap_or_default();
                    let (ddx, ddy) = (ux - d.x0, uy - d.y0);
                    self.ui_cue(press.as_ref().map_or(&[d.elem], |p| &p.chain), "drag_end");
                    self.ui_fire_button(&[d.elem], "drag_end", which, false, &|_, e| {
                        e.set("button", button)?;
                        e.set("dx", ddx)?;
                        e.set("dy", ddy)?;
                        e.set("vx", vx)?;
                        e.set("vy", vy)
                    });
                }
                if let Some(p) = press.as_ref().filter(|p| self.takes(&p.chain, which).is_some()) {
                    self.ui_cue(&p.chain, "release");
                }
                if !chain.is_empty() {
                    self.ui_fire_button(&chain, "release", which, true, &|_, e| e.set("button", button));
                }
                if let Some(p) = press {
                    // a click: pressed and released on the same element
                    if let Some(at) = p.chain.iter().position(|i| chain.contains(i)) {
                        let rest = p.chain[at..].to_vec();
                        let now = Instant::now();
                        let double = matches!(self.last_click, Some((id, b, t)) if id == rest[0] && b == button && now - t < DOUBLE_CLICK);
                        self.last_click = if double { None } else { Some((rest[0], button, now)) };
                        if rest.iter().any(|i| self.has_button(*i, &["click"], which)) {
                            self.ui_cue(&rest, "click");
                        }
                        self.ui_fire_button(&rest, "click", which, true, &|_, e| e.set("button", button));
                        if double {
                            if rest.iter().any(|i| self.has_button(*i, &["double_click"], which)) {
                                self.ui_cue(&rest, "double_click");
                            }
                            self.ui_fire_button(&rest, "double_click", which, true, &|_, e| e.set("button", button));
                        }
                    }
                }
                let chain = hit(self);
                self.ui_hover(chain.clone());
                held || !chain.is_empty()
            }
            PointerKind::Scroll => {
                let chain = hit(self);
                if chain.is_empty() {
                    return self.st.borrow().ui.covered();
                }
                self.ui_wheel(&chain, dx, dy, fine, shift);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Heed, Whereabouts};
    use crate::host::PointerKind::{Enter, Leave, Move, Press, Release, Scroll};

    #[test]
    fn a_press_after_the_window_moved_goes_nowhere_until_the_pointer_moves() {
        let mut w = Whereabouts::default();
        assert_eq!(w.heed(Press, "left"), Heed::Yes);
        assert_eq!(w.heed(Release, "left"), Heed::Yes);
        assert!(w.lose());
        // (before the compositor has the change, a move may be from before it)
        assert_eq!(w.heed(Move, "left"), Heed::Blind);
        assert_eq!(w.heed(Press, "left"), Heed::No);
        w.settled();
        assert_eq!(w.heed(Release, "left"), Heed::No);
        assert_eq!(w.heed(Press, "right"), Heed::No);
        assert_eq!(w.heed(Scroll, "left"), Heed::Yes);
        assert_eq!(w.heed(Move, "left"), Heed::Yes);
        assert!(w.known());
        // (the right button's release, pressed while lost, still goes nowhere)
        assert_eq!(w.heed(Release, "right"), Heed::No);
        assert_eq!(w.heed(Press, "left"), Heed::Yes);
        assert_eq!(w.heed(Release, "left"), Heed::Yes);
    }

    #[test]
    fn a_button_held_from_before_is_let_go() {
        let mut w = Whereabouts::default();
        assert_eq!(w.heed(Press, "left"), Heed::Yes);
        assert!(w.lose());
        assert_eq!(w.heed(Release, "left"), Heed::Yes);
    }

    #[test]
    fn an_enter_after_the_change_tells_where_it_is() {
        let mut w = Whereabouts::default();
        assert!(w.lose());
        assert!(!w.lose());
        assert_eq!(w.heed(Leave, "left"), Heed::Yes);
        assert_eq!(w.heed(Enter, "left"), Heed::Blind);
        w.settled();
        assert_eq!(w.heed(Enter, "left"), Heed::Yes);
        assert_eq!(w.heed(Press, "left"), Heed::Yes);
    }

    #[test]
    fn a_change_while_settling_waits_for_its_own_frame() {
        let mut w = Whereabouts::default();
        w.lose();
        w.settled();
        // (another change before the pointer moved)
        w.lose();
        assert_eq!(w.heed(Move, "left"), Heed::Blind);
        w.settled();
        assert_eq!(w.heed(Move, "left"), Heed::Yes);
    }
}
