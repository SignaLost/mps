//! Editing text, one line or several: the caret, the selection, what keys do, undo. Positions are
//! bytes into the text, always between whole characters (as people see them: graphemes).

use crate::ui::text::{Fonts, Row, Rows, TextStyle};
use crate::ui::ColorSpec;
use std::time::Instant;
use unicode_segmentation::UnicodeSegmentation;

/// what a key did in a text field
#[derive(Debug, PartialEq)]
pub enum Did {
    /// nothing: the key isn't one the field uses
    Nothing,
    /// the caret or the selection, at most
    Moved,
    Changed,
    Submit,
    Leave,
    Copy(String),
    Cut(String),
    Paste,
}

#[derive(Clone, Default, Debug)]
pub struct Field {
    text: String,
    caret: usize,
    /// the selection's other end (the same as the caret: nothing is selected)
    anchor: usize,
    undo: Vec<(String, usize, usize)>,
    redo: Vec<(String, usize, usize)>,
    /// the caret after the last typed character: typing on from there is undone with it
    typing: Option<usize>,
    /// shows dots, can't be copied from
    pub password: bool,
    /// the most characters it takes
    pub max: Option<usize>,
    /// Enter starts a new line
    pub multiline: bool,
}

const UNDO: usize = 200;

/// text an input method is still composing, shown at the caret
#[derive(Clone, Debug, PartialEq)]
pub struct Preedit {
    pub text: String,
    /// its caret, or the part it marks (bytes); None: no caret shows
    pub cursor: Option<(usize, usize)>,
}

/// the width of the caret, in units
pub const CARET: f32 = 1.5;
const DOT: &str = "•";

/// an element that text is typed into: the text, and how it's drawn
#[derive(Clone)]
pub struct Input {
    pub field: Field,
    pub style: TextStyle,
    /// shown while it's empty
    pub placeholder: String,
    /// None: from the text's colour
    pub caret_color: Option<ColorSpec>,
    pub selection_color: Option<ColorSpec>,
    pub placeholder_color: Option<ColorSpec>,
    pub preedit: Option<Preedit>,
    pub rows: Rows,
    /// where Up and Down go along, and the caret they left there
    goal: Option<(f32, usize)>,
    /// how far its text is moved to the left, so the caret shows (or to the right: aligned)
    pub shift: f32,
    /// the last time anything happened: the caret blinks from then
    pub since: Instant,
}

impl Input {
    pub fn new(style: TextStyle) -> Input {
        Input {
            field: Field::default(),
            style,
            placeholder: String::new(),
            caret_color: None,
            selection_color: None,
            placeholder_color: None,
            preedit: None,
            rows: Rows::default(),
            goal: None,
            shift: 0.0,
            since: Instant::now(),
        }
    }

    /// its placeholder shows
    pub fn empty(&self) -> bool {
        self.field.text.is_empty() && self.preedit.is_none()
    }

    /// a place in the text, in what's shown (dots, and what's being composed)
    fn shown_at(&self, at: usize) -> usize {
        let dots = if self.field.password { self.field.count(at) * DOT.len() } else { at };
        dots + self.preedit.as_ref().filter(|_| at > self.field.caret).map_or(0, |p| p.text.len())
    }

    /// lays its text out again for a box `width` wide; `focused`: the caret has to show
    pub fn shape(&mut self, fonts: &mut Fonts, width: f32, focused: bool) {
        let (s, empty) = (self.shown(), self.empty());
        self.rows = self.lay(fonts, &s, width);
        if empty {
            // (the caret goes where the text will)
            let x = if self.field.multiline { self.rows.rows[0].stops[0].1 } else { 0.0 };
            self.rows.rows.truncate(1);
            self.rows.rows[0].stops = vec![(0, x)];
        }
        if self.field.multiline {
            self.shift = 0.0;
            return;
        }
        let (room, long) = ((width - CARET).max(0.0), self.rows.laid.width);
        self.shift = if long <= room {
            // (an empty one's caret sits by the placeholder's start)
            (long - room) * [0.0, 0.5, 1.0][self.style.align.min(2) as usize]
        } else if focused {
            let x = self.caret().unwrap_or_else(|| self.place(self.field.caret)).1;
            self.shift.clamp(x - room, x).clamp(0.0, long - room)
        } else {
            0.0
        };
    }

