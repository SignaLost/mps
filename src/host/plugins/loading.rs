//! Finding plugins, loading and stopping them, and doing it again when they're turned on or off.

use crate::host::plugins::manifest::check_manifest;
use crate::host::plugins::order::{load_order, Found, Order};
use crate::host::plugins::version::Version;
use crate::host::state::{log, PluginInfo, State, Topic};
use crate::host::{api, plugins, Host};
use mlua::{Function, Lua};

impl Host {
    /// the plugins that are on and whose manifest is fine, sorted by name, and the names of those that are off.
    /// What's wrong with the others is noted (and logged, when it's news)
    pub(in crate::host) fn scan(&mut self) -> (Vec<Found>, std::collections::HashSet<String>) {
        let dir = self.st.borrow().paths.config.join("plugins");
        let mps = Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
        let mut found: Vec<Found> = Vec::new();
        let mut off = std::collections::HashSet::new();
        for f in api::plugins::folders(&dir) {
            let name = f.name();
            if f.off {
                off.insert(name);
                continue;
            }
            let checked = f.manifest.as_ref().map_err(|e| e.clone()).and_then(|m| {
                let (version, deps) = check_manifest(&name, m, &mps)?;
                for (e, path) in m.exports.iter() {
                    if !plugins::modules::good_name(e) {
                        return Err(format!("plugin.toml exports \"{e}\", which isn't a module's name"));
                    }
                    if !plugins::modules::good_name(path) || plugins::modules::file(&f.path, path).is_none() {
                        return Err(format!("plugin.toml exports \"{e}\", but there's no {}.lua in its folder", path.replace('.', "/")));
                    }
                }
                Ok((version, deps, m.exports.clone(), m.declared()?))
            });
            match checked {
                Ok((version, deps, exports, declared)) => found.push(Found { name, dir: f.path, version, deps, exports, declared }),
                Err(why) => self.note(&f.path, &name, "not_loaded", why),
            }
        }
        found.sort_by(|a, b| a.name.cmp(&b.name));
        (found, off)
    }

    /// why a plugin isn't running (logged when that's news, in full; noted in a line). Only what its
    /// code did counts as its error: what it needs being missing is a warning
    pub(in crate::host) fn note(&mut self, dir: &std::path::Path, name: &str, state: &'static str, why: String) {
        let line = why.lines().next().unwrap_or_default();
        let n = api::plugins::Note { name: name.to_string(), state, why: line.strip_prefix("runtime error: ").unwrap_or(line).to_string() };
        let mut st = self.st.borrow_mut();
        if st.notes.get(dir) != Some(&n) {
            log(name, if state == "error" { "error" } else { "warn" }, &format!("not loaded: {why}"));
            st.notes.insert(dir.to_path_buf(), n);
        }
    }

    pub(in crate::host) fn load_plugins(&mut self) {
        let (found, off) = self.scan();
        let (order, failed) = load_order(&found, &off);
        for (i, why) in failed {
            self.note(&found[i].dir, &found[i].name, "not_loaded", why);
        }
        self.load_all(order.iter().map(|&i| &found[i]));
        if self.luas.is_empty() {
            log("mps", "info", &format!("no plugins in {}", self.st.borrow().paths.config.join("plugins").display()));
        }
        self.stop_orphans(&found);
    }

