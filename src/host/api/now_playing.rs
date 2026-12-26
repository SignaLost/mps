//! `shell.now_playing`: what plays, for the desktop's media controls (desktop/now_playing.rs). Each plugin sets what it knows, and
//! of several who set the same, the one that loaded last counts: a plugin comes after those it builds on.

use crate::desktop::bus::Wake;
use crate::desktop::now_playing::{address, start, Press, Shown};
use crate::host::api::ui::styles::priority;
use crate::host::api::{sub_at, St};
use crate::host::trust::{guard, paths};
use crate::host::{log, State, Topic};
use mlua::{Function, Lua, Table, Value};
use std::collections::BTreeMap;
use std::time::Instant;

pub(crate) const EVENTS: [&str; 8] = ["play", "pause", "stop", "next", "previous", "seek", "volume", "speed"];
const FIELDS: &str = "state, title, artist, album, picture, position, length, speed, volume, can_next, can_previous and can_seek";

/// what one plugin set
#[derive(Clone, Debug, PartialEq)]
enum Is {
    Text(String),
    Number(f64, Instant),
    Switch(bool),
}

#[derive(Default)]
pub struct NowPlaying {
    set: BTreeMap<usize, BTreeMap<&'static str, Is>>,
    /// goes up with every file mpv starts
    track: u64,
    changed: bool,
    /// the desktop's side, once something was on
    desktop: Option<Wake<Shown>>,
}

impl NowPlaying {
    /// what counts, and whose it is
    fn get(&self, k: &str) -> Option<&Is> {
        self.set.values().rev().find_map(|p| p.get(k))
    }

    fn put(&mut self, plugin: usize, k: &'static str, v: Option<Is>) {
        let own = self.set.entry(plugin).or_default();
        self.changed |= own.get(k) != v.as_ref();
        match v {
            Some(v) => own.insert(k, v),
            None => own.remove(k),
        };
    }

    pub fn forget(&mut self, plugin: usize) {
        self.changed |= self.set.remove(&plugin).is_some();
    }

    /// mpv goes on to another file
    pub fn next_track(&mut self) {
        self.track += 1;
        self.changed = true;
    }

    fn shown(&self) -> Shown {
        let text = |k| if let Some(Is::Text(s)) = self.get(k) { Some(s.clone()) } else { None };
        let timed = |k| if let Some(Is::Number(n, when)) = self.get(k) { Some((*n, *when)) } else { None };
        let number = |k| timed(k).map(|n| n.0);
        let on = |k| matches!(self.get(k), Some(Is::Switch(true)));
        Shown {
            playing: text("state").map(|s| s == "playing"),
            track: self.track,
            title: text("title"),
            artist: text("artist"),
            album: text("album"),
            picture: text("picture").map(|p| address(p.as_ref())),
            length: number("length"),
            position: timed("position"),
            speed: number("speed"),
            volume: number("volume"),
            can_next: on("can_next"),
            can_previous: on("can_previous"),
            can_seek: on("can_seek"),
        }
    }
}

/// tells the desktop, if something is different (after every batch)
pub fn news(s: &mut State) {
    if s.loading || !std::mem::take(&mut s.now_playing.changed) {
        return;
    }
    let shown = s.now_playing.shown();
    if shown.playing.is_none() && s.now_playing.desktop.is_none() {
        return;
    }
    let to_host = &s.to_host;
    s.now_playing.desktop.get_or_insert_with(|| start(to_host.clone())).send(shown);
}

/// a press there: its event, and what goes with it
pub fn event(p: &Press) -> (&'static str, Option<f64>) {
    match p {
        Press::Play => ("play", None),
        Press::Pause => ("pause", None),
        Press::Stop => ("stop", None),
        Press::Next => ("next", None),
        Press::Previous => ("previous", None),
        Press::Seek(t) => ("seek", Some(*t)),
        Press::Volume(v) => ("volume", Some(*v)),
        Press::Speed(v) => ("speed", Some(*v)),
    }
}