    /// what's drawn: the placeholder, dots, or the text with what's being composed in it
    fn shown(&self) -> String {
        if self.empty() {
            return self.placeholder.clone();
        }
        let f = &self.field;
        let mut s = if f.password { DOT.repeat(f.count(f.text.len())) } else { f.text.clone() };
        if let Some(p) = &self.preedit {
            s.insert_str(self.shown_at(f.caret), &p.text);
        }
        s
    }

    fn lay(&self, fonts: &mut Fonts, s: &str, width: f32) -> Rows {
        if self.field.multiline {
            return fonts.rows(s, &self.style, (width - CARET).max(1.0));
        }
        // (a placeholder can have line breaks)
        let l = fonts.line(&s.replace('\n', " "), &TextStyle { align: 0, ..self.style.clone() });
        Rows { rows: vec![Row { stops: l.stops, y: 0.0, wrapped: false }], laid: l.laid, tall: l.tall }
    }

    /// how tall it is in a box `width` wide
    pub fn height(&self, fonts: &mut Fonts, width: f32) -> f32 {
        if self.field.multiline { self.lay(fonts, &self.shown(), width).laid.height } else { self.style.size * self.style.line_height }
    }

    fn row_of(&self, at: usize) -> usize {
        // (where one ends and the next begins without a line break, it's the next)
        self.rows.rows.iter().rposition(|r| r.stops[0].0 <= at).unwrap_or(0)
    }
    /// where a place in what's shown is: its row, and from the start of the line
    fn place_shown(&self, at: usize) -> (usize, f32) {
        let n = self.row_of(at);
        (n, self.rows.rows.get(n).and_then(|r| r.stops.iter().rev().find(|s| s.0 <= at)).map_or(0.0, |s| s.1))
    }
    /// where a place in the text is
    pub fn place(&self, at: usize) -> (usize, f32) {
        self.place_shown(self.shown_at(at))
    }
    /// where the caret is
    pub fn caret(&self) -> Option<(usize, f32)> {
        match &self.preedit {
            Some(p) => p.cursor.filter(|(a, b)| a == b).map(|(a, _)| self.place_shown(self.shown_at(self.field.caret) + a)),
            None => Some(self.place(self.field.caret)),
        }
    }
    /// from the top of the text to that of a row
    pub fn top(&self, row: usize) -> f32 {
        self.rows.rows.get(row).map_or(0.0, |r| r.y)
    }
    /// what's between two places in what's shown, row by row: its top, from x to x
    fn between(&self, a: usize, b: usize) -> Vec<(f32, f32, f32)> {
        if a == b {
            return vec![];
        }
        let (from, to) = (self.place_shown(a), self.place_shown(b));
        let end = |r: &Row| r.stops.last().map_or(0.0, |s| s.1);
        (from.0..=to.0)
            .filter_map(|n| {
                let r = self.rows.rows.get(n)?;
                let x0 = if n == from.0 { from.1 } else { r.stops[0].1 };
                // (a bit more for the line break, so an empty line shows, too)
                let x1 = if n == to.0 { to.1 } else { end(r) + if r.wrapped { 0.0 } else { self.style.size * 0.3 } };
                (x0 != x1).then_some((r.y, x0, x1))
            })
            .collect()
    }
    /// the part that's marked: the selection, or the input method's
    pub fn marked(&self) -> Vec<(f32, f32, f32)> {
        let (a, b) = match &self.preedit {
            Some(p) => {
                let at = self.shown_at(self.field.caret);
                match p.cursor {
                    Some((a, b)) => (at + a.min(b), at + b.max(a)),
                    None => return vec![],
                }
            }
            None => {
                let (a, b) = self.field.range();
                (self.shown_at(a), self.shown_at(b))
            }
        };
        self.between(a, b)
    }
    /// the text being composed, which is underlined
    pub fn composed(&self) -> Vec<(f32, f32, f32)> {
        let Some(p) = &self.preedit else { return vec![] };
        let at = self.shown_at(self.field.caret);
        self.between(at, at + p.text.len())
    }
    /// the place in the text nearest to `x` in a row (from the start of the line)
    fn in_row(&self, row: usize, x: f32) -> usize {
        let Some(r) = self.rows.rows.get(row) else { return 0 };
        // (the end of one that goes on is the next one's start)
        let stops = if r.wrapped { &r.stops[..r.stops.len().max(2) - 1] } else { &r.stops[..] };
        let near = stops.iter().min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())).map_or(0, |s| s.0);
        let f = &self.field;
        let n = f.text.len();
        f.text.grapheme_indices(true).map(|(i, _)| i).chain([n]).take_while(|i| self.shown_at(*i) <= near).last().unwrap_or(0)
    }
    /// the place in the text nearest to a point, from the text's top left
    pub fn at_point(&self, x: f32, y: f32) -> usize {
        self.in_row(self.rows.rows.iter().rposition(|r| r.y <= y).unwrap_or(0), x)
    }

    /// a key press (see `Field::key`). What goes by the lines as they're drawn is done here
    pub fn key(&mut self, name: &str, text: Option<&str>) -> Did {
        if !self.field.multiline || self.preedit.is_some() {
            return self.field.key(name, text);
        }
        let key = plain(name, text);
        let (key, shift) = key.strip_prefix("Shift+").map_or((&*key, false), |k| (k, true));
        const PAGE: usize = 10;
        // (further than any line goes, and still told apart from what's next to it)
        const FAR: f32 = 1e5;
        let (row, x) = self.place(self.field.caret);
        let last = self.rows.rows.len() - 1;
        let to = match key {
            "Up" if row == 0 => 0,
            "Down" if row == last => self.field.text.len(),
            "Up" | "Down" | "PageUp" | "PageDown" => {
                let x = self.goal.filter(|g| g.1 == self.field.caret).map_or(x, |g| g.0);
                let to = match key {
                    "Up" => row - 1,
                    "Down" => row + 1,
                    "PageUp" => row.saturating_sub(PAGE),
                    _ => (row + PAGE).min(last),
                };
                self.field.go(self.in_row(to, x), shift);
                self.goal = Some((x, self.field.caret));
                return Did::Moved;
            }
            "Home" => self.in_row(row, -FAR),
            "End" => self.in_row(row, FAR),
            "Enter" | "KPEnter" => {
                self.field.insert("\n", true);
                return Did::Changed;
            }
            "Ctrl+Enter" | "Ctrl+KPEnter" => return Did::Submit,
            "Ctrl+Home" | "Ctrl+End" => if key == "Ctrl+Home" { 0 } else { self.field.text.len() },
            // (Ctrl comes first in a key's name)
            "Ctrl+Shift+Home" | "Ctrl+Shift+End" => {
                self.field.go(if key == "Ctrl+Shift+Home" { 0 } else { self.field.text.len() }, true);
                return Did::Moved;
            }
            _ => return self.field.key(name, text),
        };
        // (at the first or the last already: the key is for something else)
        if matches!(key, "Up" | "Down") && to == self.field.caret && (shift || self.field.anchor == to) {
            return Did::Nothing;
        }
        self.field.go(to, shift);
        Did::Moved
    }
}

