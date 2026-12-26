//! `shell.permissions`: whether something would be allowed, without asking, and asking for several sites or folders at
//! once (host/trust/permission.rs).

use crate::host::api::files::open;
use crate::host::api::{plugins, programs};
use crate::host::api::St;
use crate::host::plugins::manifest;
use crate::host::trust::net::{self, Host};
use crate::host::trust::paths;
use crate::host::trust::permission::Kind;
use crate::host::trust::scope::{Scope, Want};
use crate::host::{log, Msg};
use mlua::{Function, Lua, Table, Value};

/// at most this many in one prompt: it must fit on the screen, and be read
const MOST: usize = 12;

fn err<T>(m: impl Into<String>) -> mlua::Result<T> {
    Err(mlua::Error::runtime(m.into()))
}

fn kind_of(call: &str, name: &str) -> mlua::Result<Kind> {
    Kind::from_key(name).ok_or_else(|| {
        let keys: Vec<&str> = Kind::ALL.iter().map(|k| k.key()).collect();
        mlua::Error::runtime(format!("permissions.{call}: \"{name}\" is no kind of permission ({})", keys.join(", ")))
    })
}

/// a site as a plugin names it: "example.com", an address, or "*.example.com" for all under it (websites only). None if it's
/// no site: a request to it fails
fn site(given: &str) -> Option<(String, Host)> {
    if given.starts_with("*.") {
        return manifest::site(given).filter(|h| matches!(h, Host::Site(_))).map(|h| (given.to_string(), h));
    }
    let h = if given.contains("://") { open::site(given) } else { open::site(&format!("https://{given}")) }.ok()?;
    let host = net::host(&h);
    Some((h, host))
}

