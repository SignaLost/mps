//! Keys: the focused element first, then plugins' bindings; typing, repeats, and what the focus changes. The mouse buttons
//! that are keys go the same way.

use crate::host::msg::{Cmd, PointerKind};
use crate::host::state::{log, Held, Topic};
use crate::host::Host;
use crate::ui::input::edit::{self, Did};
use crate::ui::Way;
use mlua::{Function, Lua, MultiValue};
use smithay_client_toolkit::seat::keyboard::Modifiers;
use std::time::Instant;

/// which way an arrow key goes
pub(in crate::host) fn way_of(key: &str) -> Option<Way> {
    match key {
        "Left" => Some(Way::Left),
        "Right" => Some(Way::Right),
        "Up" => Some(Way::Up),
        "Down" => Some(Way::Down),
        _ => None,
    }
}

/// what a key's press or release tells
fn told(lua: &Lua, name: &Option<String>, text: &Option<String>) -> mlua::Result<MultiValue> {
    let e = lua.create_table()?;
    e.set("key", name.as_deref())?;
    e.set("text", text.as_deref())?;
    Ok(MultiValue::from_vec(vec![mlua::Value::Table(e)]))
}

impl Host {
    /// a key went down: for what has the focus, else for everyone and the bindings
    pub(in crate::host) fn key_down(&mut self, code: u32, name: Option<String>, text: Option<String>) {
        if self.ui_key(name.as_deref().unwrap_or(""), text.as_deref(), false) {
            self.keys_taken.push(code);
            let mut st = self.st.borrow_mut();
            let next = Instant::now() + st.repeat.0;
            st.held = Some(Held { code, name: name.unwrap_or_default(), text, next, binds: None });
            return;
        }
        self.fire(&Topic::Keys("press".into()), |lua| told(lua, &name, &text));
        let Some(n) = name else { return };
        let ran = self.fire_binds(&n, text.as_deref(), None);
        let mut st = self.st.borrow_mut();
        if st.binds.iter().any(|b| ran.contains(&b.id) && b.repeat) {
            let next = Instant::now() + st.repeat.0;
            st.held = Some(Held { code, name: n, text: None, next, binds: Some(ran) });
        }
    }

    pub(in crate::host) fn key_up(&mut self, code: u32, name: Option<String>, text: Option<String>) {
        match self.keys_taken.iter().position(|c| *c == code) {
            Some(i) => {
                self.keys_taken.remove(i);
            }
            None => self.fire(&Topic::Keys("release".into()), |lua| told(lua, &name, &text)),
        }
        let mut st = self.st.borrow_mut();
        if st.held.as_ref().is_some_and(|h| h.code == code) {
            st.held = None;
        }
    }

    /// a pointer event as a key's, if it's of a button that is one; `used`: a press that was for what's under it
    pub(in crate::host) fn mouse_key(&mut self, kind: PointerKind, button: Option<&str>, mods: &Modifiers, used: bool) {
        if kind == PointerKind::Leave {
            // (a held button keeps the pointer: this one's gone, unplugged perhaps)
            self.mouse_keys_lost();
            return;
        }
        let Some((code, name)) = button.and_then(|b| crate::window::input::keys::of_mouse(b, mods)) else { return };
        match kind {
            PointerKind::Press if !used => {
                self.mouse_keys.push(code);
                self.key_down(code, Some(name), None);
            }
            PointerKind::Release => {
                if let Some(i) = self.mouse_keys.iter().position(|c| *c == code) {
                    self.mouse_keys.remove(i);
                    self.key_up(code, Some(name), None);
                }
            }
            _ => {}
        }
    }

    /// the mouse buttons held as keys count as let go, where nobody tells of it
    pub(in crate::host) fn mouse_keys_lost(&mut self) {
        let lost = std::mem::take(&mut self.mouse_keys);
        self.keys_taken.retain(|c| !lost.contains(c));
        self.st.borrow_mut().held.take_if(|h| lost.contains(&h.code));
    }

