//! `shell.settings` and the keys a user can change. A plugin says what its settings are: what
//! they're called, what they are until they're changed, and what they can be. mps keeps them (one
//! file for each plugin) and checks every value, so a plugin never reads one that can't be. Any
//! plugin can draw the window to change them in, from `shell.settings.pages()`; `base` does.
//!
//! A key someone can change is a setting too: `shell.keys.add("Playback", { { "Mute", "mute", "m",
//! action = fn } })` makes the action `mute`, and its keys are the setting `keys.mute`.

use crate::host::api::{handle, St};
use crate::host::api::ui::num;
use crate::host::{log, api::ui::styles, Bind, State, Topic};
use mlua::{Function, Lua, LuaSerdeExt, Table, Value};
use serde_json::Value as Json;
use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

/// the settings file is written this long after a change: a slider makes many
const SOON: Duration = Duration::from_millis(400);
/// the page the keys are on
const KEYS: &str = "Keys";

enum Kind {
    Switch,
    Number { least: f64, most: f64, step: Option<f64>, unit: Option<String>, zero: Option<String> },
    /// a list of { label, value }, or a function that gives one
    Choice(Value),
    /// `secret`: shown as dots (keys, passwords)
    Text { hint: Option<String>, secret: bool },
    /// "#rrggbb", or the name of a colour of the theme
    Color,
    Folder,
    File,
    /// not a value: something to do
    Button { text: String, action: Function },
    /// what runs, and the number of its bindings
    Keys { action: Function, repeats: bool, priority: Option<i64>, id: u64 },
}

struct Item {
    label: String,
    key: String,
    about: Option<String>,
    /// other words it's found by
    words: Option<String>,
    kind: Kind,
    default: Json,
    /// nil, a boolean or a function
    enabled: Value,
    /// the same: whether it's there at all
    shown: Value,
}

struct Section {
    id: u64,
    plugin: usize,
    page: String,
    icon: Option<String>,
    title: Option<String>,
    about: Option<String>,
    order: f64,
    items: Vec<Item>,
}

struct Watcher {
    id: u64,
    plugin: usize,
    /// whose setting
    of: usize,
    key: String,
    func: Function,
}

#[derive(Default)]
pub struct Settings {
    sections: Vec<Section>,
    watchers: Vec<Watcher>,
    changed: VecDeque<(usize, String)>,
    /// files to write, and when
    pub dirty: HashSet<usize>,
    pub due: Option<Instant>,
    /// saved values that can't be, said once
    told: HashSet<(usize, String)>,
}

fn wrong<T>(what: String) -> mlua::Result<T> {
    Err(mlua::Error::runtime(what))
}

fn because(call: &str, e: mlua::Error) -> mlua::Error {
    let why = match e {
        mlua::Error::RuntimeError(m) => m,
        e => e.to_string(),
    };
    mlua::Error::runtime(format!("{call}: {why}"))
}

/// as an ordinary table: mlua marks its lists with a metatable that's closed to scripts, which
/// `table.clone` then refuses
pub fn plain(lua: &Lua, v: &Json) -> mlua::Result<Value> {
    lua.to_value_with(v, mlua::serde::ser::Options::new().set_array_metatable(false).serialize_none_to_null(false).serialize_unit_to_null(false))
}

/// the same number is the same value: 5, not 5.0
fn tidy(v: Json) -> Json {
    match v {
        Json::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 9e15 => Json::from(f as i64),
            _ => Json::Number(n),
        },
        Json::Array(a) => Json::Array(a.into_iter().map(tidy).collect()),
        Json::Object(o) => Json::Object(o.into_iter().map(|(k, v)| (k, tidy(v))).collect()),
        v => v,
    }
}

fn json(v: Value) -> mlua::Result<Json> {
    serde_json::to_value(&v).map(tidy).map_err(mlua::Error::external)
}

fn kind_of(v: &Json) -> &'static str {
    match v {
        Json::Null => "nothing",
        Json::Bool(_) => "true or false",
        Json::Number(_) => "a number",
        Json::String(_) => "text",
        Json::Array(_) => "a list",
        Json::Object(_) => "a table",
    }
}

/// a list of { label, value }
fn choices(t: &Table) -> mlua::Result<Vec<(String, Json)>> {
    let mut out = vec![];
    for c in t.sequence_values::<Value>() {
        let Value::Table(c) = c? else { return wrong("a choice is { label, value }".into()) };
        let Value::String(label) = c.raw_get::<Value>(1)? else { return wrong("a choice begins with its label: { \"Auto\", \"auto\" }".into()) };
        let v = json(c.raw_get(2)?)?;
        if !matches!(v, Json::Bool(_) | Json::Number(_) | Json::String(_)) {
            return wrong(format!("the choice \"{}\" needs a value: text, a number, true or false", label.to_string_lossy()));
        }
        out.push((label.to_string_lossy().to_string(), v));
    }
    if out.is_empty() {
        return wrong("choices is an empty list".into());
    }
    Ok(out)
}

