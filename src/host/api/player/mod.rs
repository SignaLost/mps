//! `player`: what plugins may do in mpv (what's free, what asks), its calls, names and chapters, the playlist; mpv's GLSL
//! shaders, and mpv's values as Luau's.

pub mod convert;
pub mod shaders;

use crate::host::api::St;
use crate::host::trust::loads;
use crate::host::trust::permission::Kind;
use crate::host::trust::scope::Want;
use crate::host::State;
use crate::mpv::PVal;
use mlua::{Lua, Table, Value};
use std::cell::RefCell;
use std::rc::Rc;

/// player.command and player.command_async: raw mpv commands are always unsafe
pub(super) fn may_run_raw(st: &Rc<RefCell<State>>, plugin: usize, cmd: &PVal) -> Result<(), String> {
    let name = match cmd {
        PVal::List(l) => match l.first() {
            Some(PVal::Str(n)) => n.clone(),
            _ => String::new(),
        },
        PVal::Map(m) => match m.iter().find(|(k, _)| k == "name") {
            Some((_, PVal::Str(n))) => n.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    st.borrow_mut().permit(plugin, Kind::Mpv, "run the mpv command", &name, Want::Anything)
}

/// setting a property: free when it can't do harm (see trust/guard.rs)
pub(super) fn may_set(st: &Rc<RefCell<State>>, plugin: usize, name: &str, value: &PVal) -> Result<(), String> {
    let mpv = st.borrow().mpv;
    if crate::host::trust::guard::property_name(name) == "audio-device" {
        return match value {
            PVal::Str(d) if crate::host::trust::guard::audio_device(mpv, d) => Ok(()),
            _ => Err("audio-device: give \"auto\" or the name of a device in audio-device-list".into()),
        };
    }
    match crate::host::trust::guard::property(mpv, name) {
        crate::host::trust::guard::Access::Free => Ok(()),
        // (only while the plugin holds a hook where a file is about to be opened: later, mpv may already be opening it,
        // past mps's own on_load hook, which keeps what it leads to to the plugin's rights)
        crate::host::trust::guard::Access::Open if !st.borrow().pending_hooks.values().any(|(p, done, opening)| *p == plugin && *opening && !done.get()) => {
            Err(format!("{name} can only be set in an on_load or on_load_fail hook"))
        }
        crate::host::trust::guard::Access::Open => match value {
            PVal::Str(t) => may_open(st, plugin, t, loads::Given::AsIs),
            _ => Err("needs a name to open".into()),
        },
        crate::host::trust::guard::Access::Unsafe => st.borrow_mut().permit(plugin, Kind::Mpv, "change the mpv setting", &crate::host::trust::guard::property_name(name), Want::Anything),
    }
}

/// reading a property: the clipboard's need "clipboard" (mpv reads the system's clipboard for them)
pub(super) fn may_read(st: &Rc<RefCell<State>>, plugin: usize, name: &str) -> Result<(), String> {
    if crate::host::trust::guard::clipboard(name) {
        return st.borrow_mut().permit(plugin, Kind::Clipboard, "read the clipboard through mpv's property", name, Want::Anything);
    }
    Ok(())
}

/// opening media: local files as reading them (the file that plays is free), network addresses need "network", mpv's
/// special sources "mpv"; what the user gave is free (trust/loads.rs)
pub(super) fn may_open(st: &Rc<RefCell<State>>, plugin: usize, target: &str, given: loads::Given) -> Result<(), String> {
    let playing = st.borrow().mpv.property("path");
    let mut s = st.borrow_mut();
    loads::check(&mut s, plugin, target, given, playing.as_deref())?;
    loads::opened(&mut s, plugin, target, given)
}

/// runs an mpv command mps has checked
pub(super) fn mpv_run(st: &Rc<RefCell<State>>, args: &[&str]) -> Result<(), String> {
    let mpv = st.borrow().mpv;
    let cmd = PVal::List(args.iter().map(|a| PVal::Str(a.to_string())).collect());
    let _shot = crate::subs::shot(mpv, &cmd);
    mpv.command_node(&cmd).map(|_| ())
}

/// opens files: the first as `how` says, the others right after it
pub(super) fn open_all(st: &Rc<RefCell<State>>, list: &[String], how: &str, at: Option<i64>) -> Result<(), String> {
    let mpv = st.borrow().mpv;
    let number = |name: &str| match mpv.get(name) {
        Ok(PVal::Int(n)) => n,
        _ => -1,
    };
    // where the first goes, counted from 0; none: the end
    let first = match how {
        "insert-at" | "insert-at-play" => at.map(|n| n - 1),
        "insert-next" | "insert-next-play" if list.len() > 1 => Some(number("playlist-pos")).filter(|n| *n >= 0).map(|n| n + 1),
        _ => None,
    };
    // (counted before, as a place behind the end is the end, for each of them)
    let first = first.map(|n| n.min(number("playlist-count").max(0)));
    let places: Vec<String> = (0..list.len() as i64).map(|i| first.map_or(String::new(), |n| (n + i).to_string())).collect();
    let many: Vec<Vec<&str>> = list
        .iter()
        .enumerate()
        .map(|(i, target)| {
            let play = how.ends_with("-play");
            match (first, i) {
                (Some(_), 0) if play => vec!["loadfile", target, "insert-at-play", &places[i]],
                (Some(_), _) => vec!["loadfile", target, "insert-at", &places[i]],
                (None, 0) => vec!["loadfile", target, how],
                (None, _) => vec!["loadfile", target, "append"],
            }
        })
        .collect();
    match &many[..] {
        [] => Ok(()),
        [one] => mpv_run(st, one),
        many => mpv.commands(many),
    }
}

/// (ok, err) for Lua
pub(super) fn done(lua: &Lua, r: Result<(), String>) -> mlua::Result<(bool, Value)> {
    match r {
        Ok(()) => Ok((true, Value::Nil)),
        Err(e) => Ok((false, Value::String(lua.create_string(&e)?))),
    }
}

pub(super) fn one_of(what: &str, v: &str, allowed: &[&str]) -> Result<(), String> {
    if allowed.contains(&v) {
        Ok(())
    } else {
        Err(format!("{what}: \"{v}\" is not one of {}", allowed.join(", ")))
    }
}

/// player.title and player.chapters.set{ ... }: names for what's playing, until its end. Free for
/// any plugin, as mpv only shows them: text (never a path, nothing in it is expanded; a slash
/// goes when it's put in a screenshot's name) and times
pub(super) fn install_names(lua: &Lua, player: &Table, st: &St) -> mlua::Result<()> {
    let mt = lua.create_table()?;
    let s = st.clone();
    mt.set(
        "__index",
        lua.create_function(move |lua, (_t, k): (Value, Value)| {
            if !k.as_string().is_some_and(|k| k == "title") {
                return Ok(Value::Nil);
            }
            let mpv = s.borrow().mpv;
            convert::to_lua(lua, &mpv.get("media-title").unwrap_or(PVal::Nil))
        })?,
    )?;
    let s = st.clone();
    mt.set(
        "__newindex",
        lua.create_function(move |_, (t, k, v): (Table, Value, Value)| {
            if !k.as_string().is_some_and(|k| k == "title") {
                return t.raw_set(k, v);
            }
            let title = match &v {
                Value::Nil => String::new(),
                Value::String(t) => crate::host::trust::guard::title(&t.to_string_lossy()),
                _ => return Err(mlua::Error::runtime("player.title is text, or nil for the file's own")),
            };
            let mpv = s.borrow().mpv;
            let text = |name: &str| match mpv.get(name) {
                Ok(PVal::Str(t)) => Some(t),
                _ => None,
            };
            let give = |t: &str| mpv.set("file-local-options/force-media-title", &PVal::Str(t.into())).map_err(|e| mlua::Error::runtime(format!("player.title: {e}")));
            let Some(path) = text("path") else { return Err(mlua::Error::runtime("player.title: nothing is playing")) };
            if s.borrow().titled.as_ref().is_none_or(|n| n.0 != path) {
                s.borrow_mut().titled = text("media-title").map(|t| (path, t));
            }
            give(&title)?;
            // (mpv keeps the first title it's given in the playlist, if the file has none, and
            // would go on showing that)
            if title.is_empty() {
                let listed = match mpv.get("playlist-playing-pos") {
                    Ok(PVal::Int(i)) => text(&format!("playlist/{i}/title")),
                    _ => None,
                };
                let before = s.borrow().titled.as_ref().map(|n| n.1.clone());
                if let Some(b) = before.filter(|b| listed.is_some() && listed == text("media-title") && listed.as_ref() != Some(b)) {
                    give(&b)?;
                }
            }
            Ok(())
        })?,
    )?;
    player.set_metatable(Some(mt))?;

    let chapters = lua.create_table()?;
    let s = st.clone();
    chapters.set(
        "set",
        lua.create_function(move |lua, list: Table| {
            let r = chapter_list(&list).and_then(|l| {
                let mpv = s.borrow().mpv;
                if !matches!(mpv.get("duration"), Ok(PVal::Num(_) | PVal::Int(_))) {
                    return Err("chapters: nothing is playing, or its length isn't known (wait for \"file-loaded\")".into());
                }
                mpv.set("chapter-list", &l)
            });
            done(lua, r)
        })?,
    )?;
    player.raw_set("chapters", chapters)
}

/// { { time =, title = }, ... } as mpv takes it, in the order of time
pub(super) fn chapter_list(list: &Table) -> Result<PVal, String> {
    let wrong = "chapters: a list of { time = seconds, title = text }";
    let mut all: Vec<(f64, Option<String>)> = vec![];
    for pair in list.pairs::<Value, Value>() {
        let Ok((Value::Integer(_) | Value::Number(_), Value::Table(c))) = pair else { return Err(wrong.into()) };
        let (mut time, mut title) = (None, None);
        for pair in c.pairs::<Value, Value>() {
            let (k, v) = pair.map_err(|e| e.to_string())?;
            match (k.to_string().unwrap_or_default().as_str(), &v) {
                ("time", Value::Integer(n)) => time = Some(*n as f64),
                ("time", Value::Number(n)) => time = Some(*n),
                ("title", Value::String(t)) => title = Some(crate::host::trust::guard::title(&t.to_string_lossy())),
                _ => return Err(wrong.into()),
            }
        }
        match time {
            Some(t) if t.is_finite() && t >= 0.0 => all.push((t, title)),
            _ => return Err("chapters: every one needs a time, in seconds from 0".into()),
        }
    }
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    let one = |(t, title): (f64, Option<String>)| {
        let mut m = vec![("time".to_string(), PVal::Num(t))];
        m.extend(title.map(|t| ("title".to_string(), PVal::Str(t))));
        PVal::Map(m)
    };
    Ok(PVal::List(all.into_iter().map(one).collect()))
}

/// mps's own calls for playback, each checked: player.seek, player.open, ...
pub(super) fn install_player_calls(lua: &Lua, player: &Table, plugin: usize, st: &St) -> mlua::Result<()> {
    // player.seek(seconds or percent, how?, precision?): relative unless said otherwise
    let s = st.clone();
    player.set(
        "seek",
        lua.create_function(move |lua, (to, how, precision): (f64, Option<String>, Option<String>)| {
            let how = how.unwrap_or_else(|| "relative".into());
            let r = one_of("seek", &how, &["relative", "absolute", "relative-percent", "absolute-percent"]).and_then(|_| {
                let mut flags = how.clone();
                if let Some(p) = &precision {
                    one_of("seek precision", p, &["exact", "keyframes"])?;
                    flags = format!("{flags}+{p}");
                }
                mpv_run(&s, &["seek", &to.to_string(), &flags])
            });
            done(lua, r)
        })?,
    )?;
    let s = st.clone();
    player.set(
        "frame_step",
        lua.create_function(move |lua, (n, how): (Option<i64>, Option<String>)| {
            let n = n.unwrap_or(1);
            let how = how.as_deref().unwrap_or("play");
            // (mpv plays frames forward, and seeks to go back)
            let r = match n {
                0 => Err("frame_step: how many frames: 1 for the next, -1 for the one before".to_string()),
                _ => one_of("frame_step", how, &["play", "mute", "seek"]).and_then(|_| mpv_run(&s, &["frame-step", &n.to_string(), if n > 0 { how } else { "seek" }])),
            };
            done(lua, r)
        })?,
    )?;
    let s = st.clone();
    player.set("stop", lua.create_function(move |lua, ()| done(lua, mpv_run(&s, &["stop"])))?)?;

    // player.add("volume", 5), player.cycle("pause"): under the same rules as player.set
    let s = st.clone();
    player.set(
        "add",
        lua.create_function(move |lua, (name, by): (String, f64)| {
            let r = may_set(&s, plugin, &name, &PVal::Nil).and_then(|_| mpv_run(&s, &["add", &name, &by.to_string()]));
            done(lua, r)
        })?,
    )?;
    let s = st.clone();
    player.set(
        "cycle",
        lua.create_function(move |lua, (name, dir): (String, Option<String>)| {
            let r = may_set(&s, plugin, &name, &PVal::Nil).and_then(|_| match &dir {
                Some(d) => one_of("cycle", d, &["up", "down"]).and_then(|_| mpv_run(&s, &["cycle", &name, d])),
                None => mpv_run(&s, &["cycle", &name]),
            });
            done(lua, r)
        })?,
    )?;

    // player.open(path or url, or a list of them, how?, at?): replaces what plays unless said otherwise;
    // local files are free; addresses ask for "network". A list goes in together, in its order
    let s = st.clone();
    player.set(
        "open",
        lua.create_function(move |lua, (target, how, at): (Value, Option<String>, Option<i64>)| {
            let list: Vec<String> = match target {
                Value::Table(_) => lua.unpack(target)?,
                one => vec![lua.unpack(one)?],
            };
            let how = how.unwrap_or_else(|| "replace".into());
            let r = one_of("open", &how, &["replace", "append", "append-play", "insert-next", "insert-next-play", "insert-at", "insert-at-play"])
                .and_then(|_| match (how.starts_with("insert-at"), at) {
                    (true, None | Some(..1)) => Err(format!("open: \"{how}\" needs a place in the playlist, from 1")),
                    (false, Some(_)) => Err(format!("open: \"{how}\" takes no place; \"insert-at\" does")),
                    _ => Ok(()),
                })
                .and_then(|_| list.iter().try_for_each(|t| may_open(&s, plugin, t, loads::Given::Tilde)))
                .and_then(|_| {
                    // (nothing is prefetched while it's not known whose the new entries are: trust/loads.rs)
                    loads::hold_prefetch(&mut s.borrow_mut());
                    let r = open_all(&s, &list, &how, at);
                    loads::prefetch(&mut s.borrow_mut());
                    r
                });
            done(lua, r)
        })?,
    )?;
    // player.add_track("sub" | "audio" | "video", path or url, "select" | "auto" | "cached"):
    // selected unless said otherwise
    let s = st.clone();
    player.set(
        "add_track",
        lua.create_function(move |lua, (kind, target, how): (String, String, Option<String>)| {
            let how = how.unwrap_or_else(|| "select".into());
            let r = one_of("add_track", &kind, &["sub", "audio", "video"])
                .and_then(|_| one_of("add_track", &how, &["select", "auto", "cached"]))
                .and_then(|_| may_open(&s, plugin, &target, loads::Given::Tilde))
                .and_then(|_| {
                    // (mpv opens it now: what it leads to is kept to the plugin's rights)
                    let mpv = s.borrow().mpv;
                    let cmd = PVal::List([format!("{kind}-add"), target.clone(), how.clone()].into_iter().map(PVal::Str).collect());
                    loads::limited(&mut s.borrow_mut(), plugin, &target, |_| mpv.command_node(&cmd).map(|_| ()))
                });
            done(lua, r)
        })?,
    )?;
    // player.sub_seek(n), player.sub_step(n): to the next/previous subtitle line
    let s = st.clone();
    player.set("sub_seek", lua.create_function(move |lua, n: i64| done(lua, mpv_run(&s, &["sub-seek", &n.to_string()])))?)?;
    let s = st.clone();
    player.set("sub_step", lua.create_function(move |lua, n: i64| done(lua, mpv_run(&s, &["sub-step", &n.to_string()])))?)?;

    // player.screenshot("video" | "subs" | "window"), "subs" unless said otherwise: into the user's screenshot folder; with
    // a path: to that file, which asks for "write_files"
    let s = st.clone();
    player.set(
        "screenshot",
        lua.create_function(move |lua, (what, path): (Option<String>, Option<String>)| {
            let what = what.unwrap_or_else(|| "subs".into());
            let r = one_of("screenshot", &what, &["video", "subs", "window"]).and_then(|_| {
                let what = if what == "subs" { "subtitles" } else { &what };
                match &path {
                    None => mpv_run(&s, &["screenshot", what]),
                    Some(p) => {
                        let p = crate::host::api::files::may_write(&mut s.borrow_mut(), plugin, p.as_bytes(), false, "save a screenshot to")?;
                        // (as shell.fs.write does; mpv doesn't)
                        if let Some(folder) = p.parent() {
                            crate::host::trust::held::make_folders(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
                        }
                        mpv_run(&s, &["screenshot-to-file", &p.to_string_lossy(), what])
                    }
                }
            });
            done(lua, r)
        })?,
    )?;

    // player.playlist: positions count from 1, like Lua
    let pl = lua.create_table()?;
    let s = st.clone();
    pl.set("next", lua.create_function(move |lua, ()| done(lua, mpv_run(&s, &["playlist-next"])))?)?;
    let s = st.clone();
    pl.set("prev", lua.create_function(move |lua, ()| done(lua, mpv_run(&s, &["playlist-prev"])))?)?;
    let s = st.clone();
    pl.set("play", lua.create_function(move |lua, i: i64| done(lua, mpv_run(&s, &["playlist-play-index", &(i - 1).to_string()])))?)?;
    let s = st.clone();
    pl.set("remove", lua.create_function(move |lua, i: i64| done(lua, mpv_run(&s, &["playlist-remove", &(i - 1).to_string()])))?)?;
    let s = st.clone();
    pl.set(
        "move",
        lua.create_function(move |lua, (from, to): (i64, i64)| done(lua, mpv_run(&s, &["playlist-move", &(from - 1).to_string(), &(to - 1).to_string()])))?,
    )?;
    let s = st.clone();
    pl.set("clear", lua.create_function(move |lua, ()| done(lua, mpv_run(&s, &["playlist-clear"])))?)?;
    let s = st.clone();
    pl.set("shuffle", lua.create_function(move |lua, ()| done(lua, mpv_run(&s, &["playlist-shuffle"])))?)?;
    let s = st.clone();
    pl.set("unshuffle", lua.create_function(move |lua, ()| done(lua, mpv_run(&s, &["playlist-unshuffle"])))?)?;
    player.set("playlist", pl)?;

    // player.shaders: mpv's GLSL shaders from the plugin's folders (see player/shaders.rs)
    let sh = lua.create_table()?;
    let s = st.clone();
    sh.set(
        "set",
        lua.create_function(move |lua, list: Table| {
            let r = (|| -> Result<(), String> {
                let mut entries = vec![];
                for (i, e) in list.sequence_values::<Value>().enumerate() {
                    let e = e.map_err(|e| e.to_string())?;
                    let Value::Table(t) = e else { return Err(format!("shaders.set: entry {} is {{ source = \"file.glsl\", params = {{ ... }} }}", i + 1)) };
                    let mut source = None;
                    let mut params = std::collections::BTreeMap::new();
                    for pair in t.pairs::<String, Value>() {
                        let (k, v) = pair.map_err(|e| e.to_string())?;
                        match (k.as_str(), &v) {
                            ("source", Value::String(x)) => source = Some(x.to_str().map_err(|e| e.to_string())?.to_string()),
                            ("params", Value::Table(p)) => {
                                for pp in p.pairs::<String, Value>() {
                                    let (pk, pv) = pp.map_err(|e| e.to_string())?;
                                    params.insert(pk, crate::host::api::player::shaders::param_text(&pv)?);
                                }
                            }
                            ("source", _) => return Err(format!("shaders.set: entry {}: source is a file", i + 1)),
                            ("params", _) => return Err(format!("shaders.set: entry {}: params is a table of the shader's //!PARAM values, by name", i + 1)),
                            (k, _) => return Err(format!("shaders.set: entry {}: unknown key \"{k}\" (it has source and params)", i + 1)),
                        }
                    }
                    let source = source.ok_or_else(|| format!("shaders.set: entry {} has no source", i + 1))?;
                    entries.push((source, params));
                }
                let mut st = s.borrow_mut();
                let name = st.plugins[plugin].name.clone();
                let mut loaded = vec![];
                let mut failed = None;
                for (source, params) in entries {
                    let r = crate::host::api::files::may_read(&mut st, plugin, source.as_bytes(), "read the shader")
                        .and_then(|path| st.video_shaders.prepare(plugin, &name, &source, &path, params));
                    match r {
                        Ok(l) => loaded.push(l),
                        Err(e) => {
                            failed = Some(e);
                            break;
                        }
                    }
                }
                if let Some(e) = failed {
                    // (copies made for this call and used by no one)
                    let kept: Vec<_> = st.video_shaders.by_plugin.values().flatten().map(|l| l.copy.clone()).collect();
                    for l in loaded {
                        if !kept.contains(&l.copy) {
                            let _ = std::fs::remove_file(&l.copy);
                        }
                    }
                    return Err(e);
                }
                st.video_shaders.replace(plugin, loaded);
                let mpv = st.mpv;
                st.video_shaders.apply(mpv)
            })();
            done(lua, r)
        })?,
    )?;
    let s = st.clone();
    sh.set(
        "get",
        lua.create_function(move |lua, ()| {
            let st = s.borrow();
            let t = lua.create_table()?;
            for (i, l) in st.video_shaders.by_plugin.get(&plugin).into_iter().flatten().enumerate() {
                let e = lua.create_table()?;
                e.set("source", l.source.as_str())?;
                let p = lua.create_table()?;
                for (k, v) in &l.params {
                    p.set(k.as_str(), v.as_str())?;
                }
                e.set("params", p)?;
                t.raw_set(i + 1, e)?;
            }
            Ok(t)
        })?,
    )?;
    // player.shaders.params("shaders/sharpen.glsl", { STRENGTH = 0.8 }): changes some of
    // one shader's parameters (false removes one, back to the shader's own default)
    let s = st.clone();
    sh.set(
        "params",
        lua.create_function(move |lua, (source, values): (String, Table)| {
            let r = (|| -> Result<(), String> {
                let mut st = s.borrow_mut();
                let mut changes = vec![];
                for pp in values.pairs::<String, Value>() {
                    let (k, v) = pp.map_err(|e| e.to_string())?;
                    changes.push((k.clone(), if matches!(v, Value::Boolean(false)) { None } else { Some(crate::host::api::player::shaders::param_text(&v)?) }));
                }
                let list = st.video_shaders.by_plugin.get_mut(&plugin).ok_or("shaders.params: this plugin has no shaders")?;
                let l = list.iter_mut().find(|l| l.source == source).ok_or_else(|| format!("shaders.params: this plugin has no shader \"{source}\""))?;
                for (k, v) in changes {
                    match v {
                        Some(v) => l.params.insert(k, v),
                        None => l.params.remove(&k),
                    };
                }
                let mpv = st.mpv;
                st.video_shaders.apply(mpv)
            })();
            done(lua, r)
        })?,
    )?;
    player.set("shaders", sh)?;
    Ok(())
}
