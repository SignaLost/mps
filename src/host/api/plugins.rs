//! `shell.plugins`: what's in the plugins folder, and turning plugins on and off. A plugin is off
//! when its folder's name starts with a dot (a hidden folder); turning it on takes the dot away.
//! Any plugin may do either: it's mps that renames the folder, and nothing else is touched. The
//! change is made at once; the plugin, and those that depend on it, start or stop once the
//! plugin that asked is done (`Host::refresh` in host/plugins/loading.rs).

use crate::host::api::St;
use crate::host::plugins::manifest::Manifest;
use crate::host::plugins::version::{Range, Version};
use crate::host::{log, Msg, State};
use mlua::{Lua, LuaSerdeExt, Table};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// a folder in the plugins folder that has a plugin.toml
pub(crate) struct Folder {
    /// as it's called on disk (with its dot, when it's off)
    pub folder: String,
    pub path: PathBuf,
    pub off: bool,
    pub manifest: Result<Manifest, String>,
}

impl Folder {
    /// the plugin's name: the manifest's, else the folder's without the dot
    pub fn name(&self) -> String {
        self.manifest.as_ref().ok().and_then(|m| m.name.clone()).unwrap_or_else(|| self.folder.trim_start_matches('.').to_string())
    }
}

/// the plugins in `dir`, by folder name
pub(crate) fn folders(dir: &Path) -> Vec<Folder> {
    let mut out = vec![];
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let path = e.path();
        let mf = path.join("plugin.toml");
        if !mf.is_file() {
            continue;
        }
        let folder = e.file_name().to_string_lossy().into_owned();
        let manifest = std::fs::read_to_string(&mf)
            .map_err(|e| e.to_string())
            .and_then(|s| toml::from_str::<Manifest>(&s).map_err(|e| format!("plugin.toml can't be read: {}", e.to_string().trim_end())));
        out.push(Folder { off: folder.starts_with('.'), folder, path, manifest });
    }
    out.sort_by(|a, b| a.folder.trim_start_matches('.').cmp(b.folder.trim_start_matches('.')).then(a.off.cmp(&b.off)));
    out
}

/// why an installed plugin that's on isn't running
#[derive(Clone, PartialEq)]
pub(crate) struct Note {
    pub name: String,
    /// "not_loaded" (what it needs isn't there) or "error" (its code failed)
    pub state: &'static str,
    pub why: String,
}

// ---------------------------------------------------------------- errors, counted by plugin

static ERRORS: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);

pub(crate) fn count_error(plugin: &str) {
    if let Ok(mut e) = ERRORS.lock() {
        *e.get_or_insert_with(HashMap::new).entry(plugin.to_string()).or_default() += 1;
    }
}
pub(crate) fn errors(plugin: &str) -> u32 {
    ERRORS.lock().ok().and_then(|e| e.as_ref().and_then(|e| e.get(plugin).copied())).unwrap_or(0)
}
/// (counted again from now: it starts anew)
pub(crate) fn clear_errors(plugin: &str) {
    if let Ok(mut e) = ERRORS.lock() {
        if let Some(e) = e.as_mut() {
            e.remove(plugin);
        }
    }
}

// ---------------------------------------------------------------- what it needs

/// the plugins a manifest requires that aren't running (or not in a version it takes), and why
/// that keeps it from being turned on; empty if nothing does
fn needs(s: &State, m: &Result<Manifest, String>) -> (Vec<String>, Option<String>) {
    let m = match m {
        Ok(m) => m,
        Err(e) => return (vec![], Some(e.clone())),
    };
    let mut out = vec![];
    let mut why = vec![];
    for (d, v) in &m.dependencies {
        let range = match v {
            toml::Value::String(r) if d == "mps" => {
                let mps = Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
                if Range::parse(r).is_ok_and(|r| !r.contains(&mps)) {
                    why.push(format!("mps {r} (this is {mps})"));
                }
                continue;
            }
            toml::Value::Table(t) if t.get("required").and_then(|r| r.as_bool()) == Some(true) => t.get("version").and_then(|v| v.as_str()).unwrap_or_default(),
            _ => continue,
        };
        let running = s.plugins.iter().find(|p| p.alive && &p.name == d);
        match running {
            None => why.push(format!("\"{d}\", which isn't running")),
            Some(p) if Range::parse(range).is_ok_and(|r| !r.contains(&p.version)) => why.push(format!("\"{d}\" {range}, and {} is running", p.version)),
            Some(_) => continue,
        }
        if d != "mps" {
            out.push(d.clone());
        }
    }
    let why = (!why.is_empty()).then(|| format!("it needs {}", why.join(" and ")));
    (out, why)
}

