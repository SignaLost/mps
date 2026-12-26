//! `shell.sounds`: short sounds, and which of them the events of the interface, the window and playback have. mps tells of the
//! events in `EVENTS`, plugins of their own ("base:notice"); none has a sound until a plugin gives it one. Of several
//! who do, the one that loaded last counts. The playing itself is in media/sounds/.

use crate::host::api::ui::styles::good_name;
use crate::host::api::ui::{err, need_num};
use crate::host::api::{files, St};
use crate::host::Msg;
use crate::media::sounds::{At, DoLong, Go, Long, Player, Sound, When, MOST, RATE};
use crate::mpv::{Handle, PVal};
use crate::ui::{Cues, Id, Ui};
use mlua::{Function, Lua, Table, UserData, UserDataMethods, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// those of elements, which can have others instead (`cues`)
pub(crate) const OF_ELEMENTS: [&str; 13] =
    ["press", "release", "click", "double_click", "hover", "focus", "type", "scroll", "drag_start", "drag_end", "drop", "open", "close"];
/// the window's and playback's
const OTHERS: [&str; 13] = ["ready", "fullscreen", "windowed", "start", "finish", "fail", "play", "pause", "seek", "chapter", "volume", "mute", "unmute"];

/// an event again this soon has no sound: a wheel, a volume being dragged
const APART: Duration = Duration::from_millis(50);

/// what of mpv is followed for the events, and to play where the video's sound does (told by `property`)
pub const OBSERVED: [(u64, &str); 6] = [
    (u64::MAX - 3, "pause"),
    (u64::MAX - 4, "mute"),
    (u64::MAX - 5, "volume"),
    (u64::MAX - 6, "chapter"),
    (u64::MAX - 7, "eof-reached"),
    (u64::MAX - 8, "audio-device"),
];

fn event(name: &str) -> Option<&'static str> {
    OF_ELEMENTS.iter().chain(&OTHERS).find(|e| **e == name).copied()
}

/// "base:notice", a plugin's event
fn of_plugin(name: &str) -> bool {
    name.split_once(':').is_some_and(|(p, n)| good_name(p) && good_name(n))
}

fn no_such(what: &str, name: &str) -> mlua::Error {
    mlua::Error::runtime(format!("{what}: there's no event \"{name}\" (a plugin's is \"plugin:event\"; mps has {}, {})", OF_ELEMENTS.join(", "), OTHERS.join(", ")))
}

/// what an event sounds like
#[derive(Clone)]
struct Choice {
    /// one of them each time; none: silence
    sounds: Vec<Arc<Sound>>,
    how: How,
    /// the one played last
    last: usize,
}

/// how loud and high it is
#[derive(Clone, Copy)]
struct How {
    volume: f32,
    pitch: f64,
}

impl How {
    const PLAIN: How = How { volume: 1.0, pitch: 1.0 };