    /// tells popups that they were closed
    pub(in crate::host) fn ui_popup_news(&mut self) {
        for _ in 0..8 {
            let news = {
                let mut st = self.st.borrow_mut();
                st.ui.check_popups();
                std::mem::take(&mut st.ui.popup_news)
            };
            self.popup_cues();
            if news.is_empty() {
                return;
            }
            for (id, by) in news {
                self.ui_fire(&[id], "close", false, &|_, e| e.set("by", by));
            }
        }
    }

    /// the sounds of popups that opened and closed: of those the user closes, not of tooltips
    fn popup_cues(&self) {
        let st = &mut *self.st.borrow_mut();
        for (id, opened) in std::mem::take(&mut st.ui.popup_cues) {
            if st.ui.popup(id).is_some_and(|p| p.modal || p.dismiss != crate::ui::layout::popup::Dismiss::No) {
                st.sounds.of_element(&st.ui, &[id], if opened { "open" } else { "close" });
            }
        }
    }

    /// tells elements that they got the focus or lost it (a handler may move it again)
    pub(in crate::host) fn ui_focus_news(&mut self) {
        for _ in 0..8 {
            let news = {
                let mut st = self.st.borrow_mut();
                st.ui.check_focus();
                std::mem::take(&mut st.ui.focus_news)
            };
            if news.is_empty() {
                return;
            }
            for (id, on) in news {
                self.ui_fire(&[id], if on { "focus" } else { "unfocus" }, false, &|_, _| Ok(()));
            }
        }
    }

    /// moves the focus, and scrolls so that it shows
    pub(in crate::host) fn ui_focus(&mut self, id: crate::ui::Id) {
        let mut st = self.st.borrow_mut();
        st.ui.set_focus(Some(id));
        st.ui.reveal(id);
    }

    /// a key press, for what has the focus: its handlers, then what it does with the key itself
    /// (typing, moving the focus), then the same for what it's in. True: it's not for `shell.keys`.
    pub(in crate::host) fn ui_key(&mut self, name: &str, text: Option<&str>, repeated: bool) -> bool {
        let before = self.st.borrow().ui.focus.first().copied();
        let used = self.ui_key_used(name, text, repeated);
        // (moved by mps or by a handler: it sounds the same)
        let key = edit::plain(name, text);
        if way_of(&key).is_some() || matches!(&*key, "Tab" | "Shift+Tab") {
            let chain = self.st.borrow().ui.focus.clone();
            if chain.first().is_some_and(|f| before != Some(*f)) {
                self.ui_cue(&chain, "focus");
            }
        }
        used
    }

    fn ui_key_used(&mut self, name: &str, text: Option<&str>, repeated: bool) -> bool {
        self.st.borrow_mut().ui.by_key = true;
        let key = edit::plain(name, text);
        let escape = &*key == "Escape";
        // (the popup that gets what the focus doesn't use, if the focus isn't in it already)
        let popup = |h: &Host| {
            let st = h.st.borrow();
            st.ui.key_popup().filter(|p| !st.ui.focus.contains(p))
        };
        let on_popup = |h: &Host, p| {
            h.ui_fire_on(p, p, "key", &|_, e| {
                e.set("key", name)?;
                e.set("text", text)?;
                e.set("repeated", repeated)
            })
        };
        // Escape is for the topmost popup first, also when the focus is in one below it
        if escape {
            if let Some(p) = popup(self) {
                if on_popup(self, p) || (!repeated && self.st.borrow_mut().ui.escape()) {
                    return true;
                }
            }
        }
        let keep = match self.ui_key_focus(name, text, repeated) {
            None => return true,
            Some(keep) => keep,
        };
        if escape {
            if !repeated && self.st.borrow_mut().ui.escape() {
                return true;
            }
        } else if let Some(p) = popup(self) {
            if on_popup(self, p) {
                return true;
            }
            let (way, back) = (way_of(&key), &*key == "Shift+Tab");
            if way.is_some() || back || &*key == "Tab" {
                let to = self.st.borrow().ui.focus_in(p, way, back);
                if let Some(to) = to {
                    self.ui_focus(to);
                    return true;
                }
            }
        }
        keep || self.st.borrow().ui.modal()
    }

