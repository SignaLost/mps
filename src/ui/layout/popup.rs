//! Popups: boxes on top of their layer, placed beside an element, at a point, or in the
//! middle of the window. Menus, lists to choose from, tooltips, dialogs.
//!
//! A popup is a child of its layer's root, whatever it belongs to: nothing clips it, and what
//! happens in it doesn't reach the element it's beside. One whose element is in another popup
//! (a submenu) closes with that one, and counts as in it for presses outside.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum At {
    /// the middle of the window, or where left, right, top and bottom put it
    Window,
    Elem(Id),
    Point([f32; 2]),
    /// where the pointer is when it opens
    Pointer,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

impl Side {
    pub const NAMES: [(&'static str, Side); 4] = [("top", Side::Top), ("right", Side::Right), ("bottom", Side::Bottom), ("left", Side::Left)];
    pub fn name(self) -> &'static str {
        Side::NAMES.iter().find(|s| s.1 == self).unwrap().0
    }
    fn other(self) -> Side {
        match self {
            Side::Top => Side::Bottom,
            Side::Right => Side::Left,
            Side::Bottom => Side::Top,
            Side::Left => Side::Right,
        }
    }
}

/// what a press outside does (and Escape)
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dismiss {
    /// closes it, and does nothing else
    Yes,
    /// closes it, and does what it does there
    Through,
    /// nothing, but Escape closes it
    Escape,
    /// nothing: the plugin closes it
    No,
}

#[derive(Clone, Debug)]
pub struct Popup {
    pub open: bool,
    pub at: At,
    pub side: Side,
    /// along that side: 0 its start, 1 the middle, 2 its end
    pub align: u8,
    /// between it and what it's beside
    pub at_gap: f32,
    /// kept free at the window's edges
    pub edge_gap: f32,
    /// nothing else gets the pointer or the keyboard
    pub modal: bool,
    pub dismiss: Dismiss,
    /// laid over everything below it, which the pointer then can't reach
    pub dim: Option<ColorSpec>,
    /// how it looks while closed, besides see-through
    pub closed: Visual,
    /// the side it's on (the other one, for lack of room)
    pub placed: Side,
    /// `At::Pointer`, as it was when opened
    point: [f32; 2],
    /// where it is (it stays there while it fades out)
    pos: [f32; 2],
    /// its size there
    size: [f32; 2],
    /// what had the focus when it opened
    /// and whether that came by key
    before: Option<(Id, bool)>,
}

impl Default for Popup {
    fn default() -> Popup {
        Popup {
            open: false,
            at: At::Window,
            side: Side::Bottom,
            align: 0,
            at_gap: 0.0,
            edge_gap: 8.0,
            modal: false,
            dismiss: Dismiss::Yes,
            dim: None,
            closed: Visual::default(),
            placed: Side::Bottom,
            point: [0.0; 2],
            pos: [0.0; 2],
            size: [0.0; 2],
            before: None,
        }
    }
}

impl Popup {
    fn covers(&self) -> bool {
        self.modal || self.dim.is_some()
    }
}

/// where something of this size goes beside `r` (both x, y, width, height or width, height) in
/// a window: on the side asked for, or on the other if it only fits there (or fits better)
/// (`rest`: its size once it has arrived there, which decides the side)
fn beside(r: [f32; 4], size: [f32; 2], rest: [f32; 2], window: [f32; 2], p: &Popup) -> ([f32; 2], Side) {
    let (along, forward) = match p.side {
        Side::Left => (0, false),
        Side::Right => (0, true),
        Side::Top => (1, false),
        Side::Bottom => (1, true),
    };
    let across = 1 - along;
    let before = r[along] - p.at_gap - p.edge_gap;
    let after = window[along] - p.edge_gap - (r[along] + r[along + 2] + p.at_gap);
    let (here, there) = if forward { (after, before) } else { (before, after) };
    let flip = rest[along] > here && there > here;
    let (side, forward) = if flip { (p.side.other(), !forward) } else { (p.side, forward) };
    let mut at = [0.0; 2];
    at[along] = if forward { r[along] + r[along + 2] + p.at_gap } else { r[along] - p.at_gap - size[along] };
    at[across] = match p.align {
        0 => r[across],
        1 => r[across] + (r[across + 2] - size[across]) / 2.0,
        _ => r[across] + r[across + 2] - size[across],
    };
    for a in 0..2 {
        at[a] = at[a].min(window[a] - p.edge_gap - size[a]).max(p.edge_gap);
    }
    (at, side)
}

impl Ui {
    pub fn popup(&self, id: Id) -> Option<&Popup> {
        self.elems.get(&id)?.popup.as_deref()
    }