/// a key's name as key presses have it
pub fn key_name(given: &str) -> Result<String, String> {
    let (mut ctrl, mut alt, mut logo, mut shift) = (false, false, false, false);
    let mut rest = given;
    while let Some((m, r)) = rest.split_once('+').filter(|(m, r)| !m.is_empty() && !r.is_empty()) {
        match m {
            "Ctrl" => ctrl = true,
            "Alt" => alt = true,
            "Super" => logo = true,
            "Shift" => shift = true,
            _ => return Err(format!("\"{given}\": \"{m}\" is not Ctrl, Alt, Super or Shift")),
        }
        rest = r;
    }
    let mut chars = rest.chars();
    let one = chars.next().filter(|c| chars.next().is_none() && *c > ' ');
    let key = match one {
        // (Shift is part of what's typed: Shift and a letter is the capital one)
        Some(c) if shift && c.is_alphabetic() => c.to_uppercase().to_string(),
        Some(c) if shift => return Err(format!("\"{given}\": write what it types together with Shift, as \"?\" or \"!\", rather than \"Shift+{c}\"")),
        Some(c) => c.to_string(),
        None if matches!(rest, "MouseLeft" | "MouseRight") => return Err(format!("\"{given}\": the left and right mouse buttons have their own jobs; MouseMiddle, MouseBack and MouseForward can be bound")),
        None if crate::window::input::keys::known(rest) => format!("{}{rest}", if shift { "Shift+" } else { "" }),
        None => return Err(format!("\"{given}\": there's no key called \"{rest}\" (a character, or a name such as Space, Enter, Escape, Left, PageUp, F5, MediaPlayPause, MouseMiddle)")),
    };
    Ok(format!("{}{}{}{key}", if ctrl { "Ctrl+" } else { "" }, if alt { "Alt+" } else { "" }, if logo { "Super+" } else { "" }))
}

/// whether that can be a colour: a code, or a name of the theme's
pub fn colour(s: &str) -> bool {
    crate::ui::parse_hex(s).is_some() || styles::good_name(s)
}

impl Kind {
    fn name(&self) -> &'static str {
        match self {
            Kind::Switch => "switch",
            Kind::Number { .. } => "number",
            Kind::Choice(_) => "choice",
            Kind::Text { .. } => "text",
            Kind::Color => "color",
            Kind::Folder => "folder",
            Kind::File => "file",
            Kind::Button { .. } => "button",
            Kind::Keys { .. } => "keys",
        }
    }

    /// the value as it's kept, or why it can't be one
    fn check(&self, v: Json) -> Result<Json, String> {
        let not = |what: &str| Err(format!("it's {what}, not {}", kind_of(&v)));
        match self {
            Kind::Button { .. } => Err("it has no value".into()),
            Kind::Switch if v.is_boolean() => Ok(v),
            Kind::Switch => not("true or false"),
            Kind::Number { least, most, .. } => match v.as_f64() {
                Some(n) if n >= *least && n <= *most => Ok(v),
                Some(n) => Err(format!("it's between {least} and {most}, not {n}")),
                None => not("a number"),
            },
            // (what a function gives changes, such as the devices there are: what was chosen stays)
            Kind::Choice(Value::Table(t)) => {
                let all = choices(t).map_err(|e| e.to_string())?;
                if all.iter().any(|c| c.1 == v) {
                    return Ok(v);
                }
                let all: Vec<String> = all.iter().map(|c| c.1.to_string()).collect();
                Err(format!("it's one of {}, not {v}", all.join(", ")))
            }
            Kind::Choice(_) if matches!(v, Json::Bool(_) | Json::Number(_) | Json::String(_)) => Ok(v),
            Kind::Choice(_) => not("text, a number, true or false"),
            Kind::Color => match v.as_str() {
                Some(s) if colour(s) => Ok(v),
                _ => Err(format!("it's a colour (\"#rrggbb\", or the name of one of the theme's), not {v}")),
            },
            Kind::Text { .. } if v.is_string() => Ok(v),
            Kind::Text { .. } => not("text"),
            Kind::Folder | Kind::File => match v.as_str() {
                Some(s) if s.is_empty() || s.starts_with('/') || s.starts_with("~/") => Ok(v),
                _ => Err("it's a full path, or \"\" for none".into()),
            },
            Kind::Keys { .. } => {
                let given = match v {
                    Json::String(_) => vec![v],
                    Json::Array(a) => a,
                    Json::Object(o) if o.is_empty() => vec![],      // (an empty table is either)
                    v => return Err(format!("it's a list of keys, not {}", kind_of(&v))),
                };
                let mut out: Vec<Json> = vec![];
                for k in given {
                    let Json::String(k) = k else { return Err("a key's name is text".into()) };
                    let k = Json::from(key_name(&k)?);
                    if !out.contains(&k) {
                        out.push(k);
                    }
                }
                Ok(Json::Array(out))
            }
        }
    }
}

// ---------------------------------------------------------------- what's kept

fn file(s: &State, plugin: usize) -> std::path::PathBuf {
    s.paths.data.join(&s.plugins[plugin].name).join("settings.json")
}

fn saved(s: &mut State, plugin: usize) -> &mut serde_json::Map<String, Json> {
    if s.plugins[plugin].settings.is_none() {
        let path = file(s, plugin);
        let name = s.plugins[plugin].name.clone();
        let map = match std::fs::read_to_string(&path) {
            Err(_) => Default::default(),
            Ok(t) => match serde_json::from_str::<Json>(&t) {
                Ok(Json::Object(m)) => m,
                _ if t.trim().is_empty() => Default::default(),
                _ => {
                    // (it would be written over with the next change)
                    let kept = path.with_extension("json.broken");
                    let _ = std::fs::rename(&path, &kept);
                    log(&name, "warn", &format!("its settings couldn't be read, so it starts without any; the file is kept as {}", kept.display()));
                    Default::default()
                }
            },
        };
        s.plugins[plugin].settings = Some(map);
    }
    s.plugins[plugin].settings.as_mut().unwrap()
}

