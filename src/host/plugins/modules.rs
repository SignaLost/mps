//! `require`: modules from the plugin's own folder, and those other plugins export
//! (`exports` in plugin.toml). An exported module runs in the plugin that asks for it, with a
//! copy of its own; only its own `require` looks in the folder it comes from.

use crate::host::api::St;
use crate::host::plugins::code;
use mlua::{Function, Lua, Table, Value};

/// the plugin called `name`, if `who` may use it: it has to be one of its dependencies (which
/// say the version it needs, and which of the two loads first)
pub fn dependency(st: &St, who: usize, name: &str) -> Result<usize, String> {
    let s = st.borrow();
    let me = &s.plugins[who];
    if me.name == name {
        return Ok(who);
    }
    if !me.deps.iter().any(|d| d == name) {
        return Err(format!("\"{name}\" isn't in the [dependencies] of \"{}\" (plugin.toml)", me.name));
    }
    s.plugins.iter().position(|p| p.name == name && p.alive).ok_or_else(|| format!("\"{name}\" isn't loaded (if it's installed, order = \"after\" in plugin.toml makes it load first)"))
}

/// whether a module's name is one, and not a way out of the folder
pub fn good_name(m: &str) -> bool {
    !m.is_empty() && !m.split('.').any(|p| p.is_empty() || p.contains(['/', '\\', ':', '\0']))
}

pub fn file(dir: &std::path::Path, module: &str) -> Option<std::path::PathBuf> {
    let rel = module.replace('.', "/");
    [dir.join(format!("{rel}.lua")), dir.join(&rel).join("init.lua")].into_iter().find(|f| f.is_file())
}

/// `require` for the code of plugin `who`, running in plugin `plugin`'s state
pub fn require(lua: &Lua, st: &St, plugin: usize, who: usize) -> mlua::Result<Function> {
    let st = st.clone();
    lua.create_function(move |lua, given: String| {
        let err = |m: String| mlua::Error::runtime(format!("require: {m}"));
        // ("plugin:name" is by the name it exports, which a plugin may also use for its own; else a path)
        let (from, asked, exported) = match given.split_once(':') {
            Some((p, m)) => (dependency(&st, who, p).map_err(err)?, m, true),
            None => (who, given.as_str(), false),
        };
        if !good_name(asked) {
            return Err(err(format!("bad module name \"{given}\"")));
        }
        let (name, dir, module) = {
            let s = st.borrow();
            let p = &s.plugins[from];
            let module = match p.exports.path(asked) {
                Some(path) if exported => path.to_string(),
                _ if from == who => asked.to_string(),
                _ => {
                    let names = p.exports.names();
                    let has = if names.is_empty() { "nothing".to_string() } else { names.join(", ") };
                    return Err(err(format!("\"{}\" doesn't export \"{asked}\" (it exports {has})", p.name)));
                }
            };
            (p.name.clone(), p.dir.clone(), module)
        };
        let module = module.as_str();
        let cache: Table = lua.named_registry_value("mps.modules")?;
        let key = format!("{name}:{module}");
        match cache.get(key.as_str())? {
            Value::Nil => {}
            Value::LightUserData(_) => return Err(err(format!("\"{given}\" needs itself to load (modules go round in a circle)"))),
            v => return Ok(v),
        }
        let Some(file) = file(&dir, module) else {
            return Err(err(format!("no {}.lua in the folder of \"{name}\"", module.replace('.', "/"))));
        };
        // (named by its file, folder/init.lua included, so errors point at it)
        let shown = file.strip_prefix(&dir).map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|_| format!("{}.lua", module.replace('.', "/")));
        let mut chunk = code::load(lua, st.borrow().ahead.as_ref(), &file, format!("@{name}/{shown}")).map_err(|e| err(e.to_string()))?;
        if from != plugin {
            // (the globals are those of the plugin it runs in, apart from this)
            let env = lua.create_table()?;
            env.raw_set("require", require(lua, &st, plugin, from)?)?;
            let mt = lua.create_table()?;
            mt.raw_set("__index", lua.globals())?;
            env.set_metatable(Some(mt))?;
            chunk = chunk.set_environment(env);
        }
        cache.set(key.as_str(), Value::LightUserData(mlua::LightUserData(std::ptr::null_mut())))?;
        // (as in Lua: its name; and its folder, for the files it brings)
        let v = chunk.call::<Value>((module, dir.to_string_lossy().as_ref()));
        let v = v.map(|v| if v.is_nil() { Value::Boolean(true) } else { v });
        cache.set(key.as_str(), v.as_ref().cloned().unwrap_or(Value::Nil))?;
        v
    })
}