pub fn install(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    let s = st.clone();
    // allowed(kind, target): true allowed, false refused, nil it would ask. The target is a path for files, a site or
    // an address for "network", a link or a path for "open_apps", a program for "programs"; left out, it's about any (files need one)
    t.set(
        "allowed",
        lua.create_function(move |_, (kind, target): (String, Option<mlua::LuaString>)| {
            let k = kind_of("allowed", &kind)?;
            let bad = |e: String| mlua::Error::runtime(format!("permissions.allowed: {e}"));
            let s = s.borrow();
            let text = |t: &mlua::LuaString| t.to_str().map(|t| t.to_string());
            match (k, target) {
                (Kind::ReadFiles | Kind::WriteFiles, Some(path)) => paths::allowed(&s, plugin, &path.as_bytes(), k == Kind::WriteFiles).map_err(bad),
                (Kind::ReadFiles | Kind::WriteFiles, None) => err("permissions.allowed: for files, give the path"),
                (Kind::Network, Some(t)) => Ok(match site(&text(&t)?).map(|(_, host)| host) {
                    None => Some(false),
                    Some(Host::Site(h)) => s.decided(plugin, k, &Want::Site(h)),
                    Some(Host::Device(d)) => s.decided(plugin, k, &Want::Device(d)),
                    // (which device it is comes to light only on the way)
                    Some(Host::Here(h)) => s.decided(plugin, k, &Want::Site(h)).filter(|yes| !yes),
                }),
                (Kind::OpenApps, Some(t)) => {
                    let want = open::want(&s, plugin, &t.as_bytes()).map_err(bad)?;
                    Ok(s.decided(plugin, k, &want))
                }
                // (one that isn't there can't be run)
                (Kind::Programs, Some(t)) => Ok(match programs::find(&t.as_bytes()) {
                    Ok(p) => s.decided(plugin, k, &programs::want(&s, plugin, &p)),
                    Err(_) => Some(false),
                }),
                _ => Ok(s.decided(plugin, k, &Want::Anything)),
            }
        })?,
    )?;
    let s = st.clone();
    // ask(kind, targets): asks for all of them in one prompt (those not decided yet); true if all are allowed
    t.set(
        "ask",
        lua.create_function(move |_, (kind, targets): (String, Value)| {
            let k = kind_of("ask", &kind)?;
            let what = match k {
                Kind::Network => "use",
                Kind::ReadFiles => "read",
                Kind::WriteFiles => "change or delete",
                _ => return err("permissions.ask: it's for network, read_files and write_files; the others ask when they're used"),
            };
            let given: Vec<mlua::LuaString> = match targets {
                Value::String(t) => vec![t],
                Value::Table(t) => t.sequence_values().collect::<mlua::Result<_>>().or_else(|_| err("permissions.ask: the targets are texts"))?,
                _ => return err("permissions.ask takes (kind, a target or a list of them)"),
            };
            if given.is_empty() || given.len() > MOST {
                return err(format!("permissions.ask: give 1 to {MOST} targets"));
            }
            let bad = |e: String| mlua::Error::runtime(format!("permissions.ask: {e}"));
            let mut s = s.borrow_mut();
            let (mut wants, mut devices, mut all) = (vec![], vec![], true);
            for g in &given {
                if k == Kind::Network {
                    let Some((h, host)) = site(&g.to_str()?) else {
                        all = false;
                        continue;
                    };
                    match host {
                        Host::Site(h) => wants.push((h.clone(), Want::Site(h))),
                        // (each asked about by itself)
                        Host::Device(d) => devices.push((net::shown(&h, &d), Want::Device(d))),
                        // (which device it is comes to light only on the way: it's asked about then)
                        Host::Here(_) => all = false,
                    }
                    continue;
                }
                match paths::undecided(&s, plugin, &g.as_bytes(), k == Kind::WriteFiles).map_err(bad)? {
                    Ok(free) => all &= free,
                    Err(path) => {
                        let want = Want::Path(path);
                        let shown = match want.scope() {
                            Scope::Folder(p) => p,
                            s => s.key(),
                        };
                        wants.push((shown, want));
                    }
                }
            }
            if !wants.is_empty() {
                all &= s.permit_all(plugin, k, what, wants).is_ok();
            }
            for d in devices {
                all &= s.permit_all(plugin, k, what, vec![d]).is_ok();
            }
            Ok(all)
        })?,
    )?;
    let s = st.clone();
    // list(plugin): the answers there are, or one plugin's; others' only with the permission "permissions"
    t.set(
        "list",
        lua.create_function(move |lua, of: Option<String>| {
            let mut s = s.borrow_mut();
            if of.as_ref() != Some(&s.plugins[plugin].name) {
                let whose = of.as_deref().unwrap_or("every plugin").to_string();
                s.permit(plugin, Kind::Permissions, "see the permissions of", &whose, Want::Anything).map_err(mlua::Error::runtime)?;
            }
            let out = lua.create_table()?;
            for g in s.trust.list(of.as_deref()) {
                let e = lua.create_table()?;
                e.set("plugin", g.plugin)?;
                e.set("kind", g.kind.key())?;
                e.set("target", g.target)?;
                e.set("allowed", g.allowed)?;
                e.set("remembered", g.remembered)?;
                out.push(e)?;
            }
            Ok(out)
        })?,
    )?;
    let s = st.clone();
    // forget(plugin, kind, target): takes one answer back, so that it's asked again; false if there's none
    t.set(
        "forget",
        lua.create_function(move |_, (of, kind, target): (String, String, Option<String>)| {
            let k = kind_of("forget", &kind)?;
            let target = target.unwrap_or_else(|| "*".into());
            let mut s = s.borrow_mut();
            s.permit(plugin, Kind::Permissions, "take back a permission of", &of, Want::Anything).map_err(mlua::Error::runtime)?;
            let done = s.trust.forget(&of, k, &target).map_err(|e| mlua::Error::runtime(format!("permissions.forget: {e}")))?;
            if done {
                log(&s.plugins[plugin].name, "info", &format!("took back an answer: \"{of}\" {} ({target})", k.key()));
            }
            Ok(done)
        })?,
    )?;
    let s = st.clone();
    // add(plugin, kind, function): the user picks a folder for a plugin in the desktop's dialog, which is their Yes. A
    // plugin can have one picked for itself: the dialog's title says what for
    t.set(
        "add",
        lua.create_function(move |_, (of, kind, then): (String, String, Function)| {
            let write = match kind_of("add", &kind)? {
                Kind::ReadFiles => false,
                Kind::WriteFiles => true,
                _ => return err("permissions.add: it's for read_files and write_files"),
            };
            let mut s = s.borrow_mut();
            if of != s.plugins[plugin].name {
                s.permit(plugin, Kind::Permissions, "ask for a folder for", &of, Want::Anything).map_err(mlua::Error::runtime)?;
            }
            // (the name is in the title: no other text gets there)
            let all = plugins::folders(&s.paths.config.join("plugins"));
            let Some(f) = all.iter().find(|f| f.name() == of) else {
                return err(format!("permissions.add: there's no plugin \"{of}\""));
            };
            if !f.manifest.as_ref().is_ok_and(|m| m.declared().is_ok_and(|d| d.has(if write { Kind::WriteFiles } else { Kind::ReadFiles }))) {
                return err(format!("permissions.add: \"{of}\" doesn't ask for {kind} (its plugin.toml)"));
            }
            if s.dialog.is_some() {
                return err("permissions.add: a dialog is open already");
            }
            let ask = crate::desktop::dialog::Ask {
                save: false,
                title: format!("Folder \"{of}\" can {}", if write { "change" } else { "read" }),
                at: None,
                types: vec![],
                folder: true,
                many: false,
                name: None,
                parent: s.window_handle.clone(),
            };
            let (id, tx) = (s.id(), s.to_host.clone());
            let open = crate::desktop::dialog::show(ask, move |result| {
                let _ = tx.send(Msg::FolderGiven { id, plugin, of, write, result });
            })
            .map_err(mlua::Error::runtime)?;
            s.dialog = Some((id, plugin, open));
            s.answers.insert(id, (plugin, then));
            Ok(())
        })?,
    )?;
    Ok(t)
}