/// writes the files that are waiting
pub fn write(s: &mut State) {
    s.settings.due = None;
    for p in std::mem::take(&mut s.settings.dirty) {
        let path = file(s, p);
        let text = serde_json::to_string_pretty(saved(s, p)).unwrap_or_default();
        if let Err(e) = crate::host::api::files::real(&path).and_then(|p| crate::host::api::files::write_atomic(&p, text.as_bytes()).map_err(|e| format!("{}: {e}", p.display()))) {
            log(&s.plugins[p].name, "error", &format!("its settings couldn't be saved: {e}"));
        }
    }
}

fn find<'a>(s: &'a State, plugin: usize, key: &str) -> Option<&'a Item> {
    s.settings.sections.iter().filter(|x| x.plugin == plugin).flat_map(|x| &x.items).find(|i| i.key == key && !matches!(i.kind, Kind::Button { .. }))
}

/// what a setting is now. Null: it isn't set, and nobody said what it is without that
fn value(s: &mut State, plugin: usize, key: &str) -> Json {
    let set = saved(s, plugin).get(key).cloned().map(tidy);
    let Some(i) = find(s, plugin, key) else { return set.unwrap_or(Json::Null) };
    let Some(v) = set else { return i.default.clone() };
    let default = i.default.clone();
    match i.kind.check(v) {
        Ok(v) => v,
        Err(e) => {
            if s.settings.told.insert((plugin, key.into())) {
                log(&s.plugins[plugin].name, "warn", &format!("the setting \"{key}\" in settings.json can't be used, so it's {default}: {e}"));
            }
            default
        }
    }
}

/// changes a setting; Null: back to how it was
fn change(s: &mut State, plugin: usize, key: &str, v: Json) -> mlua::Result<()> {
    let before = value(s, plugin, key);
    let mut v = v;
    if let Some(i) = find(s, plugin, key) {
        if !v.is_null() {
            v = i.kind.check(v).map_err(|e| mlua::Error::runtime(format!("the setting \"{key}\": {e}")))?;
        }
        // (what's as it would be anyway isn't kept, so it goes along if that's ever another)
        if v == i.default {
            v = Json::Null;
        }
    }
    let map = saved(s, plugin);
    let was = if v.is_null() { map.remove(key) } else { map.insert(key.into(), v.clone()) };
    if was.unwrap_or(Json::Null) != v {
        s.settings.dirty.insert(plugin);
        s.settings.due.get_or_insert_with(|| Instant::now() + SOON);
    }
    s.settings.told.remove(&(plugin, key.into()));
    if value(s, plugin, key) != before {
        bind(s, plugin, key);
        // (a menu may show it, or the key)
        s.menus.changed();
        let what = (plugin, key.to_string());
        if !s.settings.changed.contains(&what) {
            s.settings.changed.push_back(what);
        }
    }
    Ok(())
}

/// whether a setting is a secret that `caller` may not read: only its own plugin may
fn hidden(s: &State, of: usize, key: &str, caller: usize) -> bool {
    caller != of && find(s, of, key).is_some_and(|i| matches!(i.kind, Kind::Text { secret: true, .. }))
}

/// a setting's value as `caller` may see it: "" for another plugin's secret
fn value_for(s: &mut State, of: usize, key: &str, caller: usize) -> Json {
    if hidden(s, of, key, caller) { Json::String(String::new()) } else { value(s, of, key) }
}

/// whether a setting is other than its default
fn is_set(s: &mut State, of: usize, key: &str) -> bool {
    let default = find(s, of, key).map_or(Json::Null, |i| i.default.clone());
    value(s, of, key) != default
}

/// changing another plugin's setting, or pressing its button, asks for "settings"; a plugin's own are free.
/// Nothing may be borrowed
fn may_change(st: &St, caller: usize, of: usize, what: &str, key: &str) -> mlua::Result<()> {
    if caller == of {
        return Ok(());
    }
    let target = format!("{}:{key}", st.borrow().plugins[of].name);
    st.borrow_mut().permit(caller, crate::host::trust::permission::Kind::Settings, what, &target, crate::host::trust::scope::Want::Anything).map_err(mlua::Error::runtime)
}

/// a setting as a plugin names it: one of its own, or "plugin:name" for one a dependency says it has
fn named(st: &St, plugin: usize, given: &str) -> mlua::Result<(usize, String)> {
    let Some((owner, key)) = given.split_once(':') else { return Ok((plugin, given.into())) };
    let of = crate::host::plugins::modules::dependency(st, plugin, owner).map_err(|e| mlua::Error::runtime(format!("the setting \"{given}\": {e}")))?;
    if of != plugin && find(&st.borrow(), of, key).is_none() {
        return wrong(format!("{owner} has no setting \"{key}\""));
    }
    Ok((of, key.into()))
}