impl Field {
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn caret(&self) -> usize {
        self.caret
    }
    /// the selection's other end
    pub fn anchor(&self) -> usize {
        self.anchor
    }
    /// the selection, first end first
    pub fn range(&self) -> (usize, usize) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }
    pub fn selected(&self) -> &str {
        let (a, b) = self.range();
        &self.text[a..b]
    }

    /// other text altogether (from the plugin), with the caret at its end
    pub fn set(&mut self, text: &str) {
        if text == self.text {
            return;
        }
        self.text = self.clean(text);
        self.caret = self.text.len();
        self.anchor = self.caret;
        self.undo.clear();
        self.redo.clear();
        self.typing = None;
    }

    /// one line only, or several
    pub fn set_multiline(&mut self, on: bool) {
        self.multiline = on;
        let text = self.clean(&self.text);
        self.set(&text);
    }

    /// a text as it can be in here
    fn clean(&self, s: &str) -> String {
        if !self.multiline {
            return one_line(s);
        }
        s.replace("\r\n", "\n").chars().map(|c| if c == '\r' { '\n' } else if c == '\t' { ' ' } else { c }).filter(|c| *c == '\n' || !c.is_control()).collect()
    }

    /// the line (up to its break) at a position
    pub fn paragraph(&self, at: usize) -> (usize, usize) {
        if !self.multiline {
            return (0, self.text.len());
        }
        (self.text[..at].rfind('\n').map_or(0, |i| i + 1), self.text[at..].find('\n').map_or(self.text.len(), |i| at + i))
    }

    /// moves the caret; `select`: the selection's other end stays
    pub fn go(&mut self, to: usize, select: bool) {
        self.caret = self.nearest(to);
        if !select {
            self.anchor = self.caret;
        }
        self.typing = None;
    }

    pub fn select(&mut self, from: usize, to: usize) {
        self.anchor = self.nearest(from);
        self.caret = self.nearest(to);
        self.typing = None;
    }

    /// the boundary between characters at or before a position
    fn nearest(&self, at: usize) -> usize {
        if at >= self.text.len() {
            return self.text.len();
        }
        self.text.grapheme_indices(true).map(|(i, _)| i).take_while(|i| *i <= at).last().unwrap_or(0)
    }

    /// the byte position after `n` characters
    pub fn at(&self, n: usize) -> usize {
        self.text.grapheme_indices(true).nth(n).map_or(self.text.len(), |(i, _)| i)
    }
    /// how many characters there are before a byte position
    pub fn count(&self, to: usize) -> usize {
        self.text[..to].graphemes(true).count()
    }

    /// the word (or space, or punctuation) at a position
    pub fn word(&self, at: usize) -> (usize, usize) {
        if self.password {
            return (0, self.text.len());
        }
        let mut last = (0, 0);
        for (i, w) in self.text.split_word_bound_indices() {
            last = (i, i + w.len());
            if at < last.1 {
                break;
            }
        }
        last
    }

    fn before(&self, word: bool) -> usize {
        let t = &self.text[..self.caret];
        if word {
            if self.password {
                return 0;
            }
            return t.split_word_bound_indices().rfind(|(_, w)| !w.trim().is_empty()).map_or(0, |(i, _)| i);
        }
        t.grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
    }

    /// (a word on: to the start of the next one)
    fn after(&self, word: bool) -> usize {
        let t = &self.text[self.caret..];
        let end = self.text.len();
        if word {
            if self.password {
                return end;
            }
            return t.split_word_bound_indices().skip(1).find(|(_, w)| !w.trim().is_empty()).map_or(end, |(i, _)| self.caret + i);
        }
        t.grapheme_indices(true).nth(1).map_or(end, |(i, _)| self.caret + i)
    }

    fn remember(&mut self) {
        if self.undo.len() >= UNDO {
            self.undo.remove(0);
        }
        self.undo.push((self.text.clone(), self.caret, self.anchor));
        self.redo.clear();
    }

    fn replace(&mut self, a: usize, b: usize, with: &str) {
        self.text.replace_range(a..b, with);
        self.caret = a + with.len();
        // (what was typed may join with what's next to it into one character)
        if self.nearest(self.caret) != self.caret {
            self.caret = self.after_join(self.caret);
        }
        self.anchor = self.caret;
    }
    fn after_join(&self, at: usize) -> usize {
        self.text.grapheme_indices(true).map(|(i, _)| i).find(|i| *i >= at).unwrap_or(self.text.len())
    }

    /// puts text in place of the selection, as much of it as fits; `typed`: one key's
    pub fn insert(&mut self, s: &str, typed: bool) -> bool {
        let mut s = self.clean(s);
        let (a, b) = self.range();
        if let Some(max) = self.max {
            let left = max.saturating_sub(self.text.graphemes(true).count() - self.text[a..b].graphemes(true).count());
            s = s.graphemes(true).take(left).collect();
        }
        if s.is_empty() {
            return false;
        }
        // (a run of typing is one step back; a new word starts another)
        let goes_on = typed && a == b && self.typing == Some(a) && !(s == " " && !self.text[..a].ends_with(' '));
        if !goes_on {
            self.remember();
        }
        self.redo.clear();
        self.replace(a, b, &s);
        self.typing = typed.then_some(self.caret);
        true
    }

    fn delete(&mut self, to: usize) -> bool {
        let (mut a, mut b) = self.range();
        if a == b {
            (a, b) = (self.caret.min(to), self.caret.max(to));
        }
        if a == b {
            return false;
        }
        self.remember();
        self.replace(a, b, "");
        self.typing = None;
        true
    }

    /// what an input method did: text around the selection taken away (bytes before and
    /// after it), then text put in; `composes`: text in the making takes the selection's place
    pub fn compose(&mut self, before: usize, after: usize, commit: &str, composes: bool) -> bool {
        let mut changed = false;
        if before + after > 0 {
            let (a, b) = self.range();
            let (mut from, mut to) = (a.saturating_sub(before), (b + after).min(self.text.len()));
            while !self.text.is_char_boundary(from) {
                from -= 1;
            }
            while !self.text.is_char_boundary(to) {
                to += 1;
            }
            if (from, to) != (a, b) {
                self.remember();
                self.text.replace_range(b..to, "");
                self.text.replace_range(from..a, "");
                self.caret -= a - from;
                self.anchor -= a - from;
                changed = true;
            }
        }
        if composes && self.caret != self.anchor {
            changed |= self.delete(self.caret);
        }
        if !commit.is_empty() {
            changed |= self.insert(commit, false);
        }
        // (input methods answer every key, mostly with nothing: that's no end of a run of typing)
        if changed || composes {
            self.typing = None;
        }
        changed
    }

    fn step(&mut self, back: bool) -> bool {
        let Some(s) = (if back { self.undo.pop() } else { self.redo.pop() }) else { return false };
        let now = (std::mem::replace(&mut self.text, s.0), self.caret, self.anchor);
        (self.caret, self.anchor) = (s.1, s.2);
        if back { &mut self.redo } else { &mut self.undo }.push(now);
        self.typing = None;
        true
    }

    /// a key press: its name (see window/input/keys.rs) and the text it types
    pub fn key(&mut self, name: &str, text: Option<&str>) -> Did {
        let name = &*plain(name, text);
        let changed = |c: bool| if c { Did::Changed } else { Did::Moved };
        let (a, b) = self.range();
        // moving, with Shift to select and Ctrl for words
        let (mut key, mut ctrl, mut shift) = (name, false, false);
        loop {
            if let Some(k) = key.strip_prefix("Ctrl+").filter(|k| !k.is_empty()) {
                (key, ctrl) = (k, true);
            } else if let Some(k) = key.strip_prefix("Shift+").filter(|k| !k.is_empty()) {
                (key, shift) = (k, true);
            } else {
                break;
            }
        }
        match key {
            "Left" | "Right" => {
                let left = key == "Left";
                // (out of a selection: to its end on that side)
                let to = if a != b && !shift && !ctrl {
                    if left { a } else { b }
                } else if left {
                    self.before(ctrl)
                } else {
                    self.after(ctrl)
                };
                self.go(to, shift);
                return Did::Moved;
            }
            "Home" => {
                self.go(0, shift);
                return Did::Moved;
            }
            "End" => {
                self.go(self.text.len(), shift);
                return Did::Moved;
            }
            "Backspace" => {
                let to = self.before(ctrl);
                return changed(self.delete(to));
            }
            "Delete" if shift => return self.take(true),
            "Delete" => {
                let to = self.after(ctrl);
                return changed(self.delete(to));
            }
            "Insert" if shift => return Did::Paste,
            "Insert" if ctrl => return self.take(false),
            "Enter" | "KPEnter" if !ctrl && !shift => return Did::Submit,
            "Escape" if !ctrl && !shift => return Did::Leave,
            _ => {}
        }
        if ctrl {
            return match key {
                "a" | "A" => {
                    self.select(0, self.text.len());
                    Did::Moved
                }
                "c" | "C" => self.take(false),
                "x" | "X" => self.take(true),
                "v" | "V" => Did::Paste,
                "z" => changed(self.step(true)),
                "Z" | "y" | "Y" => changed(self.step(false)),
                _ => Did::Nothing,
            };
        }
        if name.starts_with("Alt+") || name.starts_with("Super+") {
            return Did::Nothing;
        }
        match text {
            Some(t) if !t.is_empty() && !t.chars().any(|c| c.is_control()) => changed(self.insert(t, true)),
            _ => Did::Nothing,
        }
    }

    fn take(&mut self, cut: bool) -> Did {
        let s = self.selected().to_string();
        if s.is_empty() || self.password {
            return Did::Moved;
        }
        if cut {
            self.delete(0);
            return Did::Cut(s);
        }
        Did::Copy(s)
    }
}

