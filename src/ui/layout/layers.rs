//! Render layers: the built-in ones (the video, the subtitles' tracks), those plugins add, and which are on screen.

use crate::ui::{Id, Kind, Ui};
use std::time::Instant;
use taffy::prelude::*;

/// the layers of the two subtitle tracks
pub const SUBS: [&str; 2] = ["subs-1", "subs-2"];

/// a render layer: its own root, drawn in order with the others
pub struct Layer {
    pub name: String,
    /// the plugin that added it (None: mps's own)
    pub owner: Option<usize>,
    /// None for mps's own layers, which plugins don't draw in
    pub root: Option<Id>,
    /// kept right next to the layer it was put by (above it: true): layers put there later go past it
    pub stuck: Option<(bool, String)>,
}

/// a layer's place in a frame's display lists
pub struct LayerRange {
    pub name: String,
    /// in `Frame::below` (under the video) rather than `Frame::items`
    pub below: bool,
    pub items: std::ops::Range<usize>,
}

impl Ui {
    /// adds a plugin's layer directly above or below another; returns its root
    #[cfg(test)]
    pub fn add_layer(&mut self, name: &str, owner: usize, above: Option<&str>, below: Option<&str>) -> Result<Id, String> {
        self.add_layer_stuck(name, owner, above, below, false)
    }

    /// add_layer, and with `stick` it stays right next to that layer: one put on the same side of it later goes past
    /// it (beyond any stuck there before it)
    pub fn add_layer_stuck(&mut self, name: &str, owner: usize, above: Option<&str>, below: Option<&str>, stick: bool) -> Result<Id, String> {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.') {
            return Err(format!("layers.add: \"{name}\" isn't a layer name (letters, digits, _ - .)"));
        }
        if self.layers.iter().any(|l| l.name == name) {
            return Err(format!("layers.add: there is already a layer called \"{name}\""));
        }
        let (at, next_to) = match (above, below) {
            (Some(a), None) => (1, a),
            (None, Some(b)) => (0, b),
            _ => return Err("layers.add: give exactly one of above and below (a layer's name)".into()),
        };
        let mut i = self.layers.iter().position(|l| l.name == next_to).ok_or_else(|| format!("layers.add: there is no layer called \"{next_to}\""))? + at;
        // (past what's stuck there, and what's stuck to that in turn)
        let mut by = vec![next_to.to_string()];
        let held = |l: &Layer, by: &[String]| l.stuck.as_ref().is_some_and(|(up, to)| *up == (at == 1) && by.contains(to));
        if at == 1 {
            while i < self.layers.len() && held(&self.layers[i], &by) {
                by.push(self.layers[i].name.clone());
                i += 1;
            }
        } else {
            while i > 0 && held(&self.layers[i - 1], &by) {
                by.push(self.layers[i - 1].name.clone());
                i -= 1;
            }
        }
        let style = Style {
            position: Position::Absolute,
            inset: taffy::Rect { left: LengthPercentageAuto::length(0.0), top: LengthPercentageAuto::length(0.0), right: LengthPercentageAuto::auto(), bottom: LengthPercentageAuto::auto() },
            size: Size { width: Dimension::percent(1.0), height: Dimension::percent(1.0) },
            ..Default::default()
        };
        let id = self.create(Kind::Box, owner);
        self.set_style(id, move |st| *st = style.clone());
        self.layers.insert(i, Layer { name: name.to_string(), owner: Some(owner), root: Some(id), stuck: stick.then(|| (at == 1, next_to.to_string())) });
        // (the window root holds the layers' roots in their order)
        let before = self.layers[..i].iter().filter(|l| l.root.is_some()).count();
        let root = self.root;
        let p = self.elems.get_mut(&root).unwrap();
        p.children.insert(before, id);
        self.elems.get_mut(&id).unwrap().parent = Some(root);
        self.relink(root);
        self.dirty_layout();
        Ok(id)
    }

    /// takes a plugin's layer away, with everything in it
    pub fn remove_layer(&mut self, name: &str) -> Vec<Id> {
        let Some(i) = self.layers.iter().position(|l| l.name == name && l.root.is_some()) else { return vec![] };
        let l = self.layers.remove(i);
        let root = l.root.unwrap();
        // (a layer's root isn't removable on its own: see remove)
        self.save_slots(root);
        self.detach(root);
        let mut gone = vec![];
        let mut stack = vec![root];
        while let Some(x) = stack.pop() {
            if let Some(e) = self.elems.remove(&x) {
                let _ = self.tree.remove(e.node);
                self.themed.remove(&x);
                stack.extend(e.children);
                gone.push(x);
            }
        }
        self.clean_slots();
        self.dirty_layout();
        gone
    }

    pub fn is_layer_root(&self, id: Id) -> bool {
        self.layers.iter().any(|l| l.root == Some(id))
    }

    pub(in crate::ui) fn below_video(&self, name: &str) -> bool {
        let v = self.layers.iter().position(|l| l.name == "video").unwrap_or(0);
        self.layers.iter().position(|l| l.name == name).is_some_and(|i| i < v)
    }

    /// whether an element is shown: it and all it's in are visible, in open popups, and in a layer. (Faded or scrolled
    /// out of sight counts as shown: `on_screen` tells that)
    pub fn is_shown(&self, id: Id) -> bool {
        let mut at = id;
        loop {
            let Some(e) = self.elems.get(&at).filter(|e| e.visible && e.popup.as_ref().is_none_or(|p| p.open)) else { return false };
            match e.parent {
                Some(p) => at = p,
                None => return at == self.root || self.is_layer_root(at),
            }
        }
    }

    /// whether something of an element can be seen: it and what it's in are shown, not faded
    /// out, and not scrolled or moved out of sight
    pub fn on_screen(&self, id: Id, now: Instant) -> bool {
        let mut at = id;
        let (mut x, mut y, mut size) = (0.0, 0.0, None);
        loop {
            let Some(e) = self.elems.get(&at) else { return false };
            let o = &e.anim.opacity;
            if !e.visible || (o.rest() <= 0.0 && (o.to <= 0.0 || o.done(now)) && o.value(now) <= 0.001) {
                return false;
            }
            let [w, h] = *size.get_or_insert([e.local[2], e.local[3]]);
            if at != id && (e.clip || e.scroll.is_some()) {
                let s = e.scroll.as_ref().map_or([0.0; 2], |s| { let p = s.pos.value(now); [p[0], p[1]] });
                (x, y) = (x - s[0], y - s[1]);
                if x > e.local[2] || y > e.local[3] || x + w < 0.0 || y + h < 0.0 {
                    return false;
                }
            }
            let own = e.anim.at(&e.local, now);
            (x, y) = (x + own[0], y + own[1]);
            match e.parent {
                Some(p) => at = p,
                None if at == self.root || self.is_layer_root(at) => break,
                None => return false,
            }
        }
        let [w, h] = size.unwrap_or_default();
        x <= self.window.0 / self.scale && y <= self.window.1 / self.scale && x + w >= 0.0 && y + h >= 0.0
    }
}