/// tells who waits for it what changed. Nothing may be borrowed
pub(in crate::host) fn news(host: &crate::host::Host) {
    let mut left = 1000;
    loop {
        let Some((of, key)) = host.st.borrow_mut().settings.changed.pop_front() else { return };
        if left == 0 {
            log(&host.st.borrow().plugins[of].name, "error", &format!("the setting \"{key}\" is changed again and again by what waits for changes"));
            host.st.borrow_mut().settings.changed.clear();
            return;
        }
        left -= 1;
        let watchers: Vec<(u64, usize, Function)> = {
            let s = host.st.borrow();
            s.settings.watchers.iter().filter(|w| w.of == of && w.key == key).map(|w| (w.id, w.plugin, w.func.clone())).collect()
        };
        // (a secret's value goes to its own plugin only: the others hear "")
        let now = |lua: &Lua, p: usize| -> mlua::Result<Value> { give(lua, value_for(&mut host.st.borrow_mut(), of, &key, p)) };
        for (id, p, f) in watchers {
            if host.st.borrow().settings.watchers.iter().any(|w| w.id == id) {
                host.call(p, &f, |lua| Ok(mlua::MultiValue::from_vec(vec![now(lua, p)?])));
            }
        }
        let name = format!("{}:{key}", host.st.borrow().plugins[of].name);
        host.fire_each(&Topic::Settings("change".into()), None, |lua, p| {
            Ok(mlua::MultiValue::from_vec(vec![Value::String(lua.create_string(&name)?), now(lua, p)?]))
        });
    }
}

fn give(lua: &Lua, v: Json) -> mlua::Result<Value> {
    if v.is_null() { Ok(Value::Nil) } else { plain(lua, &v) }
}

impl Settings {
    /// takes a plugin's out
    pub fn forget(&mut self, plugin: usize) {
        self.sections.retain(|x| x.plugin != plugin);
        self.unwatch(|w| w.plugin == plugin || w.of == plugin);
    }
    fn unwatch(&mut self, which: impl Fn(&Watcher) -> bool) {
        self.watchers.retain(|w| !which(w));
    }
}

// ---------------------------------------------------------------- keys

/// binds an action to the keys it has now (nothing, for a setting that's no action's)
fn bind(s: &mut State, plugin: usize, key: &str) {
    let Some((id, func, repeat, priority)) = find(s, plugin, key).and_then(|i| match &i.kind {
        Kind::Keys { action, repeats, priority, id } => Some((*id, action.clone(), *repeats, *priority)),
        _ => None,
    }) else { return };
    s.binds.retain(|b| b.id != id);
    for k in keys_of(s, plugin, key) {
        s.binds.push(Bind { id, plugin, key: k, func: func.clone(), repeat, priority });
    }
}

fn keys_of(s: &mut State, plugin: usize, key: &str) -> Vec<String> {
    match value(s, plugin, key) {
        Json::Array(a) => a.into_iter().filter_map(|k| k.as_str().map(String::from)).collect(),
        _ => vec![],
    }
}

/// the action called `name` ("mute", or "base:mute"): what it runs, and the first of its keys
pub fn action(st: &St, plugin: usize, name: &str) -> Result<((usize, Function), Option<String>), String> {
    let (owner, short, _) = styles::full_name(st, plugin, name).map_err(|e| format!("the action \"{name}\": {e}"))?;
    let key = format!("keys.{short}");
    let mut s = st.borrow_mut();
    let Some(Item { kind: Kind::Keys { action, .. }, .. }) = find(&s, owner, &key) else {
        return Err(format!("{} has no action \"{short}\" (shell.keys.add makes them)", s.plugins[owner].name));
    };
    let f = action.clone();
    Ok(((owner, f), keys_of(&mut s, owner, &key).into_iter().next()))
}

// ---------------------------------------------------------------- what plugins say

fn text(t: &Table, k: &str) -> mlua::Result<Option<String>> {
    match t.raw_get::<Value>(k)? {
        Value::Nil => Ok(None),
        Value::String(s) => Ok(Some(s.to_string_lossy().to_string())),
        v => wrong(format!("{k} is text, not {}", v.type_name())),
    }
}

/// reads a setting, or with `keys` an action and its keys
fn item(t: &Table, keys: bool, id: impl FnOnce() -> u64) -> mlua::Result<Item> {
    let Value::String(label) = t.raw_get::<Value>(1)? else {
        return wrong(if keys { "an action begins with its label: { \"Mute\", \"mute\", \"m\", action = fn }" } else { "a setting begins with its label: { \"Resume\", \"resume\", true }" }.into());
    };
    let label = label.to_string_lossy().to_string();
    read_item(t, keys, label.clone(), id).map_err(|e| because(&format!("\"{label}\""), e))
}

