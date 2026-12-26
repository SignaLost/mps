//! shell.media: what's in a media file, and pictures from it, without playing it (src/media).

use crate::host::{api::St, api::files, State};
use crate::media::{self, At, Picture, View, What};
use mlua::{Function, Lua, MultiValue, Table, UserData, UserDataMethods, Value, Variadic};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// a frame's longest side, unless said otherwise
const FRAME_MAX: u32 = 320;
/// what's playing, as mpv last told it: asking takes up to a frame of the video while it's seeking,
/// and a preview is wanted at every move of the pointer
static PLAYING: Mutex<Option<String>> = Mutex::new(None);
pub const OBSERVE_PATH: u64 = u64::MAX - 2;

/// takes a change of mpv's `path`; false: it's another property
pub fn changed(id: u64, value: &crate::mpv::PVal) -> bool {
    if id == OBSERVE_PATH {
        *PLAYING.lock().unwrap() = if let crate::mpv::PVal::Str(p) = value { Some(p.clone()) } else { None };
    }
    id == OBSERVE_PATH
}

/// a cover's: as it is
const COVER_MAX: u32 = 8192;

fn err<T>(m: impl Into<String>) -> mlua::Result<T> {
    Err(mlua::Error::runtime(m.into()))
}

/// where a name mpv or a plugin gives leads to; None: an address
fn local(name: &str, from: &Path) -> Option<PathBuf> {
    if name.contains("://") { crate::window::drops::file(name).map(PathBuf::from) } else { Some(from.join(name)) }
}

/// a media file a plugin wants to read. What's playing is free: mpv says as much about it, and
/// its picture is on screen
fn may_read(s: &mut State, plugin: usize, given: &[u8], what: &str) -> Result<PathBuf, String> {
    let text = String::from_utf8_lossy(given).into_owned();
    let told = PLAYING.lock().unwrap().clone();
    // (another one than that: it may have changed this moment)
    let playing = if told.as_deref() == Some(&text) { told } else { s.mpv.property("path") }.filter(|p| !p.is_empty());
    let its_file = playing.as_ref().and_then(|p| {
        // (mpv's working-directory: it's in this process)
        let from = std::env::current_dir().unwrap_or_default();
        local(p, &from).and_then(|f| files::real(&f).ok())
    });
    if playing.as_deref() == Some(&text) {
        return its_file.ok_or_else(|| format!("{text}: only files on this computer can be read"));
    }
    let given = match text.contains("://") {
        true => local(&text, Path::new("/")).ok_or_else(|| format!("{text}: only files on this computer can be read"))?.into_os_string().into_vec(),
        false => given.to_vec(),
    };
    if let Some(f) = its_file.filter(|f| files::full(s, plugin, &given).and_then(|p| files::real(&p)).ok().as_ref() == Some(f)) {
        return Ok(f);
    }
    files::may_read(s, plugin, &given, what)
}

/// the picture with its path checked, ready to be read
fn checked(s: &mut State, plugin: usize, p: &Picture) -> Result<Picture, String> {
    let path = may_read(s, plugin, p.path.as_os_str().as_bytes(), "show a picture from")?;
    Ok(Picture { path, ..p.clone() })
}

/// reads the picture for an element; `send` gets it
pub fn fetch(s: &mut State, plugin: usize, p: &Picture, who: media::For, send: impl FnOnce(Result<Arc<crate::ui::Pixels>, String>) + Send + 'static) {
    match checked(s, plugin, p) {
        Ok(p) => s.pictures.want(who, p, Box::new(send)),
        Err(e) => send(Err(e)),
    }
}

/// what shell.media.frame and shell.media.cover give
#[derive(Clone)]
pub struct Handle {
    pub picture: Picture,
    plugin: usize,
    st: St,
}

impl Handle {
    pub fn new(picture: Picture, plugin: usize, st: &St) -> Handle {
        Handle { picture, plugin, st: st.clone() }
    }
}

impl UserData for Handle {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        // picture:save(path, function?)
        m.add_method("save", |lua, this, (to, then): (mlua::LuaString, Option<Function>)| {
            let job = (|| {
                let s = &mut *this.st.borrow_mut();
                let p = checked(s, this.plugin, &this.picture)?;
                let to = files::may_write(s, this.plugin, &to.as_bytes(), false, "save a picture to")?;
                Ok(move || {
                    let bytes = p.encoded(&to)?;
                    files::write_atomic(&to, &bytes).map_err(|e| format!("{}: {e}", to.display()))?;
                    Ok(files::Done::Yes)
                })
            })();
            files::run(lua, &this.st, this.plugin, then, false, job)
        });
    }
}

