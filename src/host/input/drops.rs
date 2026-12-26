//! Files dropped from other programs: where they'd land, and handing them over.

use crate::host::msg::Cmd;
use crate::host::state::{Incoming, Topic};
use crate::host::{trust, Host};
use mlua::MultiValue;

impl Host {
    /// where a drop would go: the elements there that take one and what they're in (innermost
    /// first), and whether the window can have it (not under a modal popup)
    pub(in crate::host) fn drop_at(&self, text: bool) -> (Vec<crate::ui::Id>, bool) {
        let mut st = self.st.borrow_mut();
        st.ui.layout();
        let takes: std::collections::HashSet<_> = st.ui_handlers.iter().filter(|h| h.event.starts_with("drop")).map(|h| h.elem).collect();
        let (x, y) = self.ui_ptr;
        let chain = st.ui.hit_by(x, y, &|id, e| takes.contains(&id) || (text && matches!(e.kind, crate::ui::Kind::Input(_))));
        let window = !chain.is_empty() || !st.ui.covered();
        (chain, window)
    }

    pub(in crate::host) fn drop_over(&mut self, x: f64, y: f64, text: bool) {
        let scale = self.st.borrow().ui.scale as f64;
        self.ui_ptr = ((x / scale) as f32, (y / scale) as f32);
        let (chain, window) = self.drop_at(text);
        let old = self.incoming.take();
        let kind = if text { "text" } else { "files" };
        let was = old.as_ref().map_or(&[][..], |o| &o.chain);
        let over_ui = !chain.is_empty();
        let takes = window
            && (chain.iter().any(|i| self.has_handler(*i, &["drop"]) || (text && self.st.borrow().ui.input(*i).is_some()))
                || self.st.borrow().subs.iter().any(|s| s.topic == Topic::Window("drop".into())));
        if old.as_ref().map(|o| o.takes) != Some(takes) {
            self.st.borrow().out.send(Cmd::TakesDrop(takes));
        }
        let had = old.as_ref().is_some_and(|o| o.window);
        self.incoming = Some(Incoming { chain: chain.clone(), text, takes, window, x, y });
        if had && !window {
            self.fire(&Topic::Window("drop_leave".into()), Self::no_args);
        }
        if window && !had {
            self.fire(&Topic::Window("drop_enter".into()), |lua| {
                let e = lua.create_table()?;
                e.set("x", x)?;
                e.set("y", y)?;
                e.set("type", kind)?;
                e.set("over_ui", over_ui)?;
                Ok(MultiValue::from_vec(vec![mlua::Value::Table(e)]))
            });
        }
        for id in was.iter().filter(|i| !chain.contains(i)) {
            self.ui_fire(&[*id], "drop_leave", false, &|_, _| Ok(()));
        }
        for id in chain.iter().rev().filter(|i| !was.contains(i)) {
            self.ui_fire(&[*id], "drop_enter", false, &|_, e| e.set("type", kind));
        }
        self.ui_fire(&chain, "drop_move", true, &|_, e| e.set("type", kind));
    }

    /// it left, or was dropped
    pub(in crate::host) fn drop_leave(&mut self) -> Option<Incoming> {
        let i = self.incoming.take()?;
        for id in &i.chain {
            self.ui_fire(&[*id], "drop_leave", false, &|_, _| Ok(()));
        }
        if i.window {
            self.fire(&Topic::Window("drop_leave".into()), Self::no_args);
        }
        Some(i)
    }

    pub(in crate::host) fn dropped(&mut self, d: crate::window::drops::Dropped) {
        let Some(at) = self.drop_leave() else { return };
        crate::host::trust::loads::users(&mut self.st.borrow_mut(), &d.urls);
        for p in &d.paths {
            self.st.borrow_mut().pick(None, p, false);
        }
        let text = d.text.as_deref().map(str::trim).filter(|t| !t.contains(char::is_whitespace) && trust::guard::network_target(t).is_some());
        crate::host::trust::loads::users(&mut self.st.borrow_mut(), &text.map(String::from).into_iter().collect::<Vec<_>>());
        // (leaving may have changed what's there)
        let (chain, window) = self.drop_at(at.text);
        let fill = |e: &mlua::Table| -> mlua::Result<()> {
            e.set("type", if at.text { "text" } else { "files" })?;
            e.set("paths", d.paths.clone())?;
            e.set("urls", d.urls.clone())?;
            e.set("text", d.text.clone())
        };
        if window || !chain.is_empty() {
            self.ui_cue(&chain, "drop");
        }
        for (n, &id) in chain.iter().enumerate() {
            if self.ui_fire_on(id, chain[0], "drop", &|_, e| fill(e)) {
                return;
            }
            // text dropped on an input goes in where it was dropped
            let input = n == 0 && self.st.borrow().ui.input(id).is_some();
            if let (true, Some(t)) = (input, &d.text) {
                let at = self.st.borrow().ui.input_at(id, self.ui_ptr);
                self.st.borrow_mut().ui.set_focus(Some(id));
                let changed = self.st.borrow_mut().ui.input_mut(id).is_some_and(|i| {
                    i.field.go(at, false);
                    i.field.insert(t, false)
                });
                if changed {
                    self.ui_changed(id);
                }
                return;
            }
        }
        if window {
            self.fire(&Topic::Window("drop".into()), |lua| {
                let e = lua.create_table()?;
                e.set("x", at.x)?;
                e.set("y", at.y)?;
                e.set("over_ui", !chain.is_empty())?;
                fill(&e)?;
                Ok(MultiValue::from_vec(vec![mlua::Value::Table(e)]))
            });
        }
    }
}
