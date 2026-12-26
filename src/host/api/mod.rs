//! The Luau API: the `shell` and `player` globals, `plugin`, `require` and `print`,
//! installed into each plugin's own state.

pub mod db;
pub mod files;
pub mod media;
pub mod menu;
pub mod now_playing;
pub mod permissions;
pub mod player;
pub mod plugins;
pub mod programs;
pub mod settings;
pub mod sounds;
pub mod ui;
pub mod web;
pub mod window;

use crate::host::api::player::convert;
use crate::host::{log, Cmd, State, Topic};
use crate::mpv::PVal;
use mlua::{Function, Lua, LuaSerdeExt, Table, Value, Variadic};
use player::{install_names, install_player_calls, may_read, may_run_raw, may_set};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use window::window_table;

pub(crate) type St = Rc<RefCell<State>>;

/// a handle table whose `method` (remove or cancel) runs `f`
pub(crate) fn handle(lua: &Lua, method: &str, f: impl Fn() + 'static) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set(method, lua.create_function(move |_, _: Variadic<Value>| {
        f();
        Ok(())
    })?)?;
    Ok(t)
}

pub fn sub(lua: &Lua, st: &St, plugin: usize, topic: Topic, func: Function) -> mlua::Result<Table> {
    sub_at(lua, st, plugin, topic, 0, func)
}

fn sub_at(lua: &Lua, st: &St, plugin: usize, topic: Topic, priority: i64, func: Function) -> mlua::Result<Table> {
    topic.check()?;
    let id = st.borrow_mut().subscribe(plugin, topic, priority, func);
    let st = st.clone();
    handle(lua, "remove", move || st.borrow_mut().unsubscribe(id))
}

/// shell.clipboard.get(function(text, err)) and .set(text): with the permission, both ways (what an input copies and
/// pastes is the user's own doing, and free)
fn clipboard(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    use crate::host::trust::{permission::Kind, scope::Want};
    let t = lua.create_table()?;
    let s = st.clone();
    t.set(
        "get",
        lua.create_function(move |_, f: Function| {
            let mut s = s.borrow_mut();
            let may = s.permit(plugin, Kind::Clipboard, "use the clipboard", "", Want::Anything);
            let id = s.id();
            s.answers.insert(id, (plugin, f));
            match may {
                Ok(()) => {
                    s.out.send(Cmd::ReadClipboard { id });
                }
                Err(e) => {
                    let _ = s.to_host.send(crate::host::Msg::FileReply { id, gives: true, result: Err(e) });
                }
            }
            Ok(())
        })?,
    )?;
    let s = st.clone();
    t.set(
        "set",
        lua.create_function(move |_, text: String| {
            let mut s = s.borrow_mut();
            if let Err(e) = s.permit(plugin, Kind::Clipboard, "use the clipboard", "", Want::Anything) {
                return Ok((false, Some(e)));
            }
            s.out.send(Cmd::Copy { text, selection: false });
            Ok((true, None))
        })?,
    )?;
    Ok(t)
}

fn opt_u32(v: &Value) -> Option<u32> {
    match v {
        Value::Number(f) if *f >= 1.0 => Some(f.round() as u32),
        Value::Integer(i) if *i >= 1 => Some(*i as u32),
        _ => None,
    }
}

fn truthy(v: &Value) -> bool {
    !matches!(v, Value::Nil | Value::Boolean(false))
}