    /// the part of `ui_key` for what has the focus. None: the key was used; Some(true): it
    /// wasn't, but isn't for `shell.keys` either
    pub(in crate::host) fn ui_key_focus(&mut self, name: &str, text: Option<&str>, repeated: bool) -> Option<bool> {
        let chain = self.st.borrow().ui.focus.clone();
        let Some(&first) = chain.first() else { return Some(false) };
        let keys: Vec<crate::ui::FocusKeys> = chain.iter().map(|i| self.st.borrow().ui.elems.get(i).map(|e| e.focus_keys).unwrap_or_default()).collect();
        let last_tab = keys.iter().rposition(|k| k.tab);
        let key = edit::plain(name, text);
        let way = way_of(&key);
        let tab = matches!(&*key, "Tab" | "Shift+Tab");
        for (i, &id) in chain.iter().enumerate() {
            let stop = self.ui_fire_on(id, first, "key", &|_, e| {
                e.set("key", name)?;
                e.set("text", text)?;
                e.set("repeated", repeated)
            });
            // (a handler that moved the focus used the key)
            if stop || self.st.borrow().ui.focus.first() != Some(&first) {
                return None;
            }
            if i == 0 {
                if self.st.borrow().ui.input(id).is_some() {
                    if self.ui_type(id, name, text) {
                        return None;
                    }
                } else if matches!(&*key, "Enter" | "KPEnter" | "Space") && self.has_button(id, &["click"], "left") {
                    if !repeated {
                        self.ui_cue(&chain, "press");
                        self.ui_cue(&chain, "click");
                        self.ui_fire(&chain, "click", true, &|_, e| {
                            e.set("button", "left")?;
                            e.set("key", name)
                        });
                    }
                    return None;
                }
            }
            let to = {
                let mut st = self.st.borrow_mut();
                if tab && keys[i].tab {
                    st.ui.tab(id, first, &*key == "Shift+Tab", last_tab == Some(i))
                } else if let (Some(w), true) = (way, keys[i].arrows) {
                    st.ui.beside(id, first, w)
                } else {
                    None
                }
            };
            if let Some(to) = to {
                self.ui_focus(to);
                return None;
            }
        }
        // (keys that move the focus here, or that text is typed with, stay here, also when they
        // have nowhere to go)
        let typing = self.st.borrow().ui.input(first).is_some();
        Some((typing && edit::for_text(&key, text)) || (tab && last_tab.is_some()) || (way.is_some() && keys.iter().any(|k| k.arrows)))
    }

    /// a key in an input; true if it used it
    pub(in crate::host) fn ui_type(&mut self, id: crate::ui::Id, name: &str, text: Option<&str>) -> bool {
        let did = match self.st.borrow_mut().ui.input_mut(id) {
            Some(i) => i.key(name, text),
            None => return false,
        };
        let out = self.st.borrow().out.clone();
        let copy = |text: String| out.send(Cmd::Copy { text, selection: false });
        match did {
            Did::Nothing => return false,
            Did::Submit => {
                if !self.has_handler(id, &["submit"]) {
                    return false;
                }
                let text = self.ui_text(id);
                self.ui_fire(&[id], "submit", false, &|_, e| e.set("text", text.as_str()));
            }
            Did::Leave => {
                // (in a popup, Escape closes that)
                let mut st = self.st.borrow_mut();
                if st.ui.popup_of(id).and_then(|p| st.ui.popup(p)).is_some_and(|p| p.dismiss != crate::ui::layout::popup::Dismiss::No) {
                    return false;
                }
                st.ui.set_focus(None);
            }
            Did::Moved => {
                {
                    let ui = &mut self.st.borrow_mut().ui;
                    ui.touch_input(id);
                    ui.show_caret(id);
                }
                self.ui_share(id);
            }
            Did::Changed => self.ui_changed(id),
            Did::Copy(t) => copy(t),
            Did::Cut(t) => {
                copy(t);
                self.ui_changed(id);
            }
            Did::Paste => out.send(Cmd::Paste { elem: id, selection: false }),
        }
        true
    }

