//! `shell.ui`: elements, fonts, the theme and the interface scale.

pub mod styles;
mod element;
mod layers;
mod motion;
pub(crate) mod pictures;
mod props;
pub(crate) mod shaders;
mod slots;
mod values;

use crate::host::State;
use crate::ui::draw::shader;
use crate::ui::input::edit::Input;
use crate::ui::look::anim::Amount;
use crate::ui::text::TextStyle;
use crate::ui::{Fit, Id, Kind};
use layers::install_layers;
use mlua::{Function, Lua, Table, Value};
use props::apply;
use slots::install_slots;
use smithay_client_toolkit::seat::pointer::CursorIcon;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;
use values::spans;
use vello_common::kurbo::BezPath;
pub(crate) use layers::update_under;
pub(crate) use props::{default_of, put_prop};
pub(crate) use values::get_visual;

type St = Rc<RefCell<State>>;

pub const EVENTS: [&str; 25] = [
    "enter", "leave", "move", "press", "release", "click", "double_click", "wheel", "scroll", "drag_start", "drag", "drag_end", "load", "error", "focus", "unfocus", "key", "change",
    "submit", "close", "drop_enter", "drop_move", "drop_leave", "drop", "frame",
];

/// a handler for it makes an element take the pointer (the keyboard's don't, nor do those for
/// what's dropped: see `Host::drop_at`)
pub(crate) fn takes_pointer(event: &str) -> bool {
    !matches!(event, "focus" | "unfocus" | "key" | "change" | "submit" | "close" | "drop_enter" | "drop_move" | "drop_leave" | "drop" | "frame")
}

pub(crate) struct UiHandler {
    pub id: u64,
    pub elem: Id,
    pub event: String,
    /// for the events of a mouse's button: which one, or "any"
    pub button: &'static str,
    pub priority: i64,
    pub plugin: usize,
    pub func: Function,
}

impl UiHandler {
    pub fn hears(&self, button: &str) -> bool {
        self.button == "any" || self.button == button
    }
}

/// the events that are about one button of the mouse
pub(crate) const BUTTON_EVENTS: [&str; 7] = ["press", "release", "click", "double_click", "drag_start", "drag", "drag_end"];

/// what comes after the event in on("click", "right", fn, { priority = 10 }): all but the function
/// can be left out
pub(crate) fn on_args(event: &str, a: Value, b: Value, c: Option<Table>) -> mlua::Result<(&'static str, Function, i64)> {
    let (b, opts) = match (b, c) {
        (Value::Function(f), o) => (Some(f), o),
        (Value::Table(o), None) => (None, Some(o)),
        (Value::Nil, None) => (None, None),
        _ => return err("on takes an event, which mouse button (if not the left), a function, and { priority = } if need be"),
    };
    let (button, f) = of_button(event, a, b)?;
    let priority = crate::host::api::ui::styles::priority(&format!("on(\"{event}\")"), &opts)?.unwrap_or(0);
    Ok((button, f, priority))
}

/// on("click", fn) is the left button's; on("click", "right", fn) another's, or "any"
fn of_button(event: &str, a: Value, b: Option<Function>) -> mlua::Result<(&'static str, Function)> {
    match (a, b) {
        (Value::Function(f), None) => Ok(("left", f)),
        (Value::String(which), Some(f)) => {
            let which = which.to_str()?.to_string();
            if !BUTTON_EVENTS.contains(&event) {
                return err(format!("\"{event}\" isn't about a mouse button: on(\"{event}\", function)"));
            }
            match crate::window::input::keys::BUTTONS.iter().chain(&["any"]).find(|n| **n == which) {
                Some(n) => Ok((n, f)),
                None => err(format!("\"{which}\" is not a mouse button ({}, or any)", crate::window::input::keys::BUTTONS.join(", "))),
            }
        }
        _ => err("on takes an event and a function, and between them which mouse button, if not the left: on(\"click\", \"right\", function)"),
    }
}

/// an element, as plugins hold it
#[derive(Clone)]
pub struct El {
    pub id: Id,
    pub st: St,
    pub plugin: usize,
}

pub fn el(lua: &Lua, st: &St, plugin: usize, id: Id) -> mlua::Result<Value> {
    Ok(Value::UserData(lua.create_userdata(El { id, st: st.clone(), plugin })?))
}