    pub fn popup_mut(&mut self, id: Id) -> Option<&mut Popup> {
        self.elems.get_mut(&id)?.popup.as_deref_mut()
    }

    /// makes a box a popup (a closed one)
    pub fn make_popup(&mut self, id: Id) {
        if let Some(e) = self.elems.get_mut(&id) {
            if e.popup.is_none() {
                self.popup_elems.push(id);
            }
            e.popup = Some(Box::default());
        }
        self.set_style(id, |_| {});
        self.dirty_layout();
        self.update_visual(id, true);
    }

    /// the most room a popup can take (its style gets this from `give_style`)
    pub(in crate::ui) fn popup_room(&self, p: &Popup) -> [f32; 2] {
        [self.window.0, self.window.1].map(|w| (w / self.scale - 2.0 * p.edge_gap).max(1.0))
    }

    /// the window or the scale changed
    pub(in crate::ui) fn popups_room_changed(&mut self) {
        let ids: Vec<Id> = self.elems.iter().filter(|(_, e)| e.popup.is_some()).map(|(i, _)| *i).collect();
        for id in ids {
            self.give_style(id);
        }
    }

    /// the layer's root an element is in
    fn layer_root_of(&self, mut id: Id) -> Option<Id> {
        loop {
            if self.is_layer_root(id) {
                return Some(id);
            }
            id = self.elems.get(&id)?.parent?;
        }
    }

    /// the popup an element is in (or is)
    pub fn popup_of(&self, mut id: Id) -> Option<Id> {
        loop {
            let e = self.elems.get(&id)?;
            if e.popup.is_some() {
                return Some(id);
            }
            id = e.parent?;
        }
    }

    /// opens it, above the popups that are open; `pointer`: where that is (units)
    pub fn open_popup(&mut self, id: Id, pointer: [f32; 2]) -> Result<(), String> {
        let Some(p) = self.popup(id) else { return Err("open: that isn't a popup".into()) };
        let (at, modal) = (p.at, p.modal);
        if self.elems[&id].parent.is_none() {
            let root = match at {
                At::Elem(a) => self.layer_root_of(a).ok_or("open: what it's at isn't in a layer")?,
                _ => return Err("open: the popup needs a parent (a layer), or an element to be at".into()),
            };
            self.adopt(root, id, None)?;
        }
        let was = p_open(self, id);
        let before = self.focus.first().map(|i| (*i, self.focus_by_key));
        let p = self.popup_mut(id).unwrap();
        p.point = pointer;
        if !was {
            p.open = true;
            p.before = before;
            self.popups.push(id);
            self.popup_cues.push((id, true));
            // (drawn last in its layer)
            let parent = self.elems[&id].parent.unwrap();
            let c = &mut self.elems.get_mut(&parent).unwrap().children;
            c.retain(|i| *i != id);
            c.push(id);
            self.relink(parent);
            if modal {
                self.set_focus(None);
            }
            self.update_visual(id, false);
        }
        self.dirty_layout();
        Ok(())
    }

    /// closes it, and those that belong to it; `by`: the user or mps did (it's told: `popup_news`)
    pub fn close_popup(&mut self, id: Id, by: Option<&'static str>) {
        if !self.popups.contains(&id) {
            return;
        }
        let inner: Vec<Id> = self
            .popups
            .iter()
            .copied()
            .filter(|i| *i != id && matches!(self.popup(*i).map(|p| p.at), Some(At::Elem(a)) if a == id || self.is_inside(a, id)))
            .collect();
        for i in inner.into_iter().rev() {
            self.close_popup(i, Some("popup"));
        }
        self.popups.retain(|i| *i != id);
        self.popup_cues.push((id, false));
        let Some(p) = self.popup_mut(id) else { return };
        p.open = false;
        let (modal, before) = (p.modal, p.before.take());
        if let Some(by) = by {
            self.popup_news.push((id, by));
        }
        // (the focus goes back to where it was)
        if self.focus.contains(&id) || (modal && self.focus.is_empty()) {
            let back = before.filter(|(b, _)| self.shows(*b) && self.elems[b].focusable && self.may_focus(*b));
            // (as it was seen there)
            let by_key = std::mem::replace(&mut self.by_key, back.is_some_and(|b| b.1));
            self.set_focus(back.map(|b| b.0));
            self.by_key = by_key;
        }
        self.update_visual(id, false);
    }

