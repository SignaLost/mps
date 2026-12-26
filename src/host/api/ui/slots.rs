//! `shell.ui.slot`: places in one plugin's interface that others fill.

use crate::host::api::ui::{get_el, num, St};
use mlua::{Lua, Table, Value};

/// ui.slot("controls.right", box) makes a slot of a box of one's own; ui.slot("base:controls.right")
/// finds one. Either gives what it's filled with: slot:add(element, { order = 30 }). ui.slots():
/// the names of those there are
pub(super) fn install_slots(lua: &Lua, ui: &Table, plugin: usize, st: &St) -> mlua::Result<()> {
    let s = st.clone();
    ui.set(
        "slot",
        lua.create_function(move |lua, (given, at): (String, Value)| {
            let bad = |m: String| mlua::Error::runtime(format!("slot \"{given}\": {m}"));
            let (owner, short) = match given.split_once(':') {
                Some((p, n)) => (crate::host::plugins::modules::dependency(&s, plugin, p).map_err(bad)?, n),
                None => (plugin, given.as_str()),
            };
            let name = format!("{}:{short}", s.borrow().plugins[owner].name);
            if !at.is_nil() {
                if owner != plugin {
                    return Err(bad("only its own plugin can say which box it is".into()));
                }
                if !crate::host::api::ui::styles::good_name(short) {
                    return Err(bad("that isn't a slot's name (letters, digits, _ - .)".into()));
                }
                let Some(b) = get_el(&at) else { return Err(bad("a slot is a box".into())) };
                s.borrow_mut().ui.make_slot(&name, plugin, b.id).map_err(bad)?;
            } else if s.borrow().ui.slot(&name).is_none() {
                let s = s.borrow();
                let has: Vec<&str> = s.ui.slots.iter().filter(|x| x.owner == owner).filter_map(|x| x.name.split_once(':')).map(|x| x.1).collect();
                return Err(bad(format!("\"{}\" has no such slot (it has {})", s.plugins[owner].name, if has.is_empty() { "none".into() } else { has.join(", ") })));
            }
            let t = lua.create_table()?;
            t.set("name", name.as_str())?;
            let s = s.clone();
            t.set(
                "add",
                lua.create_function(move |_, (_, what, how): (Table, Value, Value)| {
                    let bad = |m: String| mlua::Error::runtime(format!("slot \"{name}\": {m}"));
                    let Some(e) = get_el(&what) else { return Err(bad("add takes an element".into())) };
                    let mut order = None;
                    for pair in how.as_table().into_iter().flat_map(|t| t.pairs::<String, Value>()) {
                        match pair? {
                            (k, v) if k == "order" => order = num(&v).filter(|n| n.is_finite()),
                            (k, _) => return Err(bad(format!("add: unknown key \"{k}\" (it takes order)"))),
                        }
                    }
                    let Some(order) = order else { return Err(bad("say where it goes: slot:add(element, { order = 30 }), lower numbers first".into())) };
                    let mut s = s.borrow_mut();
                    if let Some(other) = s.ui.fill_slot(&name, e.id, order).map_err(bad)? {
                        let whose = s.ui.elems.get(&other).and_then(|e| e.owner).map_or("", |p| &s.plugins[p].name);
                        crate::host::log(&s.plugins[plugin].name, "warn", &format!("slot \"{name}\": something of \"{whose}\" has the order {order} too, and comes first because it was added first; another number settles it"));
                    }
                    Ok(())
                })?,
            )?;
            Ok(t)
        })?,
    )?;
    let s = st.clone();
    ui.set("slots", lua.create_function(move |_, ()| Ok(s.borrow().ui.slots.iter().filter(|x| x.at.is_some()).map(|x| x.name.clone()).collect::<Vec<_>>()))?)
}