fn read_item(t: &Table, keys: bool, label: String, id: impl FnOnce() -> u64) -> mlua::Result<Item> {
    let button = !keys && t.contains_key("action")?;
    let takes: &[&str] = match (keys, button) {
        (true, _) => &["action", "repeats", "priority", "about", "words"],
        (_, true) => &["action", "button", "about", "words", "enabled", "shown"],
        _ => &["choices", "range", "step", "unit", "zero", "kind", "hint", "about", "words", "enabled", "shown"],
    };
    for pair in t.pairs::<Value, Value>() {
        match pair?.0 {
            Value::Integer(n) if (1..=3).contains(&n) => {}
            Value::Number(n) if [1.0, 2.0, 3.0].contains(&n) => {}
            Value::String(k) if takes.contains(&&*k.to_string_lossy()) => {}
            k => return wrong(format!("it has no {} (after what comes first, it takes {})", k.to_string()?, takes.join(", "))),
        }
    }
    let action = |what: &str| match t.raw_get::<Value>("action")? {
        Value::Function(f) => Ok(f),
        v => wrong(format!("{what} a function in action, not {}", v.type_name())),
    };
    let (enabled, shown): (Value, Value) = (t.raw_get("enabled")?, t.raw_get("shown")?);
    for (name, v) in [("enabled", &enabled), ("shown", &shown)] {
        if !matches!(v, Value::Nil | Value::Boolean(_) | Value::Function(_)) {
            return wrong(format!("{name} is true, false or a function that says so"));
        }
    }
    let (about, words) = (text(t, "about")?, text(t, "words")?);
    if button {
        let Some(on) = text(t, "button")? else { return wrong("button is missing: what's on the button".into()) };
        return Ok(Item { label, key: String::new(), about, words, kind: Kind::Button { text: on, action: action("a button needs")? }, default: Json::Null, enabled, shown });
    }
    let key = match t.raw_get::<Value>(2)? {
        Value::String(k) if styles::good_name(&k.to_string_lossy()) => k.to_string_lossy().to_string(),
        Value::String(_) => return wrong("its name, after the label, is letters, digits, _ - .".into()),
        _ => return wrong("its name is missing, after the label".into()),
    };
    let default = json(t.raw_get(3)?)?;
    if keys {
        let repeats = match t.raw_get::<Value>("repeats")? {
            Value::Nil => false,
            Value::Boolean(b) => b,
            _ => return wrong("repeats is true or false".into()),
        };
        let priority = match t.raw_get::<Value>("priority")? {
            Value::Nil => None,
            v => match num(&v).filter(|n| n.fract() == 0.0) {
                Some(n) => Some(n as i64),
                None => return wrong("priority is a whole number".into()),
            },
        };
        let kind = Kind::Keys { action: action("an action needs")?, repeats, priority, id: id() };
        // (none: the user may give it one)
        let default = if default.is_null() { Json::Array(vec![]) } else { default };
        let default = kind.check(default).map_err(mlua::Error::runtime)?;
        return Ok(Item { label, key: format!("keys.{key}"), about, words, kind, default, enabled, shown });
    }
    if key.starts_with("keys.") {
        return wrong("names that begin with \"keys.\" are those of shell.keys.add".into());
    }
    let list: Value = t.raw_get("choices")?;
    let range: Value = t.raw_get("range")?;
    let named = text(t, "kind")?;
    let kind = match (&list, &range, named.as_deref(), &default) {
        (Value::Table(l), Value::Nil, None, _) => {
            choices(l)?;
            Kind::Choice(list)
        }
        (Value::Function(_), Value::Nil, None, _) => Kind::Choice(list),
        (Value::Nil, Value::Table(r), None, _) => {
            let end = |i: i64| r.raw_get::<Value>(i).map(|v| num(&v).filter(|n| n.is_finite()));
            let (Some(least), Some(most)) = (end(1)?, end(2)?) else { return wrong("range is { least, most }".into()) };
            let step = match t.raw_get::<Value>("step")? {
                Value::Nil => None,
                v => match num(&v).filter(|n| *n > 0.0) {
                    Some(n) => Some(n),
                    None => return wrong("step is a number above 0".into()),
                },
            };
            if least >= most {
                return wrong("range is { least, most }, and the most has to be more".into());
            }
            Kind::Number { least, most, step, unit: text(t, "unit")?, zero: text(t, "zero")? }
        }
        (Value::Nil, Value::Nil, Some("color"), _) => Kind::Color,
        (Value::Nil, Value::Nil, Some("folder"), _) => Kind::Folder,
        (Value::Nil, Value::Nil, Some("file"), _) => Kind::File,
        (Value::Nil, Value::Nil, Some("secret"), Json::String(_)) => Kind::Text { hint: text(t, "hint")?, secret: true },
        (Value::Nil, Value::Nil, Some("secret"), _) => return wrong("a secret is a text: \"\" until it's given".into()),
        (Value::Nil, Value::Nil, Some(k), _) => return wrong(format!("kind is color, folder, file or secret, not \"{k}\" (what the others are is clear from their values)")),
        (Value::Nil, Value::Nil, None, Json::Bool(_)) => Kind::Switch,
        (Value::Nil, Value::Nil, None, Json::String(_)) => Kind::Text { hint: text(t, "hint")?, secret: false },
        (Value::Nil, Value::Nil, None, Json::Number(_)) => return wrong("a number needs a range: { least, most }".into()),
        (Value::Nil, Value::Nil, None, _) => return wrong("what it is until it's changed is missing, after its name".into()),
        _ => return wrong("it has one of choices (a list or a function), range ({ least, most }) and kind".into()),
    };
    let default = kind.check(default).map_err(|e| mlua::Error::runtime(format!("what it is until it's changed: {e}")))?;
    Ok(Item { label, key, about, words, kind, default, enabled, shown })
}