    /// closes popups whose element has gone, and forgets those that aren't shown themselves
    pub fn check_popups(&mut self) {
        for id in self.popups.clone() {
            let Some(p) = self.popup(id) else {
                self.popups.retain(|i| *i != id);
                continue;
            };
            if matches!(p.at, At::Elem(a) if !self.shows(a)) {
                self.close_popup(id, Some("anchor"));
            } else if !self.laid_out(id) {
                self.close_popup(id, None);
            }
        }
    }

    /// the topmost one that keeps the pointer from everything below it
    fn barrier(&self) -> Option<usize> {
        self.popups.iter().rposition(|i| self.popup(*i).is_some_and(|p| p.covers()))
    }

    pub fn covered(&self) -> bool {
        self.barrier().is_some()
    }

    pub fn modal(&self) -> bool {
        self.popups.iter().any(|i| self.popup(*i).is_some_and(|p| p.modal))
    }

    fn above(&self, i: usize, id: Id) -> bool {
        self.popup_of(id).and_then(|p| self.popups.iter().position(|x| *x == p)).is_some_and(|at| at >= i)
    }

    /// the pointer gets to this element (or to none), as far as popups go
    pub(in crate::ui) fn may_point(&self, id: Id) -> bool {
        self.barrier().is_none_or(|b| self.above(b, id))
    }

    /// the keyboard's focus can be on this element, as far as popups go
    pub fn may_focus(&self, id: Id) -> bool {
        let modal = self.popups.iter().rposition(|i| self.popup(*i).is_some_and(|p| p.modal));
        modal.is_none_or(|b| self.above(b, id)) && self.popup_of(id).is_none_or(|p| p_open(self, p))
    }

    /// a press on these elements (innermost first): closes the popups it's outside of, down to
    /// one it's in. True: that's all the press does.
    pub fn press_outside(&mut self, chain: &[Id]) -> bool {
        let mut within = vec![];
        let mut cur = chain.first().and_then(|i| self.popup_of(*i));
        while let Some(p) = cur.filter(|p| !within.contains(p)) {
            within.push(p);
            cur = match self.popup(p).map(|p| p.at) {
                Some(At::Elem(a)) => self.popup_of(a),
                _ => None,
            };
        }
        let over = chain.first().and_then(|i| self.layer_of(self.root_of(*i)));
        let (mut any, mut all) = (false, false);
        for id in self.popups.clone().into_iter().rev() {
            if within.contains(&id) {
                break;
            }
            let Some(p) = self.popup(id).filter(|p| p.open) else { continue };
            // (a press that closed something leaves a dialog under it open)
            if p.covers() && (any || matches!(p.dismiss, Dismiss::No | Dismiss::Escape)) {
                break;
            }
            match p.dismiss {
                Dismiss::No | Dismiss::Escape => continue,
                // (what it's at may open and close it itself)
                Dismiss::Through if matches!(p.at, At::Elem(a) if chain.contains(&a)) => continue,
                Dismiss::Through => {}
                // (what lies in a layer over it was meant)
                Dismiss::Yes => all |= over.is_none_or(|o| self.layer_of(self.root_of(id)).is_none_or(|l| o <= l)),
            }
            self.close_popup(id, Some("outside"));
            any = true;
        }
        all
    }

    /// the element at the top of its tree: a layer's root, if it's in one
    fn root_of(&self, mut id: Id) -> Id {
        while let Some(p) = self.elems.get(&id).and_then(|e| e.parent).filter(|p| *p != self.root) {
            id = p;
        }
        id
    }

    /// which layer this is the root of, counted from the bottom
    fn layer_of(&self, root: Id) -> Option<usize> {
        self.layers.iter().position(|l| l.root == Some(root))
    }

    /// closes the topmost one that can be
    pub fn escape(&mut self) -> bool {
        for id in self.popups.clone().into_iter().rev() {
            let Some(p) = self.popup(id) else { continue };
            if p.dismiss != Dismiss::No {
                self.close_popup(id, Some("escape"));
                return true;
            }
            if p.covers() {
                return false;
            }
        }
        false
    }