    /// takes `volume` or `pitch`; false: it's neither
    fn take(&mut self, key: &str, v: &Value) -> mlua::Result<bool> {
        match key {
            "volume" => self.volume = zero_to_one(v)?,
            "pitch" => {
                let p = need_num("pitch", v)?;
                if !(0.25..=4.0).contains(&p) {
                    return err("pitch goes from 0.25 to 4 (1: as it is, 2: an octave higher)");
                }
                self.pitch = p as f64;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn of(what: &str, t: Option<Table>) -> mlua::Result<How> {
        let mut how = How::PLAIN;
        for pair in t.iter().flat_map(|t| t.pairs::<String, Value>()) {
            let (k, v) = pair?;
            if !how.take(&k, &v)? {
                return err(format!("{what}: unknown option \"{k}\" (it takes volume and pitch)"));
            }
        }
        Ok(how)
    }
}

fn zero_to_one(v: &Value) -> mlua::Result<f32> {
    let n = need_num("volume", v)?;
    if (0.0..=1.0).contains(&n) { Ok(n) } else { err("volume goes from 0 to 1") }
}

pub struct Sounds {
    /// by plugin, the last loaded last
    set: BTreeMap<usize, HashMap<String, Choice>>,
    player: Player,
    volume: f32,
    music: f32,
    /// when events had a sound last
    lately: HashMap<String, Instant>,
    /// what the pointer is over that can be clicked
    over: Option<Id>,
    /// mpv's last word on what's observed, by its id
    was: HashMap<u64, PVal>,
    /// the file has been playing (what mpv seeks while it opens one is nobody's doing), and has ended
    playing: bool,
    finished: bool,
}

impl Default for Sounds {
    fn default() -> Self {
        Sounds { set: BTreeMap::new(), player: Player::default(), volume: 1.0, music: 1.0, lately: HashMap::new(), over: None, was: HashMap::new(), playing: false, finished: false }
    }
}

impl Sounds {
    pub fn forget(&mut self, plugin: usize) {
        self.set.remove(&plugin);
        self.player.forget(plugin);
    }

    /// something happened: its sound, or else that of `or`
    fn cue(&mut self, name: &str, or: Option<&str>, how: How) {
        let whose = |set: &BTreeMap<usize, HashMap<String, Choice>>, n: &str| set.iter().rev().find(|p| p.1.contains_key(n)).map(|p| *p.0);
        let Some((plugin, name)) = [Some(name), or].into_iter().flatten().find_map(|n| Some((whose(&self.set, n)?, n))) else { return };
        let now = Instant::now();
        if self.lately.get(name).is_some_and(|t| now - *t < APART) {
            return;
        }
        let c = self.set.get_mut(&plugin).unwrap().get_mut(name).unwrap();
        let n = c.sounds.len();
        if n == 0 {
            return;
        }
        if n > 1 {
            // (any but the last one)
            let any = std::time::SystemTime::UNIX_EPOCH.elapsed().map_or(0, |t| t.subsec_nanos() as usize / 1000);
            c.last = (c.last + 1 + any % (n - 1)) % n;
        }
        self.lately.insert(name.to_string(), now);
        self.player.play(&c.sounds[c.last], c.how.volume * how.volume, c.how.pitch * how.pitch);
    }

    /// one of mps's own
    pub fn tell(&mut self, event: &str) {
        self.cue(event, None, How::PLAIN);
    }

    /// one of an element's: `chain` is what it happened to, innermost first. What's said nearest to it counts
    pub fn of_element(&mut self, ui: &Ui, chain: &[Id], event: &'static str) {
        if self.set.is_empty() {
            return;
        }
        for id in chain {
            match ui.elems.get(id).and_then(|e| e.cues.as_deref()) {
                Some(Cues::Silent) => return,
                Some(Cues::Own(all)) => match all.iter().find(|c| c.0 == event) {
                    Some((_, Some(name))) => return self.cue(name, Some(event), How::PLAIN),
                    Some((_, None)) => return,
                    None => {}
                },
                None => {}
            }
        }
        self.tell(event);
    }

    /// the pointer moved onto something that can be clicked, or off it
    pub fn over(&mut self, ui: &Ui, chain: &[Id], target: Option<Id>) {
        let was = std::mem::replace(&mut self.over, target);
        if target.is_some() && was != target {
            self.of_element(ui, chain, "hover");
        }
    }

    /// takes a change of what's in `OBSERVED`; false: it's something else. `ready`: the window is there
    pub fn property(&mut self, mpv: Handle, id: u64, value: &PVal, ready: bool) -> bool {
        let Some((_, name)) = OBSERVED.iter().find(|o| o.0 == id) else { return false };
        let was = self.was.insert(id, value.clone());
        if *name == "audio-device" {
            if let PVal::Str(d) = value {
                self.player.set_device(d);
            }
            return true;
        }
        if *name == "eof-reached" {
            self.finished &= *value == PVal::Bool(true);
        }
        // (the first is how it is, not a change)
        let Some(was) = was.filter(|w| w != value && *w != PVal::Nil && ready) else { return true };
        match (*name, value) {
            // (it pauses by itself at the end)
            ("pause", PVal::Bool(true)) => {
                if self.has("pause") && mpv.property("eof-reached").as_deref() != Some("yes") {
                    self.tell("pause");
                }
            }
            ("pause", PVal::Bool(false)) => self.tell("play"),
            ("mute", PVal::Bool(on)) => self.tell(if *on { "mute" } else { "unmute" }),
            ("volume", PVal::Num(_) | PVal::Int(_)) => self.tell("volume"),
            ("chapter", PVal::Int(_)) if matches!(was, PVal::Int(_)) => self.tell("chapter"),
            ("eof-reached", PVal::Bool(true)) => self.finish(),
            _ => {}
        }
        true
    }

    fn has(&self, name: &str) -> bool {
        self.set.values().any(|p| p.contains_key(name))
    }

    /// (mpv says so in one way when a file stays at its end, in another when it goes on, and sometimes in both)
    fn finish(&mut self) {
        if !std::mem::replace(&mut self.finished, true) {
            self.tell("finish");
        }
    }

    /// one of mpv's events
    pub fn player_event(&mut self, name: &str, data: &PVal) {
        match name {
            "start-file" => {
                self.playing = false;
                self.finished = false;
                self.was.retain(|id, _| OBSERVED.iter().any(|o| o.0 == *id && o.1 != "chapter"));
            }
            "file-loaded" => self.tell("start"),
            "playback-restart" => self.playing = true,
            "seek" if self.playing => self.tell("seek"),
            "end-file" => {
                let reason = if let PVal::Map(m) = data { m.iter().find(|x| x.0 == "reason").map(|x| &x.1) } else { None };
                match reason {
                    Some(PVal::Str(r)) if r == "eof" => self.finish(),
                    Some(PVal::Str(r)) if r == "error" => self.tell("fail"),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- an element's `cues`

/// `cues`: false, or { click = "tab", hover = false }; a name without a plugin's is `me`'s
pub(crate) fn cues(v: &Value, me: &str) -> mlua::Result<Option<Box<Cues>>> {
    let t = match v {
        Value::Nil => return Ok(None),
        Value::Boolean(false) => return Ok(Some(Box::new(Cues::Silent))),
        Value::Table(t) => t,
        _ => return err("cues is false, or a table: { click = \"an event's name\", hover = false }"),
    };
    let mut all = vec![];
    for pair in t.pairs::<String, Value>() {
        let (k, v) = pair?;
        let Some(e) = OF_ELEMENTS.iter().find(|e| **e == k) else {
            return err(format!("cues: elements have no \"{k}\" (they have {})", OF_ELEMENTS.join(", ")));
        };
        let name = match &v {
            Value::Boolean(false) => None,
            Value::String(n) => {
                let n = n.to_str()?.to_string();
                Some(if event(&n).is_some() || of_plugin(&n) {
                    n
                } else if good_name(&n) {
                    format!("{me}:{n}")
                } else {
                    return err(format!("cues.{k}: \"{n}\" isn't a name (letters, digits, _ - .)"));
                })
            }
            _ => return err(format!("cues.{k} is an event's name, or false for none")),
        };
        all.push((*e, name));
    }
    all.sort();
    Ok(Some(Box::new(Cues::Own(all))))
}

pub(crate) fn cues_value(lua: &Lua, c: Option<&Cues>) -> mlua::Result<Value> {
    Ok(match c {
        None => Value::Nil,
        Some(Cues::Silent) => Value::Boolean(false),
        Some(Cues::Own(all)) => {
            let t = lua.create_table()?;
            for (e, n) in all {
                match n {
                    Some(n) => t.set(*e, n.as_str())?,
                    None => t.set(*e, false)?,
                }
            }
            Value::Table(t)
        }
    })
}

// ---------------------------------------------------------------- shell.sounds

/// a sound, as plugins have it
struct Held {
    sound: Kind,
    plugin: usize,
    st: St,
}

enum Kind {
    Short(Arc<Sound>),
    Long(Arc<Long>),
}

/// tells once whether a long one played to its end
struct Over {
    id: u64,
    ended: bool,
    to: std::sync::mpsc::Sender<Msg>,
}

impl Over {
    fn end(mut self) {
        self.ended = true;
    }
}

impl Drop for Over {
    fn drop(&mut self) {
        let _ = self.to.send(Msg::SoundOver { id: self.id, ended: self.ended });
    }
}

fn seconds(what: &str, v: &Value) -> mlua::Result<f32> {
    let n = need_num(what, v)?;
    if (0.0..=60.0).contains(&n) { Ok(n) } else { err(format!("{what} goes from 0 to 60 seconds")) }
}

/// how a long one plays: { volume = 0.6, fade = 2, loop = true, done = fn, replaces = other, when = "end", bar = 2, at = "same" }
fn go(st: &St, plugin: usize, how: Option<Table>) -> mlua::Result<Go> {
    let (mut sound, mut fade, mut again, mut then) = (How::PLAIN, 0.0, false, None);
    let (mut at, mut replaces, mut when) = (At::Seconds(0.0), None, When::Now);
    for pair in how.iter().flat_map(|t| t.pairs::<String, Value>()) {
        let (k, v) = pair?;
        match (k.as_str(), &v) {
            ("fade", v) => fade = seconds("fade", v)?,
            ("loop", Value::Boolean(on)) => again = *on,
            ("done", Value::Function(f)) => then = Some(f.clone()),
            ("at", Value::String(s)) if s.as_bytes() == b"same" => at = At::Same,
            ("at", v) => {
                let n = need_num("at", v)?;
                if n < 0.0 {
                    return err("at: seconds from its start, or \"same\"");
                }
                at = At::Seconds(n as f64);
            }
            ("replaces", v) => match v.as_userdata().and_then(|u| u.borrow::<Held>().ok()).map(|h| if let Kind::Long(l) = &h.sound { Some(l.clone()) } else { None }) {
                Some(Some(l)) => replaces = Some(l),
                _ => return err("replaces is another long sound"),
            },
            ("when", Value::String(s)) if s.as_bytes() == b"end" => when = When::End,
            ("when", _) => return err("when is \"end\" (left out: now)"),
            ("bar", v) => {
                let n = need_num("bar", v)?;
                if !(0.05..=600.0).contains(&n) {
                    return err("bar: how many seconds one takes, from 0.05 to 600");
                }
                when = When::Bar(n as f64);
            }
            ("loop", _) => return err("loop is true or false"),
            ("done", _) => return err("done is a function"),
            _ if sound.take(&k, &v)? => {}
            _ => return err(format!("sound:play: unknown option \"{k}\" (a long one takes volume, pitch, fade, loop, done, at, replaces, when and bar)")),
        }
    }
    if replaces.is_none() && (at == At::Same || when != When::Now) {
        return err("sound:play: at = \"same\", when and bar go with replaces");
    }
    let done = then.map(|f: Function| {
        let s = &mut *st.borrow_mut();
        let id = s.id();
        s.answers.insert(id, (plugin, f));
        let over = Over { id, ended: false, to: s.to_host.clone() };
        Box::new(move || over.end()) as Box<dyn FnOnce() + Send>
    });
    Ok(Go { volume: sound.volume, fade, pitch: sound.pitch, again, done, at, replaces, when })
}

impl UserData for Held {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        // sound:play(), sound:play{ volume = 0.5, pitch = 1.2 }
        m.add_method("play", |_, this, how: Option<Table>| {
            match &this.sound {
                Kind::Short(s) => {
                    let how = How::of("sound:play", how)?;
                    this.st.borrow_mut().sounds.player.play(s, how.volume, how.pitch);
                }
                Kind::Long(l) => {
                    let go = go(&this.st, this.plugin, how)?;
                    this.st.borrow_mut().sounds.player.long(DoLong::Play(this.plugin, l.clone(), go));
                }
            }
            Ok(())
        });
        // sound:stop(), sound:stop(1.5): a long one fades out in so many seconds
        m.add_method("stop", |_, this, fade: Value| {
            let fade = if fade.is_nil() { 0.0 } else { seconds("fade", &fade)? };
            let player = &mut this.st.borrow_mut().sounds.player;
            match &this.sound {
                Kind::Short(_) if fade > 0.0 => return err("sound:stop: only a long sound fades"),
                Kind::Short(s) => player.stop(s),
                Kind::Long(l) => player.long(DoLong::stop(l, fade)),
            }
            Ok(())
        });
        // where a long one is, in seconds; nil: it doesn't play
        m.add_method("position", |_, this, ()| if let Kind::Long(l) = &this.sound { Ok(l.place()) } else { err("sound:position: only a long sound has one") });
        // (in seconds)
        m.add_method("duration", |_, this, ()| {
            Ok(match &this.sound {
                Kind::Short(s) => Some(s.seconds()),
                Kind::Long(l) => l.seconds,
            })
        });
    }
}

/// (events have short ones only: a long one is a file to open)
fn sound(v: &Value) -> Option<Arc<Sound>> {
    v.as_userdata().and_then(|u| u.borrow::<Held>().ok()).and_then(|h| if let Kind::Short(s) = &h.sound { Some(s.clone()) } else { None })
}

/// a sound, several of which any is played, with volume and pitch if they're not to be as they are; or false
fn choice(name: &str, v: &Value) -> mlua::Result<Choice> {
    let mut c = Choice { sounds: vec![], how: How::PLAIN, last: 0 };
    let wrong = || err(format!("sounds.set: {name} is a sound from sounds.add (not a long one), {{ sound, volume =, pitch = }}, or false for none"));
    match v {
        Value::Boolean(false) => {}
        Value::Table(t) => {
            for pair in t.pairs::<Value, Value>() {
                let (k, v) = pair?;
                match &k {
                    Value::Integer(_) | Value::Number(_) => match sound(&v) {
                        Some(s) => c.sounds.push(s),
                        None => return wrong(),
                    },
                    Value::String(k) if c.how.take(&k.to_str()?, &v)? => {}
                    _ => return wrong(),
                }
            }
            if c.sounds.is_empty() {
                return wrong();
            }
        }
        v => match sound(v) {
            Some(s) => c.sounds.push(s),
            None => return wrong(),
        },
    }
    Ok(c)
}

pub fn install(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    let sounds = lua.create_table()?;
    // sounds.add("sounds/click.ogg"), sounds.add("music/one.ogg", { long = true })
    let s = st.clone();
    sounds.set(
        "add",
        lua.create_function(move |_, (file, how): (mlua::LuaString, Option<Table>)| {
            let mut long = false;
            for pair in how.iter().flat_map(|t| t.pairs::<String, Value>()) {
                match pair? {
                    (k, Value::Boolean(on)) if k == "long" => long = on,
                    (k, _) if k == "long" => return err("long is true or false"),
                    (k, _) => return err(format!("sounds.add: unknown option \"{k}\" (it takes long)")),
                }
            }
            let path = files::may_read(&mut s.borrow_mut(), plugin, &file.as_bytes(), "read the sound").map_err(mlua::Error::runtime)?;
            let sound = if long { Long::new(&path).map(|l| Kind::Long(Arc::new(l))) } else { crate::media::sound(&path, RATE, MOST).map(|f| Kind::Short(Arc::new(Sound::new(f)))) };
            let sound = sound.map_err(|e| mlua::Error::runtime(format!("sounds.add: {}: {e}", path.display())))?;
            Ok(Held { sound, plugin, st: s.clone() })
        })?,
    )?;
    // sounds.set{ click = tick, hover = { tock, volume = 0.4 }, ["base:notice"] = { ding, dong } }; nil: none any more
    let s = st.clone();
    sounds.set(
        "set",
        lua.create_function(move |_, t: Option<Table>| {
            let mut all = HashMap::new();
            for pair in t.iter().flat_map(|t| t.pairs::<String, Value>()) {
                let (name, v) = pair?;
                if event(&name).is_none() && !of_plugin(&name) {
                    return Err(no_such("sounds.set", &name));
                }
                let c = choice(&name, &v)?;
                all.insert(name, c);
            }
            let set = &mut s.borrow_mut().sounds.set;
            if all.is_empty() { set.remove(&plugin) } else { set.insert(plugin, all) };
            Ok(())
        })?,
    )?;
    // sounds.cue("notice"): this plugin's "notice" happened
    let s = st.clone();
    sounds.set(
        "cue",
        lua.create_function(move |_, (name, how): (String, Option<Table>)| {
            let how = How::of("sounds.cue", how)?;
            let s = &mut *s.borrow_mut();
            let name = if event(&name).is_some() || of_plugin(&name) {
                name
            } else if good_name(&name) {
                format!("{}:{name}", s.plugins[plugin].name)
            } else {
                return err(format!("sounds.cue: \"{name}\" isn't a name (letters, digits, _ - .)"));
            };
            s.sounds.cue(&name, None, how);
            Ok(())
        })?,
    )?;
    // sounds.volume: of all short ones, every plugin's; sounds.music_volume: of all long ones
    let mt = lua.create_table()?;
    let s = st.clone();
    mt.set(
        "__index",
        lua.create_function(move |_, (_t, k): (Value, String)| {
            let sounds = &s.borrow().sounds;
            Ok(match k.as_str() {
                "volume" => Value::Number(sounds.volume as f64),
                "music_volume" => Value::Number(sounds.music as f64),
                _ => Value::Nil,
            })
        })?,
    )?;
    let s = st.clone();
    mt.set(
        "__newindex",
        lua.create_function(move |_, (_t, k, v): (Value, String, Value)| {
            let sounds = &mut s.borrow_mut().sounds;
            match k.as_str() {
                "volume" => {
                    sounds.volume = zero_to_one(&v)?;
                    sounds.player.set_volume(sounds.volume);
                }
                "music_volume" => {
                    sounds.music = zero_to_one(&v)?;
                    sounds.player.set_music(sounds.music);
                }
                _ => return err(format!("shell.sounds.{k} can't be set (volume and music_volume can)")),
            }
            Ok(())
        })?,
    )?;
    sounds.set_metatable(Some(mt))?;
    Ok(sounds)
}