/// the keypad's keys without Num Lock, as the keys they stand in for
pub fn plain<'a>(name: &'a str, text: Option<&str>) -> std::borrow::Cow<'a, str> {
    let at = name.find("KP").filter(|_| text.is_none_or(|t| t.is_empty()));
    let key = at.and_then(|at| {
        Some(match &name[at..] {
            "KP4" => "Left",
            "KP6" => "Right",
            "KP8" => "Up",
            "KP2" => "Down",
            "KP7" => "Home",
            "KP1" => "End",
            "KP9" => "PageUp",
            "KP3" => "PageDown",
            "KP0" => "Insert",
            "KPDecimal" => "Delete",
            _ => return None,
        })
    });
    match (at, key) {
        (Some(at), Some(k)) => format!("{}{k}", &name[..at]).into(),
        _ => name.into(),
    }
}

/// a key that types or moves around in text: while one is being typed into, it's not for
/// anything else (`name`: after `plain`)
pub fn for_text(name: &str, text: Option<&str>) -> bool {
    let key = name.strip_prefix("Shift+").unwrap_or(name);
    if ["Ctrl+", "Alt+", "Super+"].iter().any(|m| key.len() > m.len() && key.starts_with(m)) {
        return false;
    }
    matches!(key, "Up" | "Down" | "Left" | "Right" | "Home" | "End" | "PageUp" | "PageDown" | "Tab" | "Enter" | "KPEnter" | "Escape" | "Backspace" | "Delete" | "Insert" | "Space")
        || text.is_some_and(|t| !t.is_empty() && !t.chars().any(|c| c.is_control()))
}