pub(crate) fn err<T>(msg: impl Into<String>) -> mlua::Result<T> {
    Err(mlua::Error::runtime(msg.into()))
}

pub(crate) fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Integer(i) => Some(*i as f64),
        Value::Number(n) => Some(*n),
        _ => None,
    }
}

pub(crate) fn need_num(key: &str, v: &Value) -> mlua::Result<f32> {
    num(v).map(|n| n as f32).ok_or_else(|| mlua::Error::runtime(format!("{key} must be a number")))
}

/// a time in seconds: from 0 to a day, as nothing that moves takes longer (and what can't be counted would end mps)
fn seconds(key: &str, v: &Value) -> mlua::Result<f32> {
    let s = need_num(key, v)?;
    if s.is_nan() { err(format!("{key} must be a number of seconds")) } else { Ok(s.clamp(0.0, 86_400.0)) }
}

fn truthy(v: &Value) -> bool {
    !matches!(v, Value::Nil | Value::Boolean(false))
}

fn get_el(v: &Value) -> Option<El> {
    match v {
        Value::UserData(u) => u.borrow::<El>().ok().map(|e| e.clone()),
        _ => None,
    }
}

fn create(lua: &Lua, st: &St, plugin: usize, kind: Kind, props: Option<Table>) -> mlua::Result<Value> {
    let id = st.borrow_mut().ui.create(kind, plugin);
    let this = El { id, st: st.clone(), plugin };
    if let Some(t) = props {
        if let Err(e) = apply(lua, &this, &t, true) {
            let mut s = st.borrow_mut();
            s.ui.remove(id);
            return Err(e);
        }
    }
    Ok(Value::UserData(lua.create_userdata(this)?))
}

fn default_text_style() -> TextStyle {
    TextStyle { family: None, size: 14.0, weight: 400, line_height: 1.25, wrap: false, max_lines: 0, ellipsis: true, glide: Default::default(), tabular: false, align: 0, strike: false }
}

/// `shell.ui.text("Hello", { size = 16 })`, `shell.ui.text{ text = "Hello" }`
fn first_or_props(lua: &Lua, key: &str, a: Value, b: Option<Table>) -> mlua::Result<Option<Table>> {
    match a {
        Value::Table(t) => Ok(Some(t)),
        Value::Nil => Ok(b),
        v => {
            let t = match b {
                Some(t) => t,
                None => lua.create_table()?,
            };
            t.set(key, v)?;
            Ok(Some(t))
        }
    }
}