    /// starts these plugins, in this order: the numbers of those that run
    fn load_all<'a>(&mut self, list: impl Iterator<Item = &'a Found> + Clone) -> Vec<usize> {
        let ahead = plugins::code::Ahead::of(list.clone().map(|f| f.dir.as_path()));
        self.st.borrow_mut().ahead = Some(ahead);
        let started = list.filter_map(|f| self.load_one(f)).collect();
        self.st.borrow_mut().ahead = None;
        started
    }

    /// starts a plugin: its number, if it runs
    pub(in crate::host) fn load_one(&mut self, f: &Found) -> Option<usize> {
        let Found { name, dir: pdir, version, deps, exports, declared } = f;
        api::plugins::clear_errors(name);
        let idx = {
            let mut st = self.st.borrow_mut();
            st.notes.remove(pdir);
            st.plugins.push(PluginInfo { name: name.clone(), version: version.clone(), dir: pdir.clone(), deps: deps.iter().map(|d| d.name.clone()).collect(), exports: exports.clone(), declared: declared.clone(), alive: true, settings: None });
            st.plugins.len() - 1
        };
        let lua = Lua::new();
        super::watchdog::watch_over(&lua, idx);
        let running = super::watchdog::running(idx);
        let res = api::install(&lua, idx, name, &version.to_string(), self.st.clone()).and_then(|_| {
            let main = pdir.join("main.lua");
            let code = plugins::code::load(&lua, self.st.borrow().ahead.as_ref(), &main, format!("@{name}/main.lua"));
            code.map_err(|e| mlua::Error::runtime(format!("{}: {e}", main.display())))?.exec()?;
            let plugin: mlua::Table = lua.globals().get("plugin")?;
            if let Ok(f) = plugin.get::<Function>("load") {
                f.call::<()>(())?;
            }
            Ok(())
        });
        drop(running);
        super::watchdog::after(&lua, idx, &res);
        match res {
            Ok(()) => {
                log("mps", "info", &format!("loaded plugin \"{name}\" {version}"));
                self.luas.push(Some(lua));
                Some(idx)
            }
            Err(e) => {
                {
                    let mut st = self.st.borrow_mut();
                    st.forget(idx);
                    st.plugins[idx].alive = false;
                }
                super::watchdog::forget(idx);
                self.luas.push(None);
                self.note(pdir, name, "error", e.to_string());
                None
            }
        }
    }

    /// stops a running plugin: its unload(), then everything it made goes
    pub(in crate::host) fn stop_plugin(&mut self, i: usize) {
        let name = self.plugin_name(i);
        if let Some(Some(lua)) = self.luas.get(i) {
            if let Ok(f) = lua.globals().get::<mlua::Table>("plugin").and_then(|t| t.get::<Function>("unload")) {
                let _running = super::watchdog::running(i);
                if let Err(e) = f.call::<()>(()) {
                    log(&name, "error", &e.to_string());
                }
            }
        }
        let mut st = self.st.borrow_mut();
        // (its settings as they are now, before they're forgotten)
        if st.settings.dirty.contains(&i) {
            api::settings::write(&mut st);
        }
        st.forget(i);
        st.plugins[i].alive = false;
        drop(st);
        super::watchdog::forget(i);
        self.luas[i] = None;
    }

    /// stops the plugins that ran too long or used too much memory, as ones whose code failed (not asked to unload:
    /// that's their code again), and then those that need them
    pub(in crate::host) fn stop_runaways(&mut self) {
        let stopped = super::watchdog::take_stopped();
        if stopped.is_empty() {
            return;
        }
        for (i, why) in stopped {
            let alive = self.st.borrow().plugins.get(i).is_some_and(|p| p.alive) && matches!(self.luas.get(i), Some(Some(_)));
            if !alive {
                continue;
            }
            let (name, dir) = {
                let st = self.st.borrow();
                (st.plugins[i].name.clone(), st.plugins[i].dir.clone())
            };
            {
                let mut st = self.st.borrow_mut();
                if st.settings.dirty.contains(&i) {
                    api::settings::write(&mut st);
                }
                st.forget(i);
                st.plugins[i].alive = false;
            }
            self.luas[i] = None;
            self.note(&dir, &name, "error", why);
        }
        let (found, _) = self.scan();
        self.stop_orphans(&found);
    }

    /// a plugin whose required dependency isn't running stops too
    pub(in crate::host) fn stop_orphans(&mut self, found: &[Found]) {
        loop {
            let alive = |st: &State, n: &str| st.plugins.iter().any(|p| p.name == n && p.alive);
            let stop = {
                let st = self.st.borrow();
                st.plugins.iter().enumerate().find_map(|(i, p)| {
                    if !p.alive {
                        return None;
                    }
                    let f = found.iter().find(|f| f.name == p.name)?;
                    f.deps.iter().find(|d| d.required && !alive(&st, &d.name)).map(|d| (i, d.name.clone(), f.dir.clone()))
                })
            };
            let Some((i, dep, dir)) = stop else { break };
            let name = self.plugin_name(i);
            self.stop_plugin(i);
            self.note(&dir, &name, "not_loaded", format!("it needs \"{dep}\", which didn't load"));
        }
    }

    /// starts, stops and loads again what `names` (turned on or off, or to load again) touch: those
    /// plugins, the ones that depend on them, and the ones they must load before. The rest go on as they are
    pub(in crate::host) fn refresh(&mut self, names: &[String]) {
        let (found, off) = self.scan();
        let (order, failed) = load_order(&found, &off);
        let mut hit: std::collections::HashSet<String> = names.iter().cloned().collect();
        loop {
            let before = hit.len();
            for f in &found {
                if f.deps.iter().any(|d| hit.contains(&d.name)) {
                    hit.insert(f.name.clone());
                }
            }
            let running: Vec<(String, Vec<String>)> = self.st.borrow().plugins.iter().filter(|p| p.alive).map(|p| (p.name.clone(), p.deps.clone())).collect();
            for (name, deps) in running {
                if deps.iter().any(|d| hit.contains(d)) {
                    hit.insert(name);
                }
            }
            let before_them: Vec<String> =
                found.iter().filter(|f| hit.contains(&f.name)).flat_map(|f| f.deps.iter().filter(|d| d.order == Order::Before).map(|d| d.name.clone())).collect();
            hit.extend(before_them);
            if hit.len() == before {
                break;
            }
        }
        // (the last to load stops first)
        let stop: Vec<usize> = self.st.borrow().plugins.iter().enumerate().filter(|(_, p)| p.alive && hit.contains(&p.name)).map(|(i, _)| i).rev().collect();
        for i in stop {
            log("mps", "info", &format!("stopped plugin \"{}\"", self.plugin_name(i)));
            self.stop_plugin(i);
        }
        self.st.borrow_mut().notes.retain(|_, n| !hit.contains(&n.name));
        for (i, why) in failed {
            if hit.contains(&found[i].name) {
                self.note(&found[i].dir, &found[i].name, "not_loaded", why);
            }
        }
        let started = self.load_all(order.iter().map(|&i| &found[i]).filter(|f| hit.contains(&f.name)));
        self.stop_orphans(&found);
        api::ui::update_under(&mut self.st.borrow_mut());
        self.st.borrow_mut().menus.changed();
        // (the window is long there: those that started late hear so too)
        let started: Vec<usize> = started.into_iter().filter(|&i| self.st.borrow().plugins[i].alive).collect();
        if self.st.borrow().ready && !started.is_empty() {
            self.fire_some(&Topic::Shell("ready".into()), Some(&started), Self::no_args);
        }
        self.fire(&Topic::Shell("plugins".into()), Self::no_args);
    }

    pub(in crate::host) fn plugin_name(&self, p: usize) -> String {
        self.st.borrow().plugins.get(p).map(|i| i.name.clone()).unwrap_or_default()
    }
}