    /// the one that gets keys the focus has no use for: the topmost, but for those that
    /// are only there to be seen
    pub fn key_popup(&self) -> Option<Id> {
        self.popups.iter().rev().copied().find(|i| self.popup(*i).is_some_and(|p| p.modal || p.dismiss != Dismiss::No))
    }

    /// where a key takes the focus in a popup that doesn't have it yet
    pub fn focus_in(&self, popup: Id, way: Option<Way>, back: bool) -> Option<Id> {
        fn find(ui: &Ui, id: Id, wants: &dyn Fn(&FocusKeys) -> bool) -> Option<Id> {
            let e = ui.elems.get(&id).filter(|e| seen(e))?;
            if wants(&e.focus_keys) {
                return Some(id);
            }
            e.children.iter().find_map(|c| find(ui, *c, wants))
        }
        match way {
            Some(w) => {
                let scope = find(self, popup, &|k| k.arrows)?;
                let mut all = vec![];
                self.focusables(scope, &mut all);
                if matches!(w, Way::Down | Way::Right) { all.first().copied() } else { all.last().copied() }
            }
            None => {
                let scope = find(self, popup, &|k| k.tab)?;
                self.tab(scope, scope, back, true)
            }
        }
    }

    /// an element's rectangle once everything has come to rest
    fn rest(&self, id: Id) -> Option<[f32; 4]> {
        let e = self.elems.get(&id)?;
        let mut r = [e.local[0] + e.anim.offset_x.rest(), e.local[1] + e.anim.offset_y.rest(), e.local[2], e.local[3]];
        let mut p = e.parent;
        while let Some(pe) = p.and_then(|i| self.elems.get(&i)) {
            let by = pe.scroll.as_ref().map_or([0.0; 2], |s| s.to);
            r[0] += pe.local[0] + pe.anim.offset_x.rest() - by[0];
            r[1] += pe.local[1] + pe.anim.offset_y.rest() - by[1];
            p = pe.parent;
        }
        Some(r)
    }