/// what a value is, if it may be that; what it should be, if not
fn read(k: &str, v: &Value) -> Result<(&'static str, Option<Is>), &'static str> {
    const TEXTS: [&str; 5] = ["state", "title", "artist", "album", "picture"];
    const NUMBERS: [&str; 4] = ["position", "length", "speed", "volume"];
    const SWITCHES: [&str; 3] = ["can_next", "can_previous", "can_seek"];
    let find = |l: &[&'static str]| l.iter().find(|n| **n == k).copied();
    let (name, is) = if let Some(name) = find(&TEXTS) {
        let text = if let Value::String(s) = v { Some(s.to_string_lossy()) } else { None };
        match (name, text) {
            ("state", Some(s)) if s != "playing" && s != "paused" => return Err("\"playing\", \"paused\", or nil for nothing"),
            ("picture", Some(s)) if s.contains("://") => return Err("the path of a file, not an address"),
            ("picture" | "state", s) => (name, s.map(|s| Is::Text(s.to_string()))),
            (_, s) => (name, s.map(|s| Is::Text(guard::title(&s)))),
        }
    } else if let Some(name) = find(&NUMBERS) {
        let n = match v {
            Value::Integer(i) => Some(*i as f64),
            Value::Number(n) => Some(*n),
            _ => None,
        };
        let n = n.filter(|n| n.is_finite() && *n >= 0.0);
        (name, n.map(|n| Is::Number(n, Instant::now())))
    } else if let Some(name) = find(&SWITCHES) {
        (name, v.as_boolean().map(Is::Switch))
    } else {
        return Err("");
    };
    match (is, v) {
        (None, Value::Nil) => Ok((name, None)),
        (Some(is), _) => Ok((name, Some(is))),
        (None, _) if TEXTS.contains(&name) => Err("text, or nil"),
        (None, _) if SWITCHES.contains(&name) => Err("true, false, or nil"),
        (None, _) => Err("a number from 0, or nil"),
    }
}

pub(super) fn install(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    let mt = lua.create_table()?;
    let s = st.clone();
    let on = lua.create_function(move |lua, (_this, ev, f, opts): (Value, String, Function, Option<Table>)| {
        let first = priority(&format!("on(\"{ev}\")"), &opts)?.unwrap_or(0);
        sub_at(lua, &s, plugin, Topic::NowPlaying(ev), first, f)
    })?;
    let s = st.clone();
    mt.set(
        "__index",
        lua.create_function(move |lua, (_t, k): (Value, String)| {
            if k == "on" {
                return Ok(Value::Function(on.clone()));
            }
            Ok(match s.borrow().now_playing.get(&k) {
                Some(Is::Text(t)) => Value::String(lua.create_string(t)?),
                Some(Is::Number(n, _)) => Value::Number(*n),
                Some(Is::Switch(b)) => Value::Boolean(*b),
                None => Value::Nil,
            })
        })?,
    )?;
    let s = st.clone();
    mt.set(
        "__newindex",
        lua.create_function(move |_, (_t, k, v): (Value, String, Value)| {
            let (name, mut is) = read(&k, &v).map_err(|should| {
                mlua::Error::runtime(if should.is_empty() { format!("shell.now_playing has no {k} (it has {FIELDS})") } else { format!("shell.now_playing.{k} is {should}") })
            })?;
            let mut s = s.borrow_mut();
            if let ("picture", Some(Is::Text(path))) = (name, &is) {
                // (the desktop reads it for the plugin, so it must be one the plugin may read; never an address, which
                // would have the desktop ask a site for it)
                is = match paths::may_read(&mut s, plugin, path.as_bytes(), "read") {
                    Ok(p) => p.to_str().map(|p| Is::Text(p.to_string())),
                    Err(e) => {
                        let name = s.plugins[plugin].name.clone();
                        log(&name, "warn", &format!("shell.now_playing.picture: {e}"));
                        None
                    }
                };
            }
            s.now_playing.put(plugin, name, is);
            Ok(())
        })?,
    )?;
    t.set_metatable(Some(mt))?;
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_plugin_counts_and_gives_back() {
        let mut n = NowPlaying::default();
        let text = |s: &str| Some(Is::Text(s.into()));
        n.put(0, "title", text("file.mkv"));
        n.put(0, "state", text("playing"));
        n.put(2, "title", text("The Start"));
        n.put(0, "title", text("other.mkv"));
        assert_eq!(n.shown().title.as_deref(), Some("The Start"));
        assert_eq!(n.shown().playing, Some(true));
        n.put(2, "title", None);
        assert_eq!(n.shown().title.as_deref(), Some("other.mkv"));
        n.forget(0);
        assert_eq!(n.shown().playing, None);
    }

    #[test]
    fn values() {
        let lua = Lua::new();
        let s = |s: &str| Value::String(lua.create_string(s).unwrap());
        assert_eq!(read("title", &s("a\nb")), Ok(("title", Some(Is::Text("a b".into())))));
        assert!(read("state", &s("stopped")).is_err());
        assert!(read("title", &Value::Integer(3)).is_err());
        assert!(read("picture", &s("https://a.b/c.png")).is_err());
        assert!(read("length", &Value::Number(f64::NAN)).is_err());
        assert!(read("can_next", &Value::Integer(1)).is_err());
        assert!(matches!(read("speed", &Value::Integer(1)), Ok(("speed", Some(Is::Number(1.0, _))))));
        assert!(read("position", &Value::Integer(-1)).is_err());
        assert_eq!(read("volume", &Value::Nil), Ok(("volume", None)));
        assert_eq!(read("nonsense", &Value::Nil), Err(""));
    }
}