fn add(lua: &Lua, st: &St, plugin: usize, page: String, items: Table, opts: Option<Table>, keys: bool) -> mlua::Result<Table> {
    let call = format!("{}.add(\"{page}\")", if keys { "keys" } else { "settings" });
    let fail = |e| because(&call, e);
    if !keys && page.split('/').next().is_some_and(|p| p.trim() == KEYS) {
        return Err(fail(mlua::Error::runtime("that page is for shell.keys.add")));
    }
    let parts: Vec<&str> = page.split('/').collect();
    if parts.len() > if keys { 1 } else { 2 } || parts.iter().any(|p| p.trim().is_empty()) {
        return Err(fail(mlua::Error::runtime(if keys { "a group's name has no / in it" } else { "a page is \"Page\", or \"Page/Part\" for a part of one" })));
    }
    let (mut order, mut icon, mut title, mut about) = (0.0, None, None, None);
    for pair in opts.iter().flat_map(|o| o.pairs::<String, Value>()) {
        match pair? {
            (k, v) if k == "order" => match num(&v).filter(|n| n.is_finite()) {
                Some(n) => order = n,
                None => return Err(fail(mlua::Error::runtime("order must be a number"))),
            },
            (k, Value::String(v)) if k == "icon" && !keys => icon = Some(v.to_string_lossy().to_string()),
            (k, Value::String(v)) if k == "title" && !keys => title = Some(v.to_string_lossy().to_string()),
            (k, Value::String(v)) if k == "about" => about = Some(v.to_string_lossy().to_string()),
            (k, v) => return Err(fail(mlua::Error::runtime(format!("it takes order{} and about, not {k} = {}", if keys { "" } else { ", title, icon" }, v.to_string()?)))),
        }
    }
    let mut read: Vec<Item> = vec![];
    for (n, t) in items.sequence_values::<Value>().enumerate() {
        let Value::Table(t) = t? else { return Err(fail(mlua::Error::runtime(format!("number {} in the list is not a table", n + 1)))) };
        let i = item(&t, keys, || st.borrow_mut().id()).map_err(fail)?;
        if !i.key.is_empty() && (read.iter().any(|r| r.key == i.key) || find(&st.borrow(), plugin, &i.key).is_some()) {
            return Err(fail(mlua::Error::runtime(format!("there's already one called \"{}\"", i.key.trim_start_matches("keys.")))));
        }
        read.push(i);
    }
    let mut s = st.borrow_mut();
    let names: Vec<String> = read.iter().filter(|i| !i.key.is_empty()).map(|i| i.key.clone()).collect();
    let page = if keys { format!("{KEYS}/{page}") } else { page };
    let tie = s.settings.sections.iter().find(|x| x.page == page && x.order == order && x.plugin != plugin && x.title != title);
    if let Some(other) = tie {
        let first = &s.plugins[other.plugin].name;
        log(&s.plugins[plugin].name, "warn", &format!("{call}: {first} has a part with the order {order} on that page too, which comes first because it was made first; another order settles it"));
    }
    let id = s.id();
    let after = s.settings.sections.partition_point(|x| x.order <= order);
    s.settings.sections.insert(after, Section { id, plugin, page, icon, title, about, order, items: read });
    for k in &names {
        let mine = keys_of(&mut s, plugin, k);
        let priority = find(&s, plugin, k).and_then(|i| match i.kind { Kind::Keys { priority, .. } => Some(priority), _ => None });
        if let Some(priority) = priority {
            for key in &mine {
                s.tie(plugin, key, priority);
            }
        }
        bind(&mut s, plugin, k);
    }
    drop(s);
    let st = st.clone();
    handle(lua, "remove", move || {
        let mut s = st.borrow_mut();
        let Some(at) = s.settings.sections.iter().position(|x| x.id == id) else { return };
        for i in s.settings.sections.remove(at).items {
            if let Kind::Keys { id, .. } = i.kind {
                s.binds.retain(|b| b.id != id);
            }
        }
    })
}

/// where something is set: the page, or a part of one ("Appearance/Panels")
#[derive(Default)]
struct Page {
    path: String,
    /// the number of a section, and how many items it has
    sections: Vec<(u64, usize)>,
    pages: Vec<Page>,
}

fn page<'a>(all: &'a mut Vec<Page>, path: &str) -> &'a mut Page {
    let at = all.iter().position(|p| p.path == path).unwrap_or_else(|| {
        all.push(Page { path: path.to_string(), ..Default::default() });
        all.len() - 1
    });
    &mut all[at]
}

/// everything there is to set, for a window to change it in. `caller`: the plugin asking (another plugin's
/// secrets read as "", and changing what's another's asks)
fn pages(lua: &Lua, st: &St, caller: usize) -> mlua::Result<Table> {
    let mut all = vec![];
    for x in &st.borrow().settings.sections {
        let whole = page(&mut all, x.page.split('/').next().unwrap_or(&x.page));
        let p = if whole.path == x.page { whole } else { page(&mut whole.pages, &x.page) };
        p.sections.push((x.id, x.items.len()));
    }
    all.sort_by_key(|p| p.path == KEYS);                    // (last)
    give_pages(lua, st, &all, caller)
}