    pub(in crate::host) fn ui_text(&self, id: crate::ui::Id) -> String {
        self.st.borrow().ui.input(id).map(|i| i.field.text().to_string()).unwrap_or_default()
    }

    /// the user changed an input's text
    pub(in crate::host) fn ui_changed(&mut self, id: crate::ui::Id) {
        {
            let ui = &mut self.st.borrow_mut().ui;
            ui.touch_input(id);
            ui.show_caret(id);
        }
        let mut chain = self.st.borrow().ui.focus.clone();
        if chain.first() != Some(&id) {
            chain = vec![id];
        }
        self.ui_cue(&chain, "type");
        let text = self.ui_text(id);
        self.ui_fire(&[id], "change", false, &|_, e| e.set("text", text.as_str()));
    }

    /// what's selected in an input can be pasted with a middle click, as everywhere
    pub(in crate::host) fn ui_share(&self, id: crate::ui::Id) {
        let st = self.st.borrow();
        if let Some(f) = st.ui.input(id).map(|i| &i.field).filter(|f| !f.password && !f.selected().is_empty()) {
            st.out.send(Cmd::Copy { text: f.selected().to_string(), selection: true });
        }
    }

    /// repeats the held key when it's time, at the rate the compositor gave
    pub(in crate::host) fn run_repeat(&mut self) {
        {
            let mut st = self.st.borrow_mut();
            let interval = st.held.as_ref().and_then(|h| st.repeats_every(h.code));
            match (&mut st.held, interval) {
                (Some(h), Some(iv)) if h.next <= Instant::now() => h.next = Instant::now() + iv,
                _ => return,
            }
        }
        self.repeat_held();
    }

    pub(in crate::host) fn repeat_held(&mut self) {
        let fire = self.st.borrow().held.as_ref().map(|h| (h.name.clone(), h.text.clone(), h.binds.clone()));
        match fire {
            Some((name, _, Some(binds))) => {
                self.fire_binds(&name, None, Some(&binds));
            }
            Some((name, text, None)) => {
                self.ui_key(&name, text.as_deref(), true);
            }
            None => {}
        }
    }

    /// runs a key's bindings, highest priority first (then in the order they were made),
    /// until one returns true; returns the ids of those that ran
    pub(in crate::host) fn fire_binds(&self, name: &str, text: Option<&str>, only: Option<&[u64]>) -> Vec<u64> {
        let repeat = only.is_some();
        let mut binds: Vec<(u64, usize, Function, i64)> = self
            .st
            .borrow()
            .binds
            .iter()
            .filter(|b| b.key == name && only.is_none_or(|o| o.contains(&b.id) && b.repeat))
            .map(|b| (b.id, b.plugin, b.func.clone(), b.priority.unwrap_or(0)))
            .collect();
        binds.sort_by(|a, b| b.3.cmp(&a.3).then(a.0.cmp(&b.0)));
        let mut ran = vec![];
        for (id, p, f, _) in binds {
            if !self.st.borrow().binds.iter().any(|b| b.id == id) {
                continue;
            }
            let Some(Some(lua)) = self.luas.get(p) else { continue };
            ran.push(id);
            let _running = crate::host::plugins::watchdog::running(p);
            let r = (|| -> mlua::Result<mlua::Value> {
                let e = lua.create_table()?;
                e.set("key", name)?;
                e.set("text", text)?;
                e.set("repeated", repeat)?;
                f.call::<mlua::Value>(e)
            })();
            match r {
                Ok(v) if !matches!(v, mlua::Value::Nil | mlua::Value::Boolean(false)) => break,
                Ok(_) => {}
                Err(e) => log(&self.plugin_name(p), "error", &e.to_string()),
            }
        }
        ran
    }
}
