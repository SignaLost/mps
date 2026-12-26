//! Slots: boxes of one plugin that others put elements in, each with a number that says where.
//! A slot outlives its box: what others put in waits (undrawn) for the next one of that name,
//! so a plugin can rebuild its interface under them.

use super::{Id, Ui};

pub struct Slot {
    /// "base:controls.right"
    pub name: String,
    pub owner: usize,
    /// the box (None: there's none at the moment)
    pub at: Option<Id>,
    /// in their order
    items: Vec<(Id, f64)>,
}

impl Ui {
    pub fn slot(&self, name: &str) -> Option<&Slot> {
        self.slots.iter().find(|s| s.name == name)
    }

    /// makes `at` the slot's box; what's in the slot already moves there
    pub fn make_slot(&mut self, name: &str, owner: usize, at: Id) -> Result<(), String> {
        let Some(e) = self.elems.get(&at) else { return Err("the element was removed".into()) };
        if !matches!(e.kind, super::Kind::Box) {
            return Err("a slot is a box".into());
        }
        if let Some(s) = self.slots.iter().find(|s| s.at == Some(at) && s.name != name) {
            return Err(format!("that box is the slot \"{}\" already", s.name));
        }
        let i = self.slots.iter().position(|s| s.name == name).unwrap_or_else(|| {
            self.slots.push(Slot { name: name.into(), owner, at: None, items: vec![] });
            self.slots.len() - 1
        });
        if self.slots[i].items.iter().any(|(id, _)| *id == at || self.is_inside(at, *id)) {
            return Err("that box is in the slot itself".into());
        }
        self.slots[i].at = Some(at);
        for (id, _) in self.slots[i].items.clone() {
            self.adopt(at, id, None)?;
        }
        Ok(())
    }

    /// puts an element in a slot: lower numbers come first. Gives one that has the same number
    pub fn fill_slot(&mut self, name: &str, id: Id, order: f64) -> Result<Option<Id>, String> {
        let i = self.slots.iter().position(|s| s.name == name).ok_or("the slot is gone")?;
        let e = self.elems.get(&id).ok_or("the element was removed")?;
        if e.popup.is_some() || id == self.root || self.is_layer_root(id) {
            return Err("that can't go in a slot".into());
        }
        let at = self.slots[i].at;
        if at.is_some_and(|at| at == id || self.is_inside(at, id)) {
            return Err("an element can't go inside itself".into());
        }
        self.leave_slots(id, None);
        let items = &mut self.slots[i].items;
        let tie = items.iter().find(|x| x.1 == order).map(|x| x.0);
        let after = items.partition_point(|x| x.1 <= order);
        items.insert(after, (id, order));
        match at {
            Some(at) => self.adopt(at, id, None)?,
            None => self.detach(id),
        }
        Ok(tie)
    }

    /// out of the tree, and out of its slot
    pub fn take_out(&mut self, id: Id) {
        self.leave_slots(id, None);
        self.detach(id);
    }

    /// an element goes elsewhere (`to`: its new parent)
    pub(super) fn leave_slots(&mut self, id: Id, to: Option<Id>) {
        for s in self.slots.iter_mut().filter(|s| to.is_none() || s.at != to) {
            s.items.retain(|x| x.0 != id);
        }
    }

    /// puts a slot's box in order: what its owner put in it directly, then what's in the slot
    pub(super) fn arrange_slot(&mut self, at: Id) {
        let Some(s) = self.slots.iter().find(|s| s.at == Some(at)) else { return };
        let place = |id: &Id| s.items.iter().position(|x| x.0 == *id).map_or(0, |i| i + 1);
        let Some(mut c) = self.elems.get(&at).map(|e| e.children.clone()) else { return };
        c.sort_by_key(|id| if self.elems.get(id).is_some_and(|e| e.popup.is_some()) { usize::MAX } else { place(id) });
        self.elems.get_mut(&at).unwrap().children = c;
    }