pub fn install(lua: &Lua, plugin: usize, name: &str, version: &str, st: St) -> mlua::Result<()> {
    let g = lua.globals();
    let pname = name.to_string();
    let pdir: PathBuf = st.borrow().plugins[plugin].dir.clone();

    // ---- plugin, print, require
    let p = lua.create_table()?;
    p.set("name", name)?;
    p.set("version", version)?;
    p.set("dir", pdir.to_string_lossy().as_ref())?;
    g.set("plugin", p)?;

    let n = pname.clone();
    g.set(
        "print",
        lua.create_function(move |_, args: Variadic<Value>| {
            let s: Vec<String> = args.iter().map(|v| v.to_string().unwrap_or_else(|_| format!("{v:?}"))).collect();
            log(&n, "info", &s.join("\t"));
            Ok(())
        })?,
    )?;

    let modules = lua.create_table()?;
    lua.set_named_registry_value("mps.modules", modules)?;
    g.set("require", crate::host::plugins::modules::require(lua, &st, plugin, plugin)?)?;

    // ---- shell
    let shell = lua.create_table()?;
    shell.set("version", env!("CARGO_PKG_VERSION"))?;
    shell.set("args", st.borrow().args.clone())?;
    {
        let s = st.borrow();
        let paths = lua.create_table()?;
        paths.set("config", s.paths.config.to_string_lossy().as_ref())?;
        paths.set("data", s.paths.data.join(name).to_string_lossy().as_ref())?;
        paths.set("cache", s.paths.cache.join(name).to_string_lossy().as_ref())?;
        paths.set("plugin", pdir.to_string_lossy().as_ref())?;
        shell.set("paths", paths)?;
    }

    // log
    let logt = lua.create_table()?;
    for level in ["info", "warn", "error"] {
        let n = pname.clone();
        logt.set(
            level,
            lua.create_function(move |_, args: Variadic<Value>| {
                let s: Vec<String> = args.iter().map(|v| v.to_string().unwrap_or_default()).collect();
                log(&n, level, &s.join("\t"));
                Ok(())
            })?,
        )?;
    }
    shell.set("log", logt)?;

    // time
    let s = st.clone();
    shell.set("now", lua.create_function(move |_, ()| Ok(s.borrow().start.elapsed().as_secs_f64()))?)?;
    for (fname, repeat) in [("after", false), ("every", true)] {
        let s = st.clone();
        shell.set(
            fname,
            lua.create_function(move |lua, (secs, f): (f64, Function)| {
                let d = Duration::from_secs_f64(secs.max(0.0));
                let id = s.borrow_mut().add_timer(plugin, d, if repeat { Some(d.max(Duration::from_millis(1))) } else { None }, f);
                let s2 = s.clone();
                handle(lua, "cancel", move || s2.borrow_mut().cancel_timer(id))
            })?,
        )?;
    }

    // shell events
    let s = st.clone();
    shell.set(
        "on",
        lua.create_function(move |lua, (ev, f): (String, Function)| sub(lua, &s, plugin, Topic::Shell(ev), f))?,
    )?;
    let s = st.clone();
    shell.set("quit", lua.create_function(move |_, ()| {
        s.borrow_mut().quit_requested = true;
        Ok(())
    })?)?;

    // window
    shell.set("window", window_table(lua, plugin, st.clone())?)?;
    crate::host::api::ui::install(lua, &shell, plugin, st.clone())?;

    // keys
    let keys = lua.create_table()?;
    let s = st.clone();
    keys.set(
        "bind",
        lua.create_function(move |lua, (key, f, opts): (String, Function, Option<Table>)| {
            // shell.keys.bind(key, fn) or (key, fn, { repeats = true, priority = 10 }), either left out
            // (named as shell.keys.add names keys: "Shift+s" is "S", an unknown name is an error)
            let key = crate::host::api::settings::key_name(&key).map_err(|e| mlua::Error::runtime(format!("keys.bind: {e}")))?;
            let o = match opts {
                Some(o) => o,
                None => lua.create_table()?,
            };
            for pair in o.pairs::<String, Value>() {
                let (k, _) = pair?;
                if k != "repeats" && k != "priority" {
                    return Err(mlua::Error::runtime(format!("keys.bind(\"{key}\"): unknown option \"{k}\" (it takes repeats and priority)")));
                }
            }
            let repeat = match o.get::<Value>("repeats")? {
                Value::Boolean(b) => b,
                Value::Nil => false,
                _ => return Err(mlua::Error::runtime(format!("keys.bind(\"{key}\"): repeats must be true or false"))),
            };
            let priority = match o.get::<Value>("priority")? {
                Value::Integer(i) => Some(i),
                Value::Number(n) if n.fract() == 0.0 => Some(n as i64),
                Value::Nil => None,
                _ => return Err(mlua::Error::runtime(format!("keys.bind(\"{key}\"): priority must be a whole number"))),
            };
            let id = s.borrow_mut().bind(plugin, key, f, repeat, priority);
            let s2 = s.clone();
            handle(lua, "remove", move || s2.borrow_mut().unsubscribe(id))
        })?,
    )?;
    let s = st.clone();
    keys.set(
        "on",
        lua.create_function(move |lua, (ev, f): (String, Function)| sub(lua, &s, plugin, Topic::Keys(ev), f))?,
    )?;
    crate::host::api::settings::install_keys(lua, &keys, plugin, &st)?;
    shell.set("keys", keys)?;

    // pointer
    let pointer = lua.create_table()?;
    let pm = lua.create_table()?;
    let s = st.clone();
    let on = lua.create_function(move |lua, (_this, ev, a, b, c): (Value, String, Value, Value, Option<Table>)| {
        let (button, f, priority) = crate::host::api::ui::on_args(&ev, a, b, c)?;
        sub_at(lua, &s, plugin, Topic::Pointer(ev, button), priority, f)
    })?;
    let s = st.clone();
    pm.set(
        "__index",
        lua.create_function(move |_, (_t, k): (Value, String)| {
            let s = s.borrow();
            Ok(match k.as_str() {
                "x" => Value::Number(s.pointer.0),
                "y" => Value::Number(s.pointer.1),
                "inside" => Value::Boolean(s.pointer.2),
                "on" => Value::Function(on.clone()),
                _ => Value::Nil,
            })
        })?,
    )?;
    pointer.set_metatable(Some(pm))?;
    shell.set("pointer", pointer)?;

    // cursor
    let cursor = lua.create_table()?;
    for (fname, visible) in [("show", true), ("hide", false)] {
        let s = st.clone();
        cursor.set(fname, lua.create_function(move |_, ()| {
            s.borrow().out.send(Cmd::Cursor(visible));
            Ok(())
        })?)?;
    }
    shell.set("cursor", cursor)?;

    shell.set("settings", crate::host::api::settings::install(lua, plugin, &st)?)?;

    // channels between plugins
    let s = st.clone();
    shell.set(
        "channel",
        lua.create_function(move |lua, chan: String| {
            let t = lua.create_table()?;
            let (s1, c1) = (s.clone(), chan.clone());
            t.set(
                "send",
                lua.create_function(move |lua, (_this, msg, data): (Value, String, Value)| {
                    let v: serde_json::Value = if data.is_nil() { serde_json::Value::Null } else { lua.from_value(data)? };
                    s1.borrow_mut().channel_queue.push_back((c1.clone(), msg, v));
                    Ok(())
                })?,
            )?;
            let (s2, c2) = (s.clone(), chan.clone());
            t.set(
                "on",
                lua.create_function(move |lua, (_this, msg, f): (Value, String, Function)| {
                    sub(lua, &s2, plugin, Topic::Channel(c2.clone(), msg), f)
                })?,
            )?;
            Ok(t)
        })?,
    )?;

    shell.set("plugins", crate::host::api::plugins::install(lua, plugin, &st)?)?;
    shell.set("permissions", crate::host::api::permissions::install(lua, plugin, &st)?)?;
    shell.set("menu", crate::host::api::menu::install(lua, plugin, &st)?)?;
    shell.set("context_menu", crate::host::api::menu::install_context(lua, plugin, &st)?)?;
    shell.set("fs", crate::host::api::files::install(lua, plugin, &st)?)?;
    shell.set("media", crate::host::api::media::install(lua, plugin, &st)?)?;
    shell.set("sounds", sounds::install(lua, plugin, &st)?)?;
    shell.set("now_playing", now_playing::install(lua, plugin, &st)?)?;
    shell.set("db", crate::host::api::db::install(lua, plugin, &st)?)?;
    shell.set("dialog", crate::host::api::files::install_dialogs(lua, plugin, &st)?)?;
    shell.set("open", crate::host::api::files::install_open(lua, plugin, &st)?)?;
    shell.set("run", programs::install(lua, plugin, &st)?)?;
    shell.set("clipboard", clipboard(lua, plugin, &st)?)?;
    crate::host::api::files::data::install(lua, &shell)?;
    shell.set("gzip", crate::host::api::files::install_gzip(lua, plugin, &st)?)?;

    g.set("shell", shell)?;

    // ---- player
    let player = lua.create_table()?;
    let s = st.clone();
    player.set(
        "get",
        lua.create_function(move |lua, name: String| {
            if let Err(e) = may_read(&s, plugin, &name) {
                return Ok((Value::Nil, Value::String(lua.create_string(&e)?)));
            }
            let mpv = {
                let mut s = s.borrow_mut();
                if s.menus.tells() {
                    s.menus.reads(&name);
                }
                s.mpv
            };
            match crate::subs::get(&name).map_or_else(|| mpv.get(&name), Ok) {
                Ok(v) => Ok((convert::to_lua(lua, &v)?, Value::Nil)),
                Err(e) => Ok((Value::Nil, Value::String(lua.create_string(&e)?))),
            }
        })?,
    )?;
    let s = st.clone();
    player.set(
        "set",
        lua.create_function(move |lua, (name, v): (String, Value)| {
            let value = convert::from_lua(&v)?;
            if let Err(e) = may_set(&s, plugin, &name, &value) {
                return Ok((false, Value::String(lua.create_string(&e)?)));
            }
            if crate::subs::set(&name, &value) {
                return Ok((true, Value::Nil));
            }
            // (mps keeps prefetching to the user's playlists: trust/loads.rs)
            if crate::host::trust::guard::property_name(&name) == "prefetch-playlist" {
                let on = matches!(value, PVal::Bool(true)) || matches!(&value, PVal::Str(t) if t == "yes");
                crate::host::trust::loads::wish_prefetch(&mut s.borrow_mut(), on);
                return Ok((true, Value::Nil));
            }
            let mpv = s.borrow().mpv;
            match mpv.set(&name, &value) {
                Ok(()) => Ok((true, Value::Nil)),
                Err(e) => Ok((false, Value::String(lua.create_string(&e)?))),
            }
        })?,
    )?;
    let s = st.clone();
    player.set(
        "observe",
        lua.create_function(move |lua, (name, f): (String, Function)| {
            may_read(&s, plugin, &name).map_err(|e| mlua::Error::runtime(format!("observe {name}: {e}")))?;
            let (id, mpv) = {
                let mut st = s.borrow_mut();
                (st.id(), st.mpv)
            };
            mpv.observe(id, &name).map_err(|e| mlua::Error::runtime(format!("observe {name}: {e}")))?;
            if matches!(name.as_str(), "time-pos" | "time-remaining" | "playback-time" | "playtime-remaining" | "percent-pos" | "estimated-frame-number") {
                s.borrow_mut().position.insert(id);
            }
            s.borrow_mut().observers.insert(id, (plugin, f));
            let s2 = s.clone();
            handle(lua, "remove", move || s2.borrow_mut().unsubscribe(id))
        })?,
    )?;
    let command_args = |args: &Variadic<Value>| -> mlua::Result<PVal> {
        match args.first() {
            Some(Value::Table(_)) if args.len() == 1 => convert::from_lua(&args[0]),
            _ => Ok(PVal::List(args.iter().map(convert::arg).collect::<mlua::Result<Vec<_>>>()?)),
        }
    };
    let s = st.clone();
    player.set(
        "command",
        lua.create_function(move |lua, args: Variadic<Value>| {
            let cmd = command_args(&args)?;
            if let Err(e) = may_run_raw(&s, plugin, &cmd) {
                return Ok((Value::Nil, Value::String(lua.create_string(&e)?)));
            }
            let mpv = s.borrow().mpv;
            let _shot = crate::subs::shot(mpv, &cmd);
            match mpv.command_node(&cmd) {
                Ok(v) => Ok((convert::to_lua(lua, &v)?, Value::Nil)),
                Err(e) => Ok((Value::Nil, Value::String(lua.create_string(&e)?))),
            }
        })?,
    )?;
    let s = st.clone();
    player.set(
        "command_async",
        lua.create_function(move |_, (args, f): (Table, Option<Function>)| {
            let cmd = command_args(&Variadic::from(vec![Value::Table(args)]))?;
            if let Err(e) = may_run_raw(&s, plugin, &cmd) {
                // (refused: the callback gets the error, as for any failed command)
                if let Some(f) = f {
                    let mut st = s.borrow_mut();
                    let id = st.id();
                    st.replies.insert(id, (plugin, f));
                    let _ = st.to_host.send(crate::host::Msg::CommandReply { id, result: Err(e) });
                }
                return Ok(());
            }
            let (id, mpv) = {
                let mut st = s.borrow_mut();
                (st.id(), st.mpv)
            };
            if let Some(f) = f {
                s.borrow_mut().replies.insert(id, (plugin, f));
            }
            let shot = crate::subs::shot(mpv, &cmd);
            if let Some(shot) = shot {
                shot.until_reply(id);
            }
            if let Err(e) = mpv.command_node_async(id, &cmd) {
                crate::subs::replied(id);
                s.borrow_mut().replies.remove(&id);
                return Err(mlua::Error::runtime(e));
            }
            Ok(())
        })?,
    )?;
    let s = st.clone();
    player.set(
        "on",
        lua.create_function(move |lua, (ev, f): (String, Function)| sub(lua, &s, plugin, Topic::Player(ev), f))?,
    )?;
    g.get::<Table>("shell")?.set("http", crate::host::api::web::install(lua, plugin, &st)?)?;

    // player.hook(name, priority, fn): mpv waits at that point until h:continue()
    let s = st.clone();
    player.set(
        "hook",
        lua.create_function(move |lua, (name, priority, f): (String, Value, Function)| {
            const HOOKS: [&str; 7] = ["on_load", "on_load_fail", "on_preloaded", "on_loaded", "on_unload", "on_before_start_file", "on_after_end_file"];
            if !HOOKS.contains(&name.as_str()) {
                return Err(mlua::Error::runtime(format!("player.hook: \"{name}\" is not one of {}", HOOKS.join(", "))));
            }
            let priority = match priority {
                Value::Integer(i) => i,
                Value::Number(n) if n.fract() == 0.0 => n as i64,
                _ => return Err(mlua::Error::runtime("player.hook: the priority is a whole number (higher runs first)")),
            };
            let mut st = s.borrow_mut();
            let id = st.id();
            // (mpv runs lower numbers first; mps runs higher first everywhere)
            // (mps's own come after every plugin's: trust/loads.rs)
            let mpv_priority = (-priority).clamp(-crate::host::trust::loads::HOOKS as i64, crate::host::trust::loads::HOOKS as i64) as i32;
            st.mpv.hook_add(id, &name, mpv_priority).map_err(mlua::Error::runtime)?;
            st.hooks.insert(id, crate::host::HookHandler { plugin, func: f });
            drop(st);
            let s2 = s.clone();
            handle(lua, "remove", move || {
                s2.borrow_mut().hooks.remove(&id);
            })
        })?,
    )?;
    install_player_calls(lua, &player, plugin, &st)?;
    install_names(lua, &player, &st)?;
    g.set("player", player)?;
    Ok(())
}
