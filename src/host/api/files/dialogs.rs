//! `shell.dialog`: the desktop's dialogs for opening and saving files.

use crate::host::api::files::err;
use crate::host::api::St;
use crate::host::trust::paths::full;
use crate::host::Msg;
use mlua::{Function, Lua, Table, Value};

/// `types` of a dialog: extensions ({ "srt", "ass" }), or groups the user can choose between,
/// each with a name first ({ { "Subtitles", "srt", "ass" }, { "All files", "*" } })
pub(super) fn types(v: Value) -> mlua::Result<Vec<(String, Vec<String>)>> {
    let bad = "types is a list of extensions, or of groups: { { \"Subtitles\", \"srt\", \"ass\" }, { \"All files\", \"*\" } }";
    let Value::Table(t) = v else { return if v.is_nil() { Ok(vec![]) } else { err(bad) } };
    let texts = |t: &Table| t.sequence_values::<String>().collect::<mlua::Result<Vec<String>>>().or_else(|_| err(bad));
    if let Ok(Value::String(_)) = t.get::<Value>(1) {
        let l = texts(&t)?;
        return Ok(vec![(String::new(), l)]);
    }
    t.sequence_values::<Table>()
        .map(|g| {
            let mut l = texts(&g.or_else(|_| err(bad))?)?;
            if l.len() < 2 {
                return err(bad);
            }
            Ok((l.remove(0), l))
        })
        .collect()
}

pub fn install_dialogs(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    let d = lua.create_table()?;
    for (name, save, keys) in [("open", false, &["title", "at", "types", "folder", "many"][..]), ("save", true, &["title", "at", "types", "name"][..])] {
        let st = st.clone();
        d.set(
            name,
            lua.create_function(move |lua, (a, b): (Value, Option<Function>)| {
                let (o, f) = match (a, b) {
                    (Value::Function(f), None) => (lua.create_table()?, f),
                    (Value::Table(t), Some(f)) => (t, f),
                    _ => return err(format!("dialog.{name} takes ({{ {} }}?, function)", keys.join(", "))),
                };
                for pair in o.pairs::<Value, Value>() {
                    let k = pair?.0.to_string()?;
                    if !keys.contains(&k.as_str()) {
                        return err(format!("dialog.{name}: unknown option \"{k}\" (it takes {})", keys.join(", ")));
                    }
                }
                let many = o.get::<Option<bool>>("many")?.unwrap_or(false);
                let mut s = st.borrow_mut();
                let at = match o.get::<Option<mlua::LuaString>>("at")? {
                    Some(p) => Some(full(&s, plugin, &p.as_bytes()).map_err(mlua::Error::runtime)?),
                    None => None,
                };
                let ask = crate::desktop::dialog::Ask {
                    save,
                    title: o.get::<Option<String>>("title")?.unwrap_or_default(),
                    at,
                    types: types(o.get("types")?)?,
                    folder: o.get::<Option<bool>>("folder")?.unwrap_or(false),
                    many,
                    name: o.get::<Option<String>>("name")?,
                    parent: s.window_handle.clone(),
                };
                let id = s.id();
                s.answers.insert(id, (plugin, f));
                let tx = s.to_host.clone();
                let tell = move |result| {
                    let _ = tx.send(Msg::Picked { id, plugin, save, many, result });
                };
                if s.dialog.is_some() {
                    tell(Err("a dialog is open already".into()));
                } else {
                    match crate::desktop::dialog::show(ask, tell) {
                        Ok(open) => s.dialog = Some((id, plugin, open)),
                        Err(e) => {
                            s.answers.remove(&id);
                            return err(e);
                        }
                    }
                }
                drop(s);
                let st = st.clone();
                crate::host::api::handle(lua, "close", move || {
                    if let Some((open, _, d)) = &st.borrow().dialog {
                        if *open == id {
                            d.close();
                        }
                    }
                })
            })?,
        )?;
    }
    Ok(d)
}