    /// puts the popups in their places (after layout, which knows only their sizes)
    pub(in crate::ui) fn place_popups(&mut self) {
        let window = [self.window.0 / self.scale, self.window.1 / self.scale];
        let mut ids: Vec<Id> = self.popup_elems.iter().copied().filter(|i| self.elems.get(i).and_then(|e| e.popup.as_ref()).is_some_and(|p| !p.open)).collect();
        // (a submenu after the menu it's beside)
        ids.extend(&self.popups);
        for id in ids {
            let Some(e) = self.elems.get(&id) else { continue };
            let Some(p) = e.popup.as_deref() else { continue };
            let size = [e.local[2], e.local[3]];
            let rest = if self.sizing() { [e.rest[2], e.rest[3]] } else { size };
            let (pos, placed) = if !p.open {
                // (one that folds up as it closes: towards what it's beside)
                let mut pos = p.pos;
                match p.placed {
                    Side::Left => pos[0] += p.size[0] - size[0],
                    Side::Top => pos[1] += p.size[1] - size[1],
                    _ => {}
                }
                (pos, p.placed)
            } else {
                match p.at {
                    At::Elem(a) => match self.rest(a) {
                        Some(r) => beside(r, size, rest, window, p),
                        None => (p.pos, p.placed),
                    },
                    At::Point(q) => beside([q[0], q[1], 0.0, 0.0], size, rest, window, p),
                    At::Pointer => beside([p.point[0], p.point[1], 0.0, 0.0], size, rest, window, p),
                    At::Window => {
                        let i = &e.style.inset;
                        let mid = |free: bool, a: usize| if free { ((window[a] - size[a]) / 2.0).round() } else { self.tree.layout(e.node).map_or(0.0, |l| if a == 0 { l.location.x } else { l.location.y }.round()) };
                        ([mid(i.left.is_auto() && i.right.is_auto(), 0), mid(i.top.is_auto() && i.bottom.is_auto(), 1)], p.side)
                    }
                }
            };
            let e = self.elems.get_mut(&id).unwrap();
            if [e.local[0], e.local[1]] != pos {
                (e.local[0], e.local[1]) = (pos[0], pos[1]);
                (self.paint_dirty, self.reach_fresh) = (true, false);
            }
            let p = e.popup.as_deref_mut().unwrap();
            if p.open {
                (p.pos, p.placed, p.size) = (pos, placed, size);
            }
        }
    }
}

fn p_open(ui: &Ui, id: Id) -> bool {
    ui.popup(id).is_some_and(|p| p.open)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn beside(r: [f32; 4], size: [f32; 2], window: [f32; 2], p: &Popup) -> ([f32; 2], Side) {
        super::beside(r, size, size, window, p)
    }
    fn p(side: Side, align: u8) -> Popup {
        Popup { side, align, at_gap: 4.0, ..Default::default() }
    }

    #[test]
    fn places_beside() {
        let w = [800.0, 600.0];
        let r = [100.0, 100.0, 50.0, 20.0];
        assert_eq!(beside(r, [200.0, 100.0], w, &p(Side::Bottom, 0)), ([100.0, 124.0], Side::Bottom));
        assert_eq!(beside(r, [30.0, 100.0], w, &p(Side::Bottom, 1)), ([110.0, 124.0], Side::Bottom));
        assert_eq!(beside(r, [30.0, 50.0], w, &p(Side::Top, 2)), ([120.0, 46.0], Side::Top));
        assert_eq!(beside(r, [200.0, 100.0], w, &p(Side::Right, 0)), ([154.0, 100.0], Side::Right));
        // no room: the other side
        assert_eq!(beside(r, [200.0, 120.0], w, &p(Side::Top, 0)), ([100.0, 124.0], Side::Bottom));
        assert_eq!(beside([700.0, 10.0, 50.0, 20.0], [200.0, 100.0], w, &p(Side::Right, 0)), ([496.0, 10.0], Side::Left));
        // neither side has any: where there's more, but in the window
        assert_eq!(beside([0.0, 250.0, 50.0, 20.0], [200.0, 500.0], w, &p(Side::Top, 0)), ([8.0, 92.0], Side::Bottom));
        // and never past the edges
        assert_eq!(beside([790.0, 10.0, 0.0, 0.0], [200.0, 100.0], w, &p(Side::Bottom, 0)).0, [592.0, 14.0]);
    }

    /// a window with a layer, a button in it, and popups: (ui, button, popup at the button,
    /// button in it, popup at that one)
    fn ui() -> (Ui, Id, Id, Id, Id) {
        let mut ui = Ui::new();
        ui.set_window(800.0, 600.0);
        let layer = ui.add_layer("l", 0, Some("subs-2"), None).unwrap();
        let spot = |ui: &mut Ui, size: f32| {
            let id = ui.create(Kind::Box, 0);
            ui.set_style(id, |s| s.size = Size { width: Dimension::length(size), height: Dimension::length(size) });
            id
        };
        let a = spot(&mut ui, 50.0);
        ui.adopt(layer, a, None).unwrap();
        let menu = spot(&mut ui, 200.0);
        ui.make_popup(menu);
        let item = spot(&mut ui, 20.0);
        ui.adopt(menu, item, None).unwrap();
        let sub = spot(&mut ui, 100.0);
        ui.make_popup(sub);
        for i in [a, item] {
            ui.elems.get_mut(&i).unwrap().focusable = true;
        }
        ui.popup_mut(menu).unwrap().at = At::Elem(a);
        ui.popup_mut(sub).unwrap().at = At::Elem(item);
        ui.popup_mut(sub).unwrap().side = Side::Right;
        (ui, a, menu, item, sub)
    }

    #[test]
    fn shown_or_not() {
        let (mut ui, a, menu, item, sub) = ui();
        let root = ui.elems[&a].parent.unwrap();
        assert!(ui.is_shown(a) && ui.is_shown(root));
        // in a popup: while that's open
        assert!(!ui.is_shown(menu) && !ui.is_shown(item));
        ui.open_popup(menu, [0.0; 2]).unwrap();
        assert!(ui.is_shown(item) && !ui.is_shown(sub));
        // with all it's in
        ui.elems.get_mut(&root).unwrap().visible = false;
        assert!(!ui.is_shown(a) && !ui.is_shown(item));
        // nowhere yet
        let loose = ui.create(Kind::Box, 0);
        assert!(!ui.is_shown(loose));
    }

    #[test]
    fn opens_on_top_and_closes_together() {
        let (mut ui, a, menu, item, sub) = ui();
        ui.open_popup(menu, [0.0; 2]).unwrap();
        ui.open_popup(sub, [0.0; 2]).unwrap();
        ui.layout();
        assert_eq!(ui.rest(menu).unwrap(), [8.0, 50.0, 200.0, 200.0]);
        assert_eq!(ui.rest(sub).unwrap(), [28.0, 50.0, 100.0, 100.0]);
        assert_eq!(ui.hit(40.0, 60.0)[0], sub);
        assert_eq!(ui.hit(10.0, 55.0)[0], item);
        // later things in the layer stay under popups
        let late = ui.create(Kind::Box, 0);
        let root = ui.elems[&a].parent.unwrap();
        ui.adopt(root, late, None).unwrap();
        assert_eq!(ui.elems[&root].children, vec![a, late, menu, sub]);
        // a press in the menu closes the submenu only, and one outside both
        let chain = ui.hit(150.0, 200.0);
        assert_eq!(chain[0], menu);
        assert!(ui.press_outside(&chain));
        assert_eq!(ui.popups, vec![menu]);
        ui.open_popup(sub, [0.0; 2]).unwrap();
        assert!(ui.press_outside(&[]));
        assert!(ui.popups.is_empty());
        assert_eq!(ui.popup_news, vec![(sub, "outside"), (sub, "outside"), (menu, "outside")]);
        // closed: not there for the pointer, also while it fades
        ui.layout();
        assert!(ui.hit(150.0, 200.0).is_empty());
    }

    #[test]
    fn the_anchor_keeps_its_press_when_it_goes_through() {
        let (mut ui, a, menu, ..) = ui();
        ui.popup_mut(menu).unwrap().dismiss = Dismiss::Through;
        ui.open_popup(menu, [0.0; 2]).unwrap();
        assert!(!ui.press_outside(&[a]));
        assert_eq!(ui.popups, vec![menu]);
        assert!(!ui.press_outside(&[]));
        assert!(ui.popups.is_empty());
    }

    #[test]
    fn what_lies_over_it_keeps_its_press() {
        let (mut ui, a, menu, ..) = ui();
        let above = ui.add_layer("above", 0, Some("l"), None).unwrap();
        let note = ui.create(Kind::Box, 0);
        ui.adopt(above, note, None).unwrap();
        // closed either way; but a press on what's under it or beside it does nothing else
        ui.open_popup(menu, [0.0; 2]).unwrap();
        assert!(ui.press_outside(&[a]));
        ui.open_popup(menu, [0.0; 2]).unwrap();
        assert!(!ui.press_outside(&[note]));
        assert!(ui.popups.is_empty());
        // only Escape closes it
        ui.popup_mut(menu).unwrap().dismiss = Dismiss::Escape;
        ui.open_popup(menu, [0.0; 2]).unwrap();
        assert!(!ui.press_outside(&[a]) && !ui.press_outside(&[]));
        assert_eq!(ui.popups, vec![menu]);
        assert!(ui.escape());
        assert!(ui.popups.is_empty());
    }

    #[test]
    fn a_modal_one_keeps_everything_to_itself() {
        let (mut ui, a, menu, item, sub) = ui();
        ui.set_focus(Some(a));
        ui.popup_mut(menu).unwrap().modal = true;
        ui.open_popup(menu, [0.0; 2]).unwrap();
        assert!(ui.focus.is_empty() && !ui.may_focus(a) && ui.may_focus(item));
        ui.elems.get_mut(&a).unwrap().handlers = 1;
        ui.layout();
        assert!(ui.hit(5.0, 5.0).is_empty());
        // a press outside closes a list in a dialog, not the dialog
        ui.open_popup(sub, [0.0; 2]).unwrap();
        assert!(ui.press_outside(&[]));
        assert_eq!(ui.popups, vec![menu]);
        assert_eq!(ui.focus_in(menu, Some(Way::Down), false), None);
        ui.elems.get_mut(&menu).unwrap().focus_keys.arrows = true;
        assert_eq!(ui.focus_in(menu, Some(Way::Down), false), Some(item));
        ui.set_focus(Some(item));
        assert!(ui.escape());
        assert_eq!(ui.focus.first(), Some(&a));
        assert!(!ui.escape());
    }

    #[test]
    fn closes_with_what_it_is_at() {
        let (mut ui, a, menu, _, sub) = ui();
        ui.open_popup(menu, [0.0; 2]).unwrap();
        ui.open_popup(sub, [0.0; 2]).unwrap();
        ui.remove(a);
        ui.check_popups();
        assert!(ui.popups.is_empty());
        assert_eq!(ui.popup_news, vec![(sub, "popup"), (menu, "anchor")]);
    }
}