/// line breaks and tabs as spaces, other control characters left out
fn one_line(s: &str) -> String {
    s.trim_end_matches(['\n', '\r']).replace("\r\n", " ").chars().map(|c| if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c }).filter(|c| !c.is_control()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(text: &str, keys: &[&str]) -> Field {
        let mut f = Field::default();
        f.set(text);
        press(&mut f, keys);
        f
    }
    fn press(f: &mut Field, keys: &[&str]) {
        for k in keys {
            let text = if *k == "Space" { Some(" ") } else { (k.chars().count() == 1).then_some(*k) };
            f.key(k, text);
        }
    }
    /// the text with | at the caret and [ at the selection's other end
    fn show(f: &Field) -> String {
        let mut s = f.text.clone();
        let mut marks = vec![(f.caret, '|')];
        if f.anchor != f.caret {
            marks.push((f.anchor, '['));
        }
        marks.sort();
        for (i, c) in marks.into_iter().rev() {
            s.insert(i, c);
        }
        s
    }

    #[test]
    fn typing_and_moving() {
        assert_eq!(show(&with("", &["a", "b", "Left", "c"])), "ac|b");
        assert_eq!(show(&with("one two", &["Home", "Right", "x"])), "ox|ne two");
        assert_eq!(show(&with("one, two", &["Ctrl+Left"])), "one, |two");
        assert_eq!(show(&with("one two  six", &["Home", "Ctrl+Right", "Ctrl+Right"])), "one two  |six");
    }

    #[test]
    fn selecting_and_replacing() {
        assert_eq!(show(&with("one two", &["Ctrl+Shift+Left"])), "one |two[");
        assert_eq!(show(&with("one two", &["Ctrl+Shift+Left", "Left"])), "one |two");
        assert_eq!(show(&with("one two", &["Ctrl+Shift+Left", "Right"])), "one two|");
        assert_eq!(show(&with("one two", &["Ctrl+Shift+Left", "x"])), "one x|");
        assert_eq!(show(&with("one two", &["Ctrl+a", "Backspace"])), "|");
        assert_eq!(show(&with("one two", &["Ctrl+Backspace"])), "one |");
        assert_eq!(show(&with("one two", &["Home", "Ctrl+Delete"])), "|two");
        let f = with("say hello, you", &[]);
        assert_eq!(f.word(5), (4, 9));
        assert_eq!(f.word(99), (11, 14));
    }

    #[test]
    fn whole_characters() {
        // (a family, a flag, an accent of its own, kana)
        let f = with("a👨‍👩‍👧🇯🇵e\u{301}な", &["Backspace", "Backspace"]);
        assert_eq!(f.text, "a👨‍👩‍👧🇯🇵");
        assert_eq!(f.count(f.text.len()), 3);
        let mut f = f;
        press(&mut f, &["Left", "Left", "Delete"]);
        assert_eq!(show(&f), "a|🇯🇵");
        f.go(3, false);
        assert_eq!(f.caret, 1);
    }

    #[test]
    fn undo_goes_back_by_words() {
        let mut f = with("", &["o", "n", "e", "Space", "t", "w", "o"]);
        press(&mut f, &["Ctrl+z"]);
        assert_eq!(show(&f), "one|");
        press(&mut f, &["Ctrl+z"]);
        assert_eq!(show(&f), "|");
        press(&mut f, &["Ctrl+Z", "Ctrl+y"]);
        assert_eq!(show(&f), "one two|");
        press(&mut f, &["Ctrl+a", "x", "Ctrl+z"]);
        assert_eq!(show(&f), "[one two|");
        press(&mut f, &["Right", "!"]);
        assert_eq!(f.key("Ctrl+y", None), Did::Moved);
        // an input method that has nothing to say after every key
        let mut f = with("", &[]);
        for k in ["o", "n", "e", "Space", "t", "w", "o"] {
            press(&mut f, &[k]);
            assert!(!f.compose(0, 0, "", false));
        }
        press(&mut f, &["Ctrl+z"]);
        assert_eq!(show(&f), "one|");
    }

    #[test]
    fn limits_passwords_and_pasting() {
        let mut f = with("abc", &[]);
        f.max = Some(5);
        assert!(f.insert("d\ne\nf", false));
        assert_eq!(f.text, "abcd ");
        assert!(!f.insert("g", true));
        press(&mut f, &["Ctrl+a"]);
        assert_eq!(f.key("Ctrl+c", None), Did::Copy("abcd ".into()));
        f.password = true;
        assert_eq!(f.key("Ctrl+c", None), Did::Moved);
        assert_eq!(f.key("Ctrl+x", None), Did::Moved);
        assert_eq!(f.text, "abcd ");
    }

    #[test]
    fn keys_it_leaves_alone() {
        let mut f = with("x", &[]);
        for k in ["Up", "Down", "Tab", "Shift+Tab", "F5", "Ctrl+f", "MediaPlayPause", "Shift", "Ctrl", "Alt+Left", "Ctrl+Space"] {
            assert_eq!(f.key(k, None), Did::Nothing, "{k}");
        }
        assert_eq!(f.key("Alt+a", Some("a")), Did::Nothing);
        assert_eq!(f.key("Ctrl+f", Some("\u{6}")), Did::Nothing);
        assert_eq!(f.key("+", Some("+")), Did::Changed);
        assert_eq!(f.key("Enter", Some("\r")), Did::Submit);
        assert_eq!(f.key("Escape", Some("\u{1b}")), Did::Leave);
    }

    #[test]
    fn composing() {
        let mut f = with("one two", &["Ctrl+Shift+Left"]);
        // (composing takes the selection's place; then the result goes in)
        assert!(f.compose(0, 0, "", true));
        assert_eq!(show(&f), "one |");
        assert!(f.compose(0, 0, "に", false));
        assert_eq!(show(&f), "one に|");
        // (never half a character)
        assert!(f.compose(2, 0, "x", false));
        assert_eq!(show(&f), "one x|");
        assert!(!f.compose(0, 5, "", false));
    }

    #[test]
    fn the_keypad() {
        assert_eq!(plain("KP4", None), "Left");
        assert_eq!(plain("Ctrl+Shift+KP1", None), "Ctrl+Shift+End");
        assert_eq!(plain("KP4", Some("4")), "KP4");
        assert_eq!(show(&with("ab", &["KP4"])), "a|b");
        assert_eq!(with("", &[]).key("KP4", Some("4")), Did::Changed);
        assert!(for_text("Shift+Tab", None) && for_text("k", Some("k")) && for_text("+", Some("+")));
        assert!(!for_text("Ctrl+k", Some("\u{b}")) && !for_text("F5", None) && !for_text("Alt+Left", None));
    }

    #[test]
    fn places_in_whats_shown() {
        let st = TextStyle { family: None, size: 10.0, weight: 400, line_height: 1.0, wrap: false, max_lines: 0, ellipsis: false, glide: Default::default(), tabular: false, align: 0, strike: false };
        let mut i = Input::new(st);
        i.field.set("añb");
        i.field.password = true;
        i.field.go(3, false);
        assert_eq!(i.shown_at(3), 2 * DOT.len());
        i.preedit = Some(Preedit { text: "xy".into(), cursor: Some((1, 1)) });
        assert_eq!(i.shown_at(3), 2 * DOT.len());
        assert_eq!(i.shown_at(4), 3 * DOT.len() + 2);
        // (the places between them 10 apart: each byte of what's shown is found back)
        i.rows.rows = vec![Row { stops: vec![(0, 0.0), (3, 10.0), (6, 20.0), (7, 30.0), (8, 40.0), (11, 50.0)], y: 0.0, wrapped: false }];
        assert_eq!(i.caret(), Some((0, 30.0)));
        assert_eq!([-5.0, 11.0, 19.0, 49.0].map(|x| i.at_point(x, 99.0)), [0, 1, 3, 4]);
    }

    #[test]
    fn several_lines() {
        let mut fonts = Fonts::new();
        fonts.add("Inter", concat!(env!("CARGO_MANIFEST_DIR"), "/src/ui/test_font/Inter-Regular.ttf"), 400, true, 0.0).unwrap();
        let st = TextStyle { family: None, size: 10.0, weight: 400, line_height: 1.0, wrap: false, max_lines: 0, ellipsis: false, glide: Default::default(), tabular: false, align: 0, strike: false };
        let mut i = Input::new(st.clone());
        i.field.set_multiline(true);
        i.field.set("one\r\ntwo\tthree\n\ntwo\n");
        assert_eq!(i.field.text, "one\ntwo three\n\ntwo\n");
        let mut press = |i: &mut Input, keys: &[&str]| {
            let mut did = Did::Nothing;
            for k in keys {
                i.shape(&mut fonts, 1000.0, true);
                did = i.key(k, (k.chars().count() == 1).then_some(*k));
            }
            i.shape(&mut fonts, 1000.0, true);
            did
        };
        // up from the end: along the same x, which a shorter line doesn't change
        press(&mut i, &["Up", "End", "Up", "Up"]);
        assert_eq!(show(&i.field), "one\ntwo| three\n\ntwo\n");
        press(&mut i, &["End", "Shift+Up"]);
        assert_eq!(show(&i.field), "one|\ntwo three[\n\ntwo\n");
        assert_eq!(i.marked().len(), 2);
        press(&mut i, &["Home", "Ctrl+End", "Enter", "x"]);
        assert_eq!(show(&i.field), "one\ntwo three\n\ntwo\n\nx|");
        assert_eq!(press(&mut i, &["Down"]), Did::Nothing);
        assert_eq!(press(&mut i, &["Ctrl+Enter"]), Did::Submit);
        press(&mut i, &["Ctrl+Home"]);
        assert_eq!((press(&mut i, &["Up"]), press(&mut i, &["Shift+Down", "Shift+Down"])), (Did::Nothing, Did::Moved));
        assert_eq!(show(&i.field), "[one\ntwo three\n|\ntwo\n\nx");
        assert_eq!(i.marked().len(), 2);
        assert_eq!((i.field.paragraph(5), i.field.paragraph(14)), ((4, 13), (14, 14)));
        assert_eq!(i.at_point(1000.0, 15.0), 13);
        assert_eq!(i.at_point(0.0, -5.0), 0);
        // a wrapped line: its end is before the space it breaks at
        let w = fonts.line("two", &st).laid.width + CARET;
        i.field.set("two three");
        i.field.go(1, false);
        i.shape(&mut fonts, w, true);
        assert_eq!((i.rows.rows.len() >= 2, i.height(&mut fonts, 1000.0)), (true, 10.0));
        i.key("End", None);
        assert_eq!(show(&i.field), "two| three");
        i.field.set_multiline(false);
        i.field.set("a\nb");
        assert_eq!(i.field.text, "a b");
    }
}
