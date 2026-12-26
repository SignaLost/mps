//! `shell.window`: the window's state, and asking for changes.

use crate::host::api::{opt_u32, sub, truthy, St};
use crate::host::{Cmd, Topic};
use mlua::{Function, Lua, Table, Value};

/// `shell.window`: reads the window's state, and asks for changes (while plugins load,
/// the changes decide how the window is created)
pub(super) fn window_table(lua: &Lua, plugin: usize, st: St) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    let mt = lua.create_table()?;

    let s = st.clone();
    let resize = lua.create_function(move |_, (_this, w, h): (Value, Value, Value)| {
        let (Some(w), Some(h)) = (opt_u32(&w), opt_u32(&h)) else {
            return Err(mlua::Error::runtime("resize: width and height must be at least 1"));
        };
        let mut s = s.borrow_mut();
        if s.loading {
            s.initial.width = w;
            s.initial.height = h;
        } else {
            s.out.send(Cmd::Resize(w, h));
        }
        Ok(())
    })?;
    let s = st.clone();
    let minimize = lua.create_function(move |_, _this: Value| {
        let s = s.borrow();
        if !s.loading {
            s.out.send(Cmd::Minimize);
        }
        Ok(())
    })?;
    let s = st.clone();
    let min_size = lua.create_function(move |_, (_this, w, h): (Value, Value, Value)| {
        let min = match (opt_u32(&w), opt_u32(&h)) {
            (Some(w), Some(h)) => Some((w, h)),
            _ => None,
        };
        let mut s = s.borrow_mut();
        if s.loading {
            s.initial.min = min;
        } else {
            s.out.send(Cmd::MinSize(min));
        }
        Ok(())
    })?;
    let s = st.clone();
    let on = lua.create_function(move |lua, (_this, ev, f): (Value, String, Function)| sub(lua, &s, plugin, Topic::Window(ev), f))?;

    let s = st.clone();
    mt.set(
        "__index",
        lua.create_function(move |lua, (_t, k): (Value, String)| {
            let s = s.borrow();
            let w = &s.window;
            let num = |v: f64| Value::Number(v);
            // (before the window exists, what it will be created with)
            let pre = s.loading || !w.shown;
            Ok(match k.as_str() {
                "width" => num(if pre { s.initial.width } else { w.width } as f64),
                "height" => num(if pre { s.initial.height } else { w.height } as f64),
                "maximized" => Value::Boolean(if pre { s.initial.maximized } else { w.maximized }),
                "fullscreen" => Value::Boolean(if pre { s.initial.fullscreen } else { w.fullscreen }),
                "transparent" => Value::Boolean(s.ui.transparent),
                "keep_awake" => Value::Boolean(s.awake.contains(&plugin)),
                "scale" => num(w.scale),
                "focused" => Value::Boolean(w.focused),
                "resizing" => Value::Boolean(w.resizing),
                "tiled" => Value::Boolean(w.tiled),
                "suspended" => Value::Boolean(w.suspended),
                "shown" => Value::Boolean(w.shown),
                "normal_width" => num(if pre { s.initial.width } else { w.normal_width } as f64),
                "normal_height" => num(if pre { s.initial.height } else { w.normal_height } as f64),
                "bounds_width" => w.bounds.map_or(Value::Nil, |b| num(b.0 as f64)),
                "bounds_height" => w.bounds.map_or(Value::Nil, |b| num(b.1 as f64)),
                "screen_width" => w.screen.map_or(Value::Nil, |b| num(b.0 as f64)),
                "screen_height" => w.screen.map_or(Value::Nil, |b| num(b.1 as f64)),
                "screen_refresh" => w.screen_refresh.map_or(Value::Nil, num),
                "on_top" => Value::Boolean(if pre { s.initial.on_top } else { w.on_top }),
                "video_frames" => match crate::video::share::how() {
                    Some(how) => Value::String(lua.create_string(how)?),
                    None => Value::Nil,
                },
                "title" => Value::String(lua.create_string(&s.initial.title)?),
                "floating_size" => match s.initial.floating {
                    Some((fw, fh)) => {
                        let t = lua.create_table()?;
                        t.raw_set(1, fw)?;
                        t.raw_set(2, fh)?;
                        Value::Table(t)
                    }
                    None => Value::Nil,
                },
                "initial" => {
                    let i = lua.create_table()?;
                    i.set("width", s.initial.width)?;
                    i.set("height", s.initial.height)?;
                    i.set("maximized", s.initial.maximized)?;
                    i.set("fullscreen", s.initial.fullscreen)?;
                    Value::Table(i)
                }
                "resize" => Value::Function(resize.clone()),
                "minimize" => Value::Function(minimize.clone()),
                "min_size" => Value::Function(min_size.clone()),
                "on" => Value::Function(on.clone()),
                _ => Value::Nil,
            })
        })?,
    )?;
    let s = st.clone();
    mt.set(
        "__newindex",
        lua.create_function(move |_, (_t, k, v): (Value, String, Value)| {
            let mut s = s.borrow_mut();
            match k.as_str() {
                "title" => {
                    let title = v.to_string()?;
                    s.initial.title = title.clone();
                    if !s.loading {
                        s.out.send(Cmd::Title(title));
                    }
                }
                "maximized" => {
                    if s.loading {
                        s.initial.maximized = truthy(&v);
                    } else {
                        s.out.send(Cmd::Maximized(truthy(&v)));
                    }
                }
                "fullscreen" => {
                    if s.loading {
                        s.initial.fullscreen = truthy(&v);
                    } else {
                        s.out.send(Cmd::Fullscreen(truthy(&v)));
                    }
                }
                "on_top" => {
                    if s.loading {
                        s.initial.on_top = truthy(&v);
                    } else {
                        s.out.send(Cmd::OnTop(truthy(&v)));
                    }
                }
                "floating_size" => {
                    let size = match &v {
                        Value::Table(t) => match (opt_u32(&t.raw_get::<Value>(1)?), opt_u32(&t.raw_get::<Value>(2)?)) {
                            (Some(w), Some(h)) => Some((w, h)),
                            _ => return Err(mlua::Error::runtime("floating_size is { width, height }, or nil")),
                        },
                        Value::Nil => None,
                        _ => return Err(mlua::Error::runtime("floating_size is { width, height }, or nil")),
                    };
                    s.initial.floating = size;
                    if !s.loading {
                        s.out.send(Cmd::FloatingSize(size));
                    }
                }
                "keep_awake" => {
                    let Value::Boolean(on) = v else { return Err(mlua::Error::runtime("keep_awake is true or false")) };
                    s.keep_awake(plugin, on);
                }
                "transparent" => {
                    let Value::Boolean(on) = v else { return Err(mlua::Error::runtime("transparent is true or false")) };
                    s.ui.transparent = on;
                    crate::host::api::ui::update_under(&mut s);
                }
                other => return Err(mlua::Error::runtime(format!("shell.window.{other} can't be set"))),
            }
            Ok(())
        })?,
    )?;
    t.set_metatable(Some(mt))?;
    Ok(t)
}