/// what shell.media.frame and shell.media.cover can be told: { max = 320, keep = true }, and for a frame exact, crop,
/// aspect and rotate
#[derive(Default)]
struct Options {
    max: u32,
    keep: bool,
    exact: bool,
    view: View,
}

fn options(name: &str, t: Option<Table>, max: u32, frame: bool) -> mlua::Result<Options> {
    let mut o = Options { max, ..Options::default() };
    for pair in t.iter().flat_map(|t| t.pairs::<String, Value>()) {
        let (k, v) = pair?;
        let n = match v {
            Value::Integer(n) => n as f64,
            Value::Number(n) => n,
            _ => f64::NAN,
        };
        match (k.as_str(), v) {
            ("max", _) if n >= 1.0 => o.max = n.min(COVER_MAX as f64) as u32,
            ("keep", Value::Boolean(b)) => o.keep = b,
            ("exact", Value::Boolean(b)) if frame => o.exact = b,
            ("crop", Value::Table(t)) if frame => {
                let whole = |i: usize| t.raw_get::<f64>(i).ok().filter(|n| n.abs() <= 65536.0).map(|n| n.round() as i32);
                o.view.crop = match (whole(1), whole(2), whole(3), whole(4)) {
                    (Some(x), Some(y), Some(w), Some(h)) if w > 0 && h > 0 => Some([x, y, w, h]),
                    _ => return err(format!("media.{name}: crop is {{ x, y, width, height }}, in the video's pixels")),
                };
            }
            ("aspect", _) if frame && (0.01..=100.0).contains(&n) => o.view.aspect = Some(n),
            ("rotate", _) if frame && n % 90.0 == 0.0 => o.view.rotate = Some(n.rem_euclid(360.0) as u16),
            _ => {
                let more = if frame { ", exact = true, crop = { x, y, width, height }, aspect = 16 / 9, rotate = 90 (or 0, 180, 270)" } else { "" };
                return err(format!("media.{name}'s options are {{ max = the longest side, keep = true{more} }}"));
            }
        }
    }
    Ok(o)
}

fn when(v: &Value) -> Option<At> {
    let fine = |n: f64| n.is_finite().then_some(n.max(0.0));
    match v {
        Value::Integer(n) => Some(At::Seconds(n.max(&0).to_owned() as f64)),
        Value::Number(n) => fine(*n).map(At::Seconds),
        Value::String(s) => fine(s.to_str().ok()?.strip_suffix('%')?.trim().parse().ok()?).map(|p| At::Percent(p.min(100.0))),
        _ => None,
    }
}

pub fn table_of(lua: &Lua, i: &media::Info) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.raw_set("format", i.format.as_str())?;
    t.raw_set("duration", i.duration)?;
    t.raw_set("title", i.tags.get("title").map(String::as_str))?;
    t.raw_set("tags", lua.create_table_from(i.tags.iter().map(|(k, v)| (k.as_str(), v.as_str())))?)?;
    t.raw_set("cover", i.cover)?;
    let tracks = lua.create_table()?;
    for x in &i.tracks {
        let k = lua.create_table()?;
        k.raw_set("type", x.kind)?;
        k.raw_set("id", x.id)?;
        k.raw_set("codec", x.codec.as_str())?;
        k.raw_set("title", x.tags.get("title").map(String::as_str))?;
        k.raw_set("lang", x.tags.get("language").map(String::as_str))?;
        k.raw_set("default", x.default)?;
        k.raw_set("forced", x.forced)?;
        k.raw_set("cover", x.cover)?;
        k.raw_set("width", x.size.map(|s| s.0))?;
        k.raw_set("height", x.size.map(|s| s.1))?;
        k.raw_set("fps", x.fps)?;
        k.raw_set("channels", x.channels)?;
        k.raw_set("samplerate", x.samplerate)?;
        tracks.raw_push(k)?;
    }
    t.raw_set("tracks", tracks)?;
    let chapters = lua.create_table()?;
    for (time, title) in &i.chapters {
        let c = lua.create_table()?;
        c.raw_set("time", *time)?;
        c.raw_set("title", title.as_deref())?;
        chapters.raw_push(c)?;
    }
    t.raw_set("chapters", chapters)?;
    Ok(t)
}