/// what `plugin` runs on: itself, and what it requires, all the way down. It can't turn these off:
/// that would stop it, and what it would be turned on again with
fn under(s: &State, plugin: usize) -> Vec<String> {
    let all = folders(&s.paths.config.join("plugins"));
    let mut out = vec![s.plugins[plugin].name.clone()];
    let mut i = 0;
    while let Some(name) = out.get(i).cloned() {
        i += 1;
        let Some(Ok(m)) = all.iter().find(|f| !f.off && f.name() == name).map(|f| &f.manifest) else { continue };
        for (d, v) in &m.dependencies {
            let required = matches!(v, toml::Value::Table(t) if t.get("required").and_then(|r| r.as_bool()) == Some(true));
            if required && !out.contains(d) {
                out.push(d.clone());
            }
        }
    }
    out
}

// ---------------------------------------------------------------- the list

const PICTURES: [&str; 6] = ["png", "svg", "webp", "jpg", "jpeg", "avif"];

/// a manifest's icon: an icon's name, or the picture's full path (which any plugin may then read)
fn icon(s: &mut State, f: &Folder, given: &str) -> Option<String> {
    let ext = Path::new(given).extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase());
    if !ext.is_some_and(|e| PICTURES.contains(&e.as_str())) {
        return Some(given.to_string());
    }
    // (only in its own folder)
    let path = std::fs::canonicalize(f.path.join(given)).ok()?;
    if !path.starts_with(std::fs::canonicalize(&f.path).ok()?) || !path.is_file() {
        return None;
    }
    s.icons.insert(path.clone());
    Some(path.to_string_lossy().into_owned())
}

fn list(lua: &Lua, s: &mut State, plugin: usize) -> mlua::Result<Table> {
    let out = lua.create_table()?;
    let keep = under(s, plugin);
    for f in folders(&s.paths.config.join("plugins")) {
        let t = lua.create_table()?;
        let name = f.name();
        t.set("name", name.as_str())?;
        t.set("folder", f.folder.as_str())?;
        let real = std::fs::canonicalize(&f.path).ok();
        let running = s.plugins.iter().any(|p| p.alive && std::fs::canonicalize(&p.dir).ok() == real);
        let (missing, blocked) = needs(s, &f.manifest);
        let (state, why) = if running {
            ("loaded", None)
        } else if f.off {
            ("disabled", blocked.clone())
        } else if let Err(e) = &f.manifest {
            ("not_loaded", Some(e.clone()))
        } else {
            match s.notes.get(&f.path) {
                Some(n) => (n.state, Some(n.why.clone())),
                None => ("not_loaded", None),
            }
        };
        t.set("state", state)?;
        t.set("why", why)?;
        t.set("errors", errors(&name))?;
        // (what it requires isn't all running: turning it on is refused)
        t.set("needs", missing)?;
        t.set("can_enable", f.off && blocked.is_none())?;
        // (what the asker runs on stays on)
        t.set("can_disable", !f.off && !keep.contains(&name))?;
        if let Ok(m) = &f.manifest {
            t.set("version", m.version.as_deref())?;
            t.set("author", m.author.as_deref())?;
            t.set("description", m.description.as_deref())?;
            let [repository, issues] = m.pages().unwrap_or_default();
            t.set("repository", repository)?;
            t.set("issues", issues)?;
            if let Some(i) = m.icon.as_deref() {
                t.set("icon", icon(s, &f, i))?;
            }
            let deps = lua.create_table()?;
            for (d, v) in &m.dependencies {
                let e = lua.create_table()?;
                e.set("name", d.as_str())?;
                match v {
                    toml::Value::String(r) => {
                        e.set("version", r.as_str())?;
                        e.set("required", true)?;
                    }
                    toml::Value::Table(x) => {
                        e.set("version", x.get("version").and_then(|v| v.as_str()))?;
                        e.set("required", x.get("required").and_then(|v| v.as_bool()))?;
                        e.set("order", x.get("order").and_then(|v| v.as_str()))?;
                    }
                    _ => {}
                }
                deps.push(e)?;
            }
            t.set("dependencies", deps)?;
            t.set("exports", lua.to_value(&m.exports.names())?)?;
            let may = lua.create_table()?;
            for (kind, sites) in m.declared().unwrap_or_default().iter() {
                match sites {
                    Some(l) => may.set(kind.key(), lua.create_sequence_from(l.iter().map(String::as_str))?)?,
                    None => may.set(kind.key(), true)?,
                }
            }
            t.set("permissions", may)?;
        }
        out.push(t)?;
    }
    Ok(out)
}

// ---------------------------------------------------------------- turning them on and off