pub fn install(lua: &Lua, shell: &Table, plugin: usize, st: St) -> mlua::Result<()> {
    let ui = lua.create_table()?;
    install_slots(lua, &ui, plugin, &st)?;
    crate::host::api::ui::styles::install(lua, &ui, plugin, &st)?;

    // shell.ui:on("resize", function(w, h) end): the interface's size in units changed;
    // shell.ui:on("color_scheme", function(scheme) end): the desktop turned light or dark
    let s = st.clone();
    ui.set("on", lua.create_function(move |lua, (_this, ev, f): (Value, String, Function)| crate::host::api::sub(lua, &s, plugin, crate::host::Topic::Ui(ev), f))?)?;
    let s = st.clone();
    ui.set("box", lua.create_function(move |lua, props: Option<Table>| create(lua, &s, plugin, Kind::Box, props))?)?;
    // shell.ui.popup{ at = button, children = ... }: a box on top, in its place while open
    let s = st.clone();
    ui.set(
        "popup",
        lua.create_function(move |lua, props: Option<Table>| {
            let made = create(lua, &s, plugin, Kind::Box, None)?;
            let this = get_el(&made).unwrap();
            s.borrow_mut().ui.make_popup(this.id);
            if let Some(t) = props {
                if let Err(e) = apply(lua, &this, &t, true) {
                    s.borrow_mut().ui.remove(this.id);
                    return Err(e);
                }
            }
            Ok(made)
        })?,
    )?;
    let s = st.clone();
    ui.set(
        "text",
        lua.create_function(move |lua, (a, b): (Value, Option<Table>)| {
            let props = first_or_props(lua, "text", a, b)?;
            create(lua, &s, plugin, Kind::Text { spans: vec![], style: default_text_style(), laid: Arc::new(Default::default()) }, props)
        })?,
    )?;
    let s = st.clone();
    ui.set(
        "icon",
        lua.create_function(move |lua, (a, b): (Value, Option<Table>)| {
            let props = first_or_props(lua, "icon", a, b)?;
            create(lua, &s, plugin, Kind::Icon { family: None, name: String::new(), size: 24.0, tight: false, drawn: None }, props)
        })?,
    )?;

    // shell.ui.group(elements): sets properties of all of them with one call
    let s = st.clone();
    ui.set("group", lua.create_function(move |_, list: Table| motion::group(&s, plugin, &list))?)?;

    // shell.ui.input{ placeholder = "Search" }
    let s = st.clone();
    ui.set(
        "input",
        lua.create_function(move |lua, props: Option<Table>| {
            let style = TextStyle { ellipsis: false, ..default_text_style() };
            let made = create(lua, &s, plugin, Kind::Input(Box::new(Input::new(style))), None)?;
            let this = get_el(&made).unwrap();
            {
                let mut st = s.borrow_mut();
                let e = st.ui.elems.get_mut(&this.id).unwrap();
                e.focusable = true;
                e.cursor = Some(CursorIcon::Text);
            }
            if let Some(t) = props {
                if let Err(e) = apply(lua, &this, &t, true) {
                    s.borrow_mut().ui.remove(this.id);
                    return Err(e);
                }
            }
            Ok(made)
        })?,
    )?;

    // shell.ui.image("art/poster.jpg", { fit = "cover" }) or shell.ui.image{ data = bytes, ... }
    let s = st.clone();
    ui.set(
        "image",
        lua.create_function(move |lua, (a, b): (Value, Option<Table>)| {
            let props = first_or_props(lua, "source", a, b)?;
            create(lua, &s, plugin, Kind::Image { source: None, pixels: None, fit: Fit::Contain, align: [0.5, 0.5], sprite: Default::default(), generation: 0, welcome: 0 }, props)
        })?,
    )?;
    // shell.ui.shape("M8 5v14l11-7z", { view_box = { 0, 0, 24, 24 }, fill = "controls" })
    let s = st.clone();
    ui.set(
        "shape",
        lua.create_function(move |lua, (a, b): (Value, Option<Table>)| {
            let props = first_or_props(lua, "path", a, b)?;
            create(lua, &s, plugin, Kind::Shape { path: Arc::new(BezPath::new()), view_box: [0.0, 0.0, 24.0, 24.0], stroke: None, morph: None }, props)
        })?,
    )?;

    // shell.ui.shader("waves.wgsl", { params = { speed = 2 } }) or shell.ui.shader{ code = "...", ... }
    let s = st.clone();
    ui.set(
        "shader",
        lua.create_function(move |lua, (a, b): (Value, Option<Table>)| {
            let props = first_or_props(lua, "source", a, b)?;
            let kind = Kind::Shader {
                program: None,
                source: None,
                values: Default::default(),
                from: None,
                inputs: Default::default(),
                input_sources: Default::default(),
                generation: 0,
                running: true,
                clock: (0.0, Some(Instant::now())),
                budget: shader::DEFAULT_BUDGET,
                stopped: None,
                backdrop: None,
                filter: false,
                layers: vec![],
            };
            create(lua, &s, plugin, kind, props)
        })?,
    )?;

    install_layers(lua, shell, plugin, st.clone())?;

    // fonts
    let fonts = lua.create_table()?;
    let s = st.clone();
    fonts.set(
        "add",
        lua.create_function(move |_, t: Table| {
            let family: String = t.get::<Option<String>>("family")?.ok_or_else(|| mlua::Error::runtime("fonts.add: family is needed"))?;
            let file: String = t.get::<Option<String>>("file")?.ok_or_else(|| mlua::Error::runtime("fonts.add: file is needed"))?;
            let weight: u16 = t.get::<Option<u16>>("weight")?.unwrap_or(400);
            let default: bool = t.get::<Option<bool>>("default")?.unwrap_or(false);
            let pixels = match t.get::<Value>("pixels")? {
                Value::Nil => 0.0,
                v => need_num("pixels", &v)?.clamp(1.0, 256.0),
            };
            let mut s = s.borrow_mut();
            // (a font is read like any file: its own folder is free)
            let path = crate::host::api::files::may_read(&mut s, plugin, file.as_bytes(), "use the font").map_err(mlua::Error::runtime)?;
            s.ui.fonts.add(&family, &path.to_string_lossy(), weight, default, pixels).map_err(mlua::Error::runtime)?;
            s.ui.relayout_text();
            Ok(())
        })?,
    )?;
    let s = st.clone();
    fonts.set("has", lua.create_function(move |_, family: String| Ok(s.borrow().ui.fonts.has_family(&family)))?)?;
    // fonts.use{ text = "...", icons = "...", shadow = { x =, y =, color = } }: families instead of the default one and of "icons", for everything that names
    // none; nothing: the usual ones again
    let s = st.clone();
    fonts.set(
        "use",
        lua.create_function(move |_, t: Option<Table>| {
            let mut s = s.borrow_mut();
            let echo = match t.as_ref().map(|t| t.get::<Option<Table>>("shadow")).transpose()?.flatten() {
                Some(e) => {
                    let far = |key: &str| -> mlua::Result<f32> {
                        match e.get::<Value>(key)? {
                            Value::Nil => Ok(1.0),
                            v => num(&v).filter(|n| n.is_finite()).map(|n| (n as f32).clamp(-100.0, 100.0)).ok_or_else(|| mlua::Error::runtime(format!("fonts.use: shadow.{key} is a number"))),
                        }
                    };
                    let color = match e.get::<Option<String>>("color")? {
                        None => [0.0, 0.0, 0.0, 0.5],
                        Some(c) => crate::ui::look::color::parse_hex(&c).ok_or_else(|| mlua::Error::runtime(format!("fonts.use: shadow.color is a colour such as \"#00000080\", not \"{c}\"")))?,
                    };
                    Some(crate::ui::text::Echo { x: far("x")?, y: far("y")?, color })
                }
                None => None,
            };
            let families = t.map(|t| -> mlua::Result<_> { Ok((t.get::<Option<String>>("text")?, t.get::<Option<String>>("icons")?)) }).transpose()?;
            for f in families.iter().flat_map(|f| [&f.0, &f.1]).flatten() {
                if !s.ui.fonts.has_family(f) {
                    return err(format!("fonts.use: there's no family \"{f}\" (fonts.add makes one)"));
                }
            }
            s.ui.fonts.instead(plugin, families, echo);
            s.ui.relayout_text();
            Ok(())
        })?,
    )?;
    ui.set("fonts", fonts)?;
    pictures::install(lua, &ui, plugin, &st)?;

    // shell.ui.measure("text", { size =, weight =, family = }) -> width, height
    let s = st.clone();
    ui.set(
        "measure",
        lua.create_function(move |_, (text, o): (Value, Option<Table>)| {
            let sp = spans(&text)?;
            let mut style = default_text_style();
            if let Some(o) = o {
                style.size = o.get::<Option<f32>>("size")?.unwrap_or(style.size);
                style.weight = o.get::<Option<u16>>("weight")?.unwrap_or(style.weight);
                style.family = o.get("family")?;
                style.tabular = o.get::<Option<bool>>("tabular")?.unwrap_or(false);
                style.line_height = o.get::<Option<f32>>("line_height")?.unwrap_or(style.line_height);
            }
            let l = s.borrow_mut().ui.fonts.layout(&sp, &style, None);
            Ok((l.width, l.height))
        })?,
    )?;

    // the theme: shell.ui.theme.accent = "#f47521"; shell.ui.theme:set({ ... }, 0.3), where what
    // it moves with can be left out (each element's own transition, then)
    let theme = lua.create_table()?;
    let tmt = lua.create_table()?;
    let s = st.clone();
    let set_many = lua.create_function(move |_, (_this, t, tr): (Value, Table, Value)| {
        let motion = values::motion("theme:set", &tr)?;
        let mut all = vec![];
        for pair in t.pairs::<String, String>() {
            let (k, v) = pair?;
            let c = crate::ui::parse_hex(&v).ok_or_else(|| mlua::Error::runtime(format!("theme.{k}: \"{v}\" is not #rgb, #rrggbb or #rrggbbaa")))?;
            all.push((k, c));
        }
        s.borrow_mut().ui.set_theme(all, motion);
        Ok(())
    })?;
    let s = st.clone();
    tmt.set(
        "__index",
        lua.create_function(move |lua, (_t, k): (Value, String)| {
            if k == "set" {
                return Ok(Value::Function(set_many.clone()));
            }
            Ok(match s.borrow().ui.theme.get(&k) {
                Some(c) => Value::String(lua.create_string(crate::ui::to_hex(*c))?),
                None => Value::Nil,
            })
        })?,
    )?;
    let s = st.clone();
    tmt.set(
        "__newindex",
        lua.create_function(move |_, (_t, k, v): (Value, String, String)| {
            let c = crate::ui::parse_hex(&v).ok_or_else(|| mlua::Error::runtime(format!("theme.{k}: \"{v}\" is not #rgb, #rrggbb or #rrggbbaa")))?;
            s.borrow_mut().ui.set_theme(vec![(k, c)], None);
            Ok(())
        })?,
    )?;
    theme.set_metatable(Some(tmt))?;
    ui.raw_set("theme", theme)?;

    // shell.ui.scale
    let mt = lua.create_table()?;
    // shell.ui.focused: what has the keyboard's focus
    let s = st.clone();
    mt.set(
        "__index",
        lua.create_function(move |lua, (_t, k): (Value, String)| {
            match k.as_str() {
                "scale" => Ok(Value::Number(s.borrow().ui.scale_to as f64)),
                // the interface's size in its units (while plugins load, the size the window opens with)
                "width" | "height" => {
                    let s = s.borrow();
                    let (w, h) = if s.loading { (s.initial.width as f32 / s.ui.scale_to, s.initial.height as f32 / s.ui.scale_to) } else { s.ui.size() };
                    Ok(Value::Number(if k == "width" { w } else { h } as f64))
                }
                "corners" => Ok(Value::Number(s.borrow().ui.corners() as f64)),
                // whether the desktop is "dark" or "light" (nil: it doesn't say)
                "color_scheme" => match s.borrow().color_scheme {
                    Some(name) => Ok(Value::String(lua.create_string(name)?)),
                    None => Ok(Value::Nil),
                },
                "motion" => {
                    let now = Amount::now();
                    let name = Amount::NAMES.iter().find(|n| n.1 == now).map_or("full", |n| n.0);
                    Ok(Value::String(lua.create_string(name)?))
                }
                "focus_shows" => Ok(Value::String(lua.create_string(if s.borrow().ui.focus_shows() { "keys" } else { "always" })?)),
                "focused" => {
                    let has = s.borrow().ui.focus.first().copied();
                    has.map_or(Ok(Value::Nil), |id| el(lua, &s, plugin, id))
                }
                _ => Ok(Value::Nil),
            }
        })?,
    )?;
    let s = st.clone();
    mt.set(
        "__newindex",
        lua.create_function(move |_, (_t, k, v): (Value, String, Value)| match k.as_str() {
            "scale" => {
                let n = need_num("scale", &v)?;
                // (eased once the interface is shown)
                let mut s = s.borrow_mut();
                let gently = !s.loading;
                s.ui.set_scale(n, gently);
                Ok(())
            }
            // how round corners are in the whole interface
            "corners" => {
                let n = need_num("corners", &v)?;
                let mut s = s.borrow_mut();
                let gently = !s.loading;
                s.ui.set_corners(n, gently);
                Ok(())
            }
            // how much moves in the whole interface
            "motion" => {
                let m = values::amount(&v)?;
                s.borrow_mut().ui.set_motion(m);
                Ok(())
            }
            // which focus is seen
            "focus_shows" => {
                let keys = match v.as_string().map(|s| s.to_string_lossy()).as_deref() {
                    Some("keys") => true,
                    Some("always") => false,
                    _ => return err("focus_shows is \"always\" or \"keys\""),
                };
                s.borrow_mut().ui.set_focus_shows(keys);
                Ok(())
            }
            other => err(format!("shell.ui.{other} can't be set")),
        })?,
    )?;
    ui.set_metatable(Some(mt))?;
    shell.set("ui", ui)?;
    Ok(())
}