/// up to N times in seconds, each of which can be left out, and a function after them
fn seconds<const N: usize>(args: Variadic<Value>) -> Option<([Option<f64>; N], Option<Function>)> {
    let (mut at, mut then) = ([None; N], None);
    for (i, v) in args.into_iter().enumerate() {
        match v {
            Value::Nil => {}
            _ if then.is_some() => return None,
            Value::Function(f) => then = Some(f),
            Value::Integer(n) => *at.get_mut(i)? = Some(n as f64),
            Value::Number(n) if !n.is_nan() => *at.get_mut(i)? = Some(n),
            _ => return None,
        }
    }
    Some((at, then))
}

pub fn install(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    let m = lua.create_table()?;
    // shell.media.info(path, function?)
    let s = st.clone();
    m.set(
        "info",
        lua.create_function(move |lua, (path, then): (mlua::LuaString, Option<Function>)| -> mlua::Result<MultiValue> {
            let job = may_read(&mut s.borrow_mut(), plugin, &path.as_bytes(), "look into the media file").map(|p| move || media::info(&p).map(|i| files::Done::Media(Box::new(i))));
            files::run(lua, &s, plugin, then, true, job)
        })?,
    )?;
    // shell.media.frame_times(path, from?, to?, function?): when each frame is shown; keyframes: only those
    for (name, keyframes) in [("frame_times", false), ("keyframes", true)] {
        let s = st.clone();
        m.set(
            name,
            lua.create_function(move |lua, (path, args): (mlua::LuaString, Variadic<Value>)| -> mlua::Result<MultiValue> {
                let Some(([from, to], then)) = seconds(args) else { return err(format!("media.{name} takes (path, from?, to?, function?): seconds")) };
                let job = may_read(&mut s.borrow_mut(), plugin, &path.as_bytes(), "look into the media file")
                    .map(|p| move || media::times(&p, from.unwrap_or(0.0).max(0.0), to.unwrap_or(f64::INFINITY), keyframes).map(files::Done::Times));
                files::run(lua, &s, plugin, then, true, job)
            })?,
        )?;
    }
    // shell.media.frame_rate(path, seconds?, function?): how many frames a second there really are, about there
    let s = st.clone();
    m.set(
        "frame_rate",
        lua.create_function(move |lua, (path, args): (mlua::LuaString, Variadic<Value>)| -> mlua::Result<MultiValue> {
            let Some(([at], then)) = seconds(args) else { return err("media.frame_rate takes (path, seconds?, function?)") };
            let job = may_read(&mut s.borrow_mut(), plugin, &path.as_bytes(), "look into the media file")
                .map(|p| move || media::frame_rate(&p, at.unwrap_or(0.0).max(0.0)).map(files::Done::Number));
            files::run(lua, &s, plugin, then, true, job)
        })?,
    )?;
    // shell.media.frame(path, seconds or "27%", { max = 320, exact = false, crop, aspect, rotate }?)
    let s = st.clone();
    m.set(
        "frame",
        lua.create_function(move |_, (path, at, o): (mlua::LuaString, Value, Option<Table>)| {
            let Some(at) = when(&at) else { return err("media.frame takes (path, seconds or \"27%\", options?)") };
            let o = options("frame", o, FRAME_MAX, true)?;
            let path = std::ffi::OsStr::from_bytes(&path.as_bytes()).into();
            Ok(Handle::new(Picture { path, what: What::Frame { at, exact: o.exact }, view: o.view, max: o.max, keep: o.keep }, plugin, &s))
        })?,
    )?;
    // shell.media.cover(path, { max = ... }?)
    let s = st.clone();
    m.set(
        "cover",
        lua.create_function(move |_, (path, o): (mlua::LuaString, Option<Table>)| {
            let o = options("cover", o, COVER_MAX, false)?;
            let path = std::ffi::OsStr::from_bytes(&path.as_bytes()).into();
            Ok(Handle::new(Picture { path, what: What::Cover, view: o.view, max: o.max, keep: o.keep }, plugin, &s))
        })?,
    )?;
    Ok(m)
}