fn give_pages(lua: &Lua, st: &St, all: &[Page], caller: usize) -> mlua::Result<Table> {
    let out = lua.create_table()?;
    for page in all {
        let p = lua.create_table()?;
        p.set("title", page.path.rsplit('/').next())?;
        p.set("path", page.path.as_str())?;
        let list = lua.create_table()?;
        for &(id, count) in &page.sections {
            let t = lua.create_table()?;
            let items = lua.create_table()?;
            for n in 0..count {
                items.raw_push(described(lua, st, id, n, caller)?)?;
            }
            let s = st.borrow();
            let Some(x) = s.settings.sections.iter().find(|x| x.id == id) else { continue };
            t.set("title", x.title.as_deref())?;
            t.set("about", x.about.as_deref())?;
            t.set("plugin", s.plugins[x.plugin].name.as_str())?;
            t.set("items", items)?;
            if let Some(i) = &x.icon {
                p.set("icon", i.as_str())?;
            }
            list.raw_push(t)?;
        }
        p.set("sections", list)?;
        p.set("pages", give_pages(lua, st, &page.pages, caller)?)?;
        out.raw_push(p)?;
    }
    Ok(out)
}

fn described(lua: &Lua, st: &St, section: u64, n: usize, caller: usize) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    let s = st.borrow();
    let Some(x) = s.settings.sections.iter().find(|x| x.id == section) else { return Ok(t) };
    let (i, plugin) = (&x.items[n], x.plugin);
    t.set("label", i.label.as_str())?;
    t.set("about", i.about.as_deref())?;
    t.set("words", i.words.as_deref())?;
    t.set("kind", i.kind.name())?;
    t.set("plugin", s.plugins[plugin].name.as_str())?;
    // (its functions are the plugin's own, in its own Lua: called there)
    let alive = move |st: &St| st.borrow().plugins[plugin].alive;
    for (name, v) in [("enabled", &i.enabled), ("shown", &i.shown)] {
        let (v, st) = (v.clone(), st.clone());
        t.set(name, lua.create_function(move |_, ()| match &v {
            Value::Function(f) if alive(&st) => {
                let _running = crate::host::plugins::watchdog::running(plugin);
                f.call::<bool>(())
            }
            Value::Boolean(b) => Ok(*b),
            _ => Ok(true),
        })?)?;
    }
    if let Kind::Button { text, action } = &i.kind {
        t.set("button", text.as_str())?;
        let (st, a, label) = (st.clone(), (plugin, action.clone()), i.label.clone());
        t.set("press", lua.create_function(move |_, ()| {
            may_change(&st, caller, plugin, "press the settings button", &label)?;
            st.borrow_mut().menus.chosen.push(a.clone());
            Ok(())
        })?)?;
        return Ok(t);
    }
    t.set("name", format!("{}:{}", s.plugins[plugin].name, i.key))?;
    let secret = caller != plugin && matches!(i.kind, Kind::Text { secret: true, .. });
    t.set("default", if secret { Value::String(lua.create_string("")?) } else { give(lua, i.default.clone())? })?;
    match &i.kind {
        Kind::Number { least, most, step, unit, zero } => {
            t.set("least", *least)?;
            t.set("most", *most)?;
            t.set("step", *step)?;
            t.set("unit", unit.as_deref())?;
            t.set("zero", zero.as_deref())?;
        }
        Kind::Choice(v) => {
            let (v, st) = (v.clone(), st.clone());
            t.set("choices", lua.create_function(move |lua, ()| {
                let list = match &v {
                    Value::Function(f) if alive(&st) => {
                        let _running = crate::host::plugins::watchdog::running(plugin);
                        f.call::<Table>(())?
                    }
                    Value::Table(t) => t.clone(),
                    _ => return lua.create_table(),
                };
                let out = lua.create_table()?;
                for (label, v) in choices(&list)? {
                    out.raw_push(lua.create_sequence_from([Value::String(lua.create_string(&label)?), give(lua, v)?])?)?;
                }
                Ok(out)
            })?)?;
        }
        Kind::Text { hint, secret } => {
            t.set("hint", hint.as_deref())?;
            t.set("secret", *secret)?;
        }
        Kind::Keys { priority, .. } => t.set("priority", priority.unwrap_or(0))?,
        _ => {}
    }
    let key = i.key.clone();
    let (s2, k) = (st.clone(), key.clone());
    t.set("get", lua.create_function(move |lua, ()| {
        let v = value_for(&mut s2.borrow_mut(), plugin, &k, caller);
        give(lua, v)
    })?)?;
    let (s2, k) = (st.clone(), key.clone());
    t.set("is_set", lua.create_function(move |_, ()| Ok(is_set(&mut s2.borrow_mut(), plugin, &k)))?)?;
    let s2 = st.clone();
    t.set("set", lua.create_function(move |_, v: Value| {
        let v = json(v)?;
        may_change(&s2, caller, plugin, "change the setting", &key)?;
        change(&mut s2.borrow_mut(), plugin, &key, v)
    })?)?;
    Ok(t)
}

