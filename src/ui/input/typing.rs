//! Typing into elements: their fields of text, the caret, and where an input method's window goes.

use crate::ui::input::edit;
use crate::ui::{Id, Kind, Ui};
use std::time::Instant;

/// the text being typed into, for the system's input methods
#[derive(Clone, PartialEq, Debug)]
pub struct TextInput {
    pub elem: Id,
    /// the text around the caret (none of a password's), and the selection's ends in it
    pub text: Option<(String, usize, usize)>,
    /// the caret in the window: x, y, width, height in logical pixels
    pub rect: [i32; 4],
}

/// how wide an input is, unless the plugin or the box it's in says otherwise
pub(in crate::ui) const INPUT_WIDTH: f32 = 200.0;

impl Ui {
    pub fn input(&self, id: Id) -> Option<&edit::Input> {
        match &self.elems.get(&id)?.kind {
            Kind::Input(i) => Some(i),
            _ => None,
        }
    }

    pub fn input_mut(&mut self, id: Id) -> Option<&mut edit::Input> {
        match &mut self.elems.get_mut(&id)?.kind {
            Kind::Input(i) => Some(i),
            _ => None,
        }
    }

    /// an input's text or caret changed: lays it out again, and the caret stops blinking a while
    pub fn touch_input(&mut self, id: Id) {
        if let Some(i) = self.input_mut(id) {
            i.since = Instant::now();
            let tall = i.rows.laid.height;
            self.shape_input(id);
            // (one of several lines grows with them)
            if self.input(id).is_some_and(|i| i.rows.laid.height != tall) {
                self.content_changed(id);
            }
        }
    }

    /// scrolls what an input is in so its caret shows
    pub fn show_caret(&mut self, id: Id) {
        self.layout();
        let (Some(i), Some(e)) = (self.input(id), self.elems.get(&id)) else { return };
        if let (true, Some((row, x))) = (i.field.multiline, i.caret()) {
            let at = [e.content[0] + x, e.content[1] + i.top(row), edit::CARET, i.style.size * i.style.line_height];
            self.reveal_part(id, Some(at));
        }
    }

    pub(in crate::ui) fn shape_input(&mut self, id: Id) {
        let Ui { elems, fonts, .. } = self;
        let Some(e) = elems.get_mut(&id) else { return };
        if let Kind::Input(i) = &mut e.kind {
            i.shape(fonts, e.content[2], e.is_focused);
            self.dirty_paint();
        }
    }

    /// the place in an input's text at a point (units, in the window)
    pub fn input_at(&self, id: Id, (x, y): (f32, f32)) -> usize {
        let (Some(i), Some(e), Some(r)) = (self.input(id), self.elems.get(&id), self.absolute(id)) else { return 0 };
        i.at_point(x - r[0] - e.content[0] + i.shift, y - r[1] - e.content[1])
    }

    /// what the system's input methods are told, while text is typed into
    pub fn text_input(&mut self) -> Option<TextInput> {
        /// (a message holds at most 4000 bytes of it: text-input-unstable-v3)
        const AROUND: usize = 1500;
        let id = *self.focus.first()?;
        self.input(id)?;
        self.layout();
        let (i, r, e) = (self.input(id)?, self.absolute(id)?, &self.elems[&id]);
        let (top, along) = i.caret().map(|(row, x)| (i.top(row), x)).or(i.composed().first().map(|c| (c.0, c.1))).unwrap_or_default();
        let (x, y) = (r[0] + e.content[0] - i.shift + along, r[1] + e.content[1] + top);
        let k = self.scale;
        let f = &i.field;
        let text = (!f.password).then(|| {
            let t = f.text();
            let (caret, anchor) = (f.caret(), f.anchor());
            let mut from = caret.saturating_sub(AROUND);
            let mut to = (caret + AROUND).min(t.len());
            while !t.is_char_boundary(from) {
                from += 1;
            }
            while !t.is_char_boundary(to) {
                to -= 1;
            }
            (t[from..to].to_string(), caret - from, anchor.clamp(from, to) - from)
        });
        let rect = [x * k, (y + i.rows.tall[0]) * k, edit::CARET * k, (i.rows.tall[1] - i.rows.tall[0]) * k].map(|v| v.round() as i32);
        Some(TextInput { elem: id, text, rect })
    }
}