/// the folder a name means: a folder's own name (with or without its dot), else the plugin's
fn find(s: &State, given: &str, what: &str) -> Result<Vec<Folder>, String> {
    let all = folders(&s.paths.config.join("plugins"));
    let by_folder: Vec<usize> = (0..all.len()).filter(|&i| all[i].folder == given || all[i].folder.trim_start_matches('.') == given).collect();
    let picked: Vec<usize> = if by_folder.is_empty() { (0..all.len()).filter(|&i| all[i].name() == given).collect() } else { by_folder };
    if picked.is_empty() {
        return Err(format!("{what}: there's no plugin \"{given}\" in {}", s.paths.config.join("plugins").display()));
    }
    let mut all = all;
    let mut out = vec![];
    for i in picked.into_iter().rev() {
        out.push(all.swap_remove(i));
    }
    Ok(out)
}

fn queue(s: &mut State, name: String) {
    if s.plugin_queue.is_empty() {
        let _ = s.to_host.send(Msg::Plugins);
    }
    if !s.plugin_queue.contains(&name) {
        s.plugin_queue.push(name);
    }
}

/// turns a plugin on or off: renames its folder, and has it start or stop
fn switch(s: &mut State, plugin: usize, given: &str, on: bool) -> Result<(), String> {
    let what = if on { "plugins.enable" } else { "plugins.disable" };
    let found = find(s, given, what)?;
    let turn: Vec<&Folder> = found.iter().filter(|f| f.off == on).collect();
    // (already so: nothing to do)
    if turn.is_empty() {
        return Ok(());
    }
    let [f] = turn.as_slice() else {
        let names: Vec<&str> = turn.iter().map(|f| f.folder.as_str()).collect();
        return Err(format!("{what}: \"{given}\" could be any of the folders {}: give the folder's name", names.join(", ")));
    };
    let name = f.name();
    // (not what the asker runs on: a plugin doesn't turn itself off)
    if !on && under(s, plugin).contains(&name) {
        let who = &s.plugins[plugin].name;
        return Err(if *who == name { format!("{what}: \"{name}\" can't turn itself off") } else { format!("{what}: \"{who}\" can't turn off \"{name}\": it needs it to run") });
    }
    // (what it needs must be running first)
    if on {
        if let (_, Some(why)) = needs(s, &f.manifest) {
            return Err(format!("{what}: \"{name}\" can't be turned on: {why}"));
        }
    }
    let new = if on { f.folder.trim_start_matches('.').to_string() } else { format!(".{}", f.folder) };
    let to = f.path.with_file_name(&new);
    if on {
        // (one plugin of a name at a time)
        if let Some(other) = folders(&s.paths.config.join("plugins")).iter().find(|o| !o.off && o.name() == name) {
            return Err(format!("{what}: another \"{name}\" is on (the folder {}); turn that one off first", other.folder));
        }
    }
    if to.symlink_metadata().is_ok() {
        return Err(format!("{what}: {} is in the way", to.display()));
    }
    std::fs::rename(&f.path, &to).map_err(|e| format!("{what}: {} couldn't be renamed: {e}", f.path.display()))?;
    log(&s.plugins[plugin].name, "info", &format!("{} \"{name}\" ({} is now {new})", if on { "turned on" } else { "turned off" }, f.folder));
    queue(s, name);
    Ok(())
}

pub(crate) fn install(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    let s = st.clone();
    t.set("list", lua.create_function(move |lua, ()| list(lua, &mut s.borrow_mut(), plugin))?)?;
    for (fname, on) in [("enable", true), ("disable", false)] {
        let s = st.clone();
        t.set(
            fname,
            lua.create_function(move |_, name: String| switch(&mut s.borrow_mut(), plugin, &name, on).map_err(mlua::Error::runtime))?,
        )?;
    }
    // (whether version a comes after b, as the ranges in plugin.toml see it; nil if one of them is no version)
    t.set(
        "newer",
        lua.create_function(|_, (a, b): (String, String)| Ok(Version::parse(&a).ok().zip(Version::parse(&b).ok()).map(|(a, b)| a > b)))?,
    )?;
    let s = st.clone();
    t.set(
        "reload",
        lua.create_function(move |_, given: String| {
            let mut s = s.borrow_mut();
            let found = find(&s, &given, "plugins.reload").map_err(mlua::Error::runtime)?;
            let Some(f) = found.iter().find(|f| !f.off) else {
                return Err(mlua::Error::runtime(format!("plugins.reload: \"{given}\" is off (plugins.enable turns it on)")));
            };
            let name = f.name();
            queue(&mut s, name);
            Ok(())
        })?,
    )?;
    Ok(t)
}