    /// before `root` and everything in it is removed: what others put in the slots there stays
    pub(super) fn save_slots(&mut self, root: Id) {
        let mut saved = vec![];
        for i in 0..self.slots.len() {
            let Some(at) = self.slots[i].at else { continue };
            if at != root && !self.is_inside(at, root) {
                continue;
            }
            self.slots[i].at = None;
            let owner = self.slots[i].owner;
            saved.extend(self.slots[i].items.iter().map(|x| x.0).filter(|id| self.elems.get(id).is_some_and(|e| e.owner != Some(owner))));
        }
        for id in saved {
            self.detach(id);
        }
    }

    /// after elements were removed
    pub(super) fn clean_slots(&mut self) {
        let elems = &self.elems;
        for s in &mut self.slots {
            s.items.retain(|x| elems.contains_key(&x.0));
        }
    }

    pub(super) fn remove_slots_of(&mut self, plugin: usize) {
        self.slots.retain(|s| s.owner != plugin);
    }
}

#[cfg(test)]
mod tests {
    use super::super::Kind;
    use super::*;

    /// a bar of plugin 0 with a slot in it
    fn bar(ui: &mut Ui) -> (Id, Id) {
        let bar = ui.create(Kind::Box, 0);
        let group = ui.create(Kind::Box, 0);
        let root = ui.root;
        ui.adopt(root, bar, None).unwrap();
        ui.adopt(bar, group, None).unwrap();
        ui.make_slot("a:right", 0, group).unwrap();
        (bar, group)
    }

    #[test]
    fn numbers_say_where() {
        let mut ui = Ui::new();
        let (_, group) = bar(&mut ui);
        let e: Vec<Id> = (0..5).map(|i| ui.create(Kind::Box, i % 2)).collect();
        assert_eq!(ui.fill_slot("a:right", e[0], 100.0), Ok(None));
        assert_eq!(ui.fill_slot("a:right", e[1], 30.0), Ok(None));
        assert_eq!(ui.fill_slot("a:right", e[2], 100.0), Ok(Some(e[0])));
        ui.adopt(group, e[3], None).unwrap();
        assert_eq!(ui.elems[&group].children, [e[3], e[1], e[0], e[2]]);
        // again: elsewhere in it
        assert_eq!(ui.fill_slot("a:right", e[1], 101.0), Ok(None));
        assert_eq!(ui.elems[&group].children, [e[3], e[0], e[2], e[1]]);
        // taken out
        ui.take_out(e[0]);
        ui.remove(e[2]);
        assert_eq!(ui.elems[&group].children, [e[3], e[1]]);
        assert!(ui.fill_slot("a:right", group, 1.0).is_err());
        assert!(ui.fill_slot("a:left", e[4], 1.0).is_err());
    }

    #[test]
    fn outlives_its_box() {
        let mut ui = Ui::new();
        let (first, group) = bar(&mut ui);
        let (own, other, late) = (ui.create(Kind::Box, 0), ui.create(Kind::Box, 1), ui.create(Kind::Box, 1));
        ui.fill_slot("a:right", own, 10.0).unwrap();
        ui.fill_slot("a:right", other, 20.0).unwrap();
        let gone = ui.remove(first);
        assert!(gone.contains(&group) && gone.contains(&own) && !gone.contains(&other));
        assert_eq!(ui.elems[&other].parent, None);
        ui.fill_slot("a:right", late, 5.0).unwrap();
        let (_, group) = bar(&mut ui);
        assert_eq!(ui.elems[&group].children, [late, other]);
        // to another box, while the first one is there
        let elsewhere = ui.create(Kind::Box, 0);
        ui.make_slot("a:right", 0, elsewhere).unwrap();
        assert_eq!(ui.elems[&elsewhere].children, [late, other]);
        assert!(ui.elems[&group].children.is_empty());
        // and without its plugin
        ui.remove_owned_by(0);
        assert!(ui.slots.is_empty() && ui.elems.contains_key(&other) && ui.elems[&other].parent.is_none());
    }
}
