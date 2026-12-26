//! `shell.layers`: adding, finding and removing render layers.

use crate::host::api::ui::{el, err, St};
use crate::host::State;
use mlua::{Lua, Table, Value};

/// mpv's colour text (#AARRGGBB or #RRGGBB) as RGBA
pub(super) fn mpv_color(t: &str) -> Option<crate::ui::Rgba> {
    let h = t.strip_prefix('#')?;
    let b = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok().map(|v| v as f32 / 255.0);
    match h.len() {
        8 => Some([b(2)?, b(4)?, b(6)?, b(0)?]),
        6 => Some([b(0)?, b(2)?, b(4)?, 1.0]),
        _ => None,
    }
}

/// what's under everything: the interface draws the whole window, so mpv's bars are
/// see-through and mps paints mpv's background colour (read once, at start) under the layers
/// below the video, or nothing at all when the window is transparent
pub(crate) fn update_under(st: &mut State) {
    let mpv = st.mpv;
    if st.ui.mpv_background.is_none() {
        let bg = mpv.property("background-color").and_then(|c| mpv_color(&c)).unwrap_or([0.0, 0.0, 0.0, 1.0]);
        st.ui.mpv_background = Some(bg);
        mpv.set_property("background-color", "#00000000");
    }
    st.ui.below_background = Some(if st.ui.transparent { [0.0; 4] } else { st.ui.mpv_background.unwrap() });
    st.ui.dirty_paint();
}

pub(super) fn layer_table(lua: &Lua, st: &St, plugin: usize, name: &str) -> mlua::Result<Value> {
    let (root, owner) = {
        let s = st.borrow();
        let Some(l) = s.ui.layers.iter().find(|l| l.name == name) else { return Ok(Value::Nil) };
        (l.root, l.owner.map(|o| s.plugins[o].name.clone()).unwrap_or_else(|| "mps".into()))
    };
    let t = lua.create_table()?;
    t.set("name", name)?;
    t.set("owner", owner)?;
    if let Some(r) = root {
        t.set("root", el(lua, st, plugin, r)?)?;
    }
    let s = st.clone();
    let n = name.to_string();
    t.set(
        "remove",
        lua.create_function(move |_, _: Value| {
            // (a second time does nothing, as with elements)
            let there = s.borrow().ui.layers.iter().any(|l| l.name == n);
            if there { remove_layer(&s, plugin, &n) } else { Ok(()) }
        })?,
    )?;
    Ok(Value::Table(t))
}

/// takes a plugin's own layer away, with everything in it
pub(super) fn remove_layer(st: &St, plugin: usize, name: &str) -> mlua::Result<()> {
    let mut st = st.borrow_mut();
    match st.ui.layers.iter().find(|l| l.name == name) {
        Some(l) if l.owner == Some(plugin) => {}
        Some(_) => return err(format!("layers.remove: layer \"{name}\" isn't this plugin's")),
        None => return err(format!("layers.remove: there is no layer called \"{name}\"")),
    }
    let gone = st.ui.remove_layer(name);
    st.ui_handlers.retain(|h| !gone.contains(&h.elem));
    update_under(&mut st);
    Ok(())
}

pub(super) fn install_layers(lua: &Lua, shell: &Table, plugin: usize, st: St) -> mlua::Result<()> {
    let layers = lua.create_table()?;
    // shell.layers.add("hud", { above = "subs-2" }) (or below = ...)
    let s = st.clone();
    layers.set(
        "add",
        lua.create_function(move |lua, (name, place): (Value, Value)| {
            let (Value::String(name), Value::Table(t)) = (&name, &place) else {
                return err("layers.add: give a name and a place: layers.add(\"hud\", { above = \"subs-2\" })");
            };
            let name = name.to_str()?.to_string();
            let (mut above, mut below, mut stick) = (None, None, false);
            for pair in t.pairs::<String, Value>() {
                let (k, v) = pair?;
                if k == "stick" {
                    let Value::Boolean(b) = v else { return err("layers.add: stick is true or false") };
                    stick = b;
                    continue;
                }
                let text = match &v {
                    Value::String(x) => x.to_str()?.to_string(),
                    _ => return err(format!("layers.add: {k} is a layer's name")),
                };
                match k.as_str() {
                    "above" => above = Some(text),
                    "below" => below = Some(text),
                    o => return err(format!("layers.add: unknown key \"{o}\" (it takes above or below, and stick)")),
                }
            }
            {
                let mut st = s.borrow_mut();
                st.ui.add_layer_stuck(&name, plugin, above.as_deref(), below.as_deref(), stick).map_err(mlua::Error::runtime)?;
                update_under(&mut st);
            }
            layer_table(lua, &s, plugin, &name)
        })?,
    )?;
    let s = st.clone();
    layers.set("remove", lua.create_function(move |_, name: String| remove_layer(&s, plugin, &name))?)?;
    let s = st.clone();
    layers.set("get", lua.create_function(move |lua, name: String| layer_table(lua, &s, plugin, &name))?)?;
    let s = st.clone();
    layers.set(
        "list",
        lua.create_function(move |lua, ()| {
            let t = lua.create_table()?;
            for (i, l) in s.borrow().ui.layers.iter().enumerate() {
                t.raw_set(i + 1, l.name.as_str())?;
            }
            Ok(t)
        })?,
    )?;
    shell.set("layers", layers)?;
    Ok(())
}