/// `shell.settings`
pub fn install(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    let settings = lua.create_table()?;
    let s = st.clone();
    settings.set("add", lua.create_function(move |lua, (page, items, opts): (String, Table, Option<Table>)| add(lua, &s, plugin, page, items, opts, false))?)?;
    let s = st.clone();
    settings.set("get", lua.create_function(move |lua, (name, default): (String, Value)| {
        let (of, key) = named(&s, plugin, &name)?;
        let v = value_for(&mut s.borrow_mut(), of, &key, plugin);
        if v.is_null() { Ok(default) } else { give(lua, v) }
    })?)?;
    let s = st.clone();
    settings.set("set", lua.create_function(move |_, (name, v): (String, Value)| {
        let (of, key) = named(&s, plugin, &name)?;
        let v = json(v)?;
        may_change(&s, plugin, of, "change the setting", &key)?;
        change(&mut s.borrow_mut(), of, &key, v)
    })?)?;
    // (with what it is now, then with each change)
    let s = st.clone();
    settings.set("observe", lua.create_function(move |lua, (name, func): (String, Function)| {
        let (of, key) = named(&s, plugin, &name)?;
        let v = value_for(&mut s.borrow_mut(), of, &key, plugin);
        let id = s.borrow_mut().id();
        s.borrow_mut().settings.watchers.push(Watcher { id, plugin, of, key, func: func.clone() });
        func.call::<()>(give(lua, v)?)?;
        let s = s.clone();
        handle(lua, "remove", move || s.borrow_mut().settings.unwatch(|w| w.id == id))
    })?)?;
    let s = st.clone();
    settings.set("on", lua.create_function(move |lua, (ev, f): (String, Function)| crate::host::api::sub(lua, &s, plugin, Topic::Settings(ev), f))?)?;
    let s = st.clone();
    settings.set("all", lua.create_function(move |lua, ()| {
        let map = saved(&mut s.borrow_mut(), plugin).clone();
        plain(lua, &Json::Object(map))
    })?)?;
    let s = st.clone();
    settings.set("pages", lua.create_function(move |lua, ()| pages(lua, &s, plugin))?)?;
    Ok(settings)
}

/// `shell.keys.add` and `shell.keys.of`
pub fn install_keys(lua: &Lua, keys: &Table, plugin: usize, st: &St) -> mlua::Result<()> {
    let s = st.clone();
    keys.set("add", lua.create_function(move |lua, (group, actions, opts): (String, Table, Option<Table>)| add(lua, &s, plugin, group, actions, opts, true))?)?;
    let s = st.clone();
    keys.set("of", lua.create_function(move |_, name: String| {
        let (owner, short, _) = styles::full_name(&s, plugin, &name).map_err(mlua::Error::runtime)?;
        let key = format!("keys.{short}");
        if find(&s.borrow(), owner, &key).is_none() {
            return wrong(format!("keys.of: there's no action \"{name}\" (shell.keys.add makes them)"));
        }
        Ok(keys_of(&mut s.borrow_mut(), owner, &key))
    })?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_keys() {
        for (given, name) in [("m", "m"), ("Shift+s", "S"), ("S", "S"), ("Alt+Ctrl+x", "Ctrl+Alt+x"), ("Ctrl+Shift+Left", "Ctrl+Shift+Left"), ("+", "+"), ("Ctrl++", "Ctrl++"), ("Space", "Space"), ("?", "?"), ("F5", "F5"), ("Shift+MediaNext", "Shift+MediaNext"), ("MouseBack", "MouseBack"), ("Alt+Ctrl+MouseMiddle", "Ctrl+Alt+MouseMiddle"), ("Shift+MouseForward", "Shift+MouseForward")] {
            assert_eq!(key_name(given).as_deref(), Ok(name), "{given}");
        }
        for bad in ["", "ctrl+x", "Spaec", "Shift+1", "Ctrl+", " ", "Hyper+x", "MouseLeft", "Ctrl+MouseRight", "middle"] {
            assert!(key_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn bound_names_stay() {
        // what plugins/ and examples/ bind by name, and names key_name gave (they must give themselves)
        for name in ["e", "/", "Menu", "n", "2", "l", "g", "Down", "Up", "s", "d", "Right", "Left", "Escape", "S", "Ctrl+S", "Ctrl+Shift+Left", "Shift+Enter", "Shift", "Keysym:0x1008ff14"] {
            assert_eq!(key_name(name).as_deref(), Ok(name), "{name}");
        }
        for bad in ["Esc", "#x", "Hyper+a", "Shift+1", ""] {
            assert!(key_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn values() {
        let lua = Lua::new();
        let n = Kind::Number { least: 0.0, most: 30.0, step: None, unit: None, zero: None };
        assert_eq!(n.check(tidy(Json::from(5.0))), Ok(Json::from(5)));
        assert!(n.check(Json::from(31)).is_err() && n.check(Json::from("5")).is_err());
        assert!(Kind::Switch.check(Json::from(1)).is_err());
        assert!(Kind::Color.check(Json::from("#ff8800")).is_ok() && Kind::Color.check(Json::from("accent")).is_ok());
        assert!(Kind::Color.check(Json::from("#ff88")).is_err() || crate::ui::parse_hex("#ff88").is_some());
        assert!(Kind::Folder.check(Json::from("videos")).is_err() && Kind::Folder.check(Json::from("~/videos")).is_ok());
        let t: Table = lua.load("{ { 'A', 'a' }, { 'Five', 5 } }").eval().unwrap();
        let c = Kind::Choice(Value::Table(t));
        assert!(c.check(Json::from(5)).is_ok() && c.check(Json::from("a")).is_ok() && c.check(Json::from("b")).is_err());
    }
}
