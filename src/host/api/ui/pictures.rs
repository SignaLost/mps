//! Pictures for elements: from a file, an address, their bytes or `shell.media`, and the key they're cached by.

use crate::host::api::web;
use crate::host::api::ui::values::edges;
use crate::host::api::ui::{err, need_num, truthy, St};
use crate::host::State;
use crate::ui::{Id, Kind, Source};
use crate::ui::{Pixels, Sprite};
use mlua::{Lua, Table, Value};
use std::collections::HashMap;
use std::sync::Arc;

/// what the source of a picture that a plugin shares begins with: "shared:plugin/name"
const SHARED: &str = "shared:";

/// the picture a plugin shares under that source
fn shared(s: &State, src: &str) -> Result<Arc<Pixels>, String> {
    let name = src.strip_prefix(SHARED).ok_or("not a shared picture")?;
    s.shared_pictures.get(name).map(|p| p.1.clone()).ok_or_else(|| format!("no plugin shares a picture \"{name}\""))
}

/// a plugin stopped: what it shares goes (elements keep what they show)
pub(crate) fn forget(s: &mut State, plugin: usize) {
    s.shared_pictures.retain(|_, p| p.0 != plugin);
    let had = s.ui.icon_pictures.len();
    s.ui.icon_pictures.retain(|i| i.0 != plugin);
    s.ui.fonts.instead(plugin, None, None);
    if had != s.ui.icon_pictures.len() {
        s.ui.dirty_paint();
    }
}

/// `part`, `slice`, `zoom`, `smooth` and `tint`, of an image or of an icon's picture. False: it's none of them
pub(super) fn sprite_prop(sprite: &mut Sprite, key: &str, v: &Value) -> mlua::Result<bool> {
    match key {
        "part" => {
            sprite.part = match v {
                Value::Nil => None,
                Value::Table(t) if t.raw_len() == 4 => {
                    let mut p = [0.0f32; 4];
                    for (i, x) in p.iter_mut().enumerate() {
                        *x = need_num(key, &t.raw_get::<Value>(i + 1)?)?;
                    }
                    if !p.iter().all(|x| x.is_finite()) || p[2] <= 0.0 || p[3] <= 0.0 {
                        return err("part: width and height must be above 0");
                    }
                    Some(p)
                }
                _ => return err("part is { x, y, width, height }, in the picture's pixels"),
            }
        }
        "slice" => {
            sprite.slice = if v.is_nil() { [0.0; 4] } else {
                let e = edges(key, v, 0.0, need_num)?;
                [e.top, e.right, e.bottom, e.left].map(|x: f32| if x.is_finite() { x.max(0.0) } else { 0.0 })
            }
        }
        "zoom" => sprite.zoom = if v.is_nil() { 1.0 } else { need_num(key, v)?.clamp(0.01, 1000.0) },
        "smooth" => sprite.smooth = v.is_nil() || truthy(v),
        "tint" => sprite.tint = truthy(v),
        _ => return Ok(false),
    }
    Ok(true)
}

/// one of an icon's pictures
fn icon_look(s: &State, icon: &str, look: &Table) -> mlua::Result<crate::ui::IconPicture> {
    let mut sprite = Sprite::default();
    let (mut pixels, mut least) = (None, 0.0);
    for p in look.pairs::<String, Value>() {
        let (k, v) = p?;
        if k == "source" {
            let src = super::values::word(&k, &v)?;
            pixels = Some(shared(s, &src).map_err(|e| mlua::Error::runtime(format!("pictures.icons: {icon}: {e}")))?);
        } else if k == "least" {
            least = super::need_num("pictures.icons: least", &v)?;
        } else if k == "middle" {
            let Value::Table(t) = &v else { return err(format!("pictures.icons: {icon}: middle is {{ x, y }}, in the part's pixels")) };
            let at = [super::need_num("pictures.icons: middle", &t.raw_get(1)?)?, super::need_num("pictures.icons: middle", &t.raw_get(2)?)?];
            sprite.middle = Some(at.map(|n| if n.is_finite() { n } else { 0.0 }));
        } else if !sprite_prop(&mut sprite, &k, &v)? {
            return err(format!("pictures.icons: {icon}: unknown key \"{k}\" (it takes source, part, slice, zoom, smooth, tint, middle and least)"));
        }
    }
    let Some(pixels) = pixels else { return err(format!("pictures.icons: {icon}: source is needed, from pictures.add")) };
    Ok((pixels, sprite, least))
}

/// `shell.ui.pictures`
pub(super) fn install(lua: &Lua, ui: &Table, plugin: usize, st: &St) -> mlua::Result<()> {
    let pictures = lua.create_table()?;
    // pictures.add("sheet", "art/sheet.png"): shares a picture with every plugin; gives the source that's it
    let s = st.clone();
    pictures.set(
        "add",
        lua.create_function(move |_, (name, file): (String, String)| {
            if !crate::host::api::ui::styles::good_name(&name) {
                return err(format!("pictures.add: \"{name}\" isn't a name (letters, digits, _ - .)"));
            }
            let mut s = s.borrow_mut();
            let path = crate::host::api::files::may_read(&mut s, plugin, file.as_bytes(), "read the image").map_err(mlua::Error::runtime)?;
            let p = crate::host::trust::held::read(&path).map_err(|e| format!("{}: {e}", path.display())).and_then(|b| crate::ui::decode(&b));
            let p = p.map_err(|e| mlua::Error::runtime(format!("pictures.add: {e}")))?;
            let name = format!("{}/{name}", s.plugins[plugin].name);
            let src = format!("{SHARED}{name}");
            s.shared_pictures.insert(name, (plugin, p));
            Ok(src)
        })?,
    )?;
    // pictures.icons{ pause = { source = sheet, part = { 16, 0, 16, 16 } } }: drawn instead of those icons, in every plugin;
    // several for one: { { ..., least = 24 }, { ... } }
    let s = st.clone();
    pictures.set(
        "icons",
        lua.create_function(move |_, icons: Option<Table>| {
            let mut s = s.borrow_mut();
            let mut all = HashMap::new();
            if let Some(t) = &icons {
                for pair in t.pairs::<String, Table>() {
                    let (icon, look) = pair?;
                    let looks: Vec<Table> = if look.raw_len() > 0 { look.sequence_values().collect::<mlua::Result<_>>()? } else { vec![look] };
                    let mut its = looks.iter().map(|l| icon_look(&s, &icon, l)).collect::<mlua::Result<Vec<_>>>()?;
                    its.sort_by(|a, b| b.2.total_cmp(&a.2));
                    all.insert(icon, its);
                }
            }
            s.ui.icon_pictures.retain(|i| i.0 != plugin);
            if icons.is_some() {
                s.ui.icon_pictures.push((plugin, all));
            }
            s.ui.dirty_paint();
            Ok(())
        })?,
    )?;
    ui.set("pictures", pictures)
}

/// starts loading an image element's picture (`source`: a file or an address; `data`:
/// the picture's bytes); the element gets "load" or "error" when it's done
pub(super) fn load_image(s: &mut State, by: usize, id: Id, key: &str, v: &Value) -> mlua::Result<()> {
    s.ui.elems[&id].owner.ok_or_else(|| mlua::Error::runtime("a window's root isn't a picture"))?;
    let given = if key == "source" { source_of(v)? } else { None };
    if !matches!((key, v), (_, Value::Nil) | ("data", Value::String(_))) && given.is_none() {
        return err(format!("{key} is {}", if key == "data" { "the picture's bytes (a string)" } else { "a file, an address, a picture from shell.media, or nil" }));
    }
    let generation = {
        let Some(e) = s.ui.elems.get_mut(&id) else { return Ok(()) };
        let Kind::Image { source, generation, welcome, .. } = &mut e.kind else { return Ok(()) };
        *generation += 1;
        let same_file = matches!((&*source, &given), (Some(Source::Media(a)), Some(Source::Media(b))) if a.path == b.path);
        if !same_file {
            *welcome = *generation;
        }
        *source = given.clone();
        *generation
    };
    if v.is_nil() {
        // (no picture)
        if let Some(Kind::Image { pixels, .. }) = s.ui.elems.get_mut(&id).map(|e| &mut e.kind) {
            *pixels = None;
        }
        s.ui.content_changed(id);
        return Ok(());
    }
    // (a shared one is there at once)
    if let Some(Ok(p)) = match &given { Some(Source::Named(src)) => Some(shared(s, src)), _ => None } {
        if let Some(Kind::Image { pixels, .. }) = s.ui.elems.get_mut(&id).map(|e| &mut e.kind) {
            *pixels = Some(p);
            s.ui.content_changed(id);
        }
    }
    let tx = s.to_host.clone();
    let send = move |key: Option<String>, result: Result<Arc<crate::ui::Pixels>, String>| {
        let _ = tx.send(crate::host::Msg::ImageLoaded { elem: id, slot: None, generation, key, result });
    };
    match (key, v) {
        ("data", Value::String(bytes)) => {
            let bytes = bytes.as_bytes().to_vec();
            std::thread::spawn(move || send(None, crate::ui::decode(&bytes)));
        }
        _ => match given {
            Some(Source::Named(src)) => fetch_picture(s, by, &src, send),
            Some(Source::Media(p)) => crate::host::api::media::fetch(s, by, &p, (id, None), move |r| send(None, r)),
            None => {}
        },
    }
    Ok(())
}

/// a picture's source as a plugin gives it; None: it's something else
pub(super) fn source_of(v: &Value) -> mlua::Result<Option<Source>> {
    Ok(match v {
        Value::String(x) => Some(Source::Named(x.to_str()?.to_string())),
        Value::UserData(u) => u.borrow::<crate::host::api::media::Handle>().ok().map(|h| Source::Media(h.picture.clone())),
        _ => None,
    })
}

/// and as it gets it back: a picture from shell.media is a handle with the rights of the plugin reading
/// it (`reader`), not the element's owner, so it leads no further than that plugin may go
pub(super) fn source_value(lua: &Lua, src: &Source, reader: usize, st: &St) -> mlua::Result<Value> {
    Ok(match src {
        Source::Named(x) => Value::String(lua.create_string(x)?),
        Source::Media(p) => Value::UserData(lua.create_userdata(crate::host::api::media::Handle::new(p.clone(), reader, st))?),
    })
}

/// loads a picture from a file or an address (on another thread), and sends it with
/// the key it's cached by
pub(super) fn fetch_picture(s: &mut State, plugin: usize, src: &str, send: impl FnOnce(Option<String>, Result<Arc<crate::ui::Pixels>, String>) + Send + 'static) {
    let src = src.to_string();
    if src.starts_with(SHARED) {
        send(None, shared(s, &src));
    } else if src.starts_with("http://") || src.starts_with("https://") {
        // (kept for this plugin only: what another may load, and where that was sent on to, is no reason to show it)
        let cache_key = format!("url:{plugin}:{src}");
        const WHAT: &str = "load an image from";
        if let Err(e) = web::may_start(s, plugin, WHAT, &src) {
            send(None, Err(e));
            return;
        }
        if let Some(p) = s.images.get(&cache_key).and_then(|w| w.upgrade()) {
            send(Some(cache_key), Ok(p));
            return;
        }
        let may = web::May { to_host: s.to_host.clone(), id: None, plugin, what: WHAT };
        std::thread::spawn(move || {
            let r = web::get(&src, 30.0, &may).and_then(|b| crate::ui::decode(&b));
            send(Some(cache_key), r)
        });
    } else {
        let path = match crate::host::api::files::may_read(s, plugin, src.as_bytes(), "read the image") {
            Ok(p) => p,
            Err(e) => {
                send(None, Err(e));
                return;
            }
        };
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).map(|t| format!("{t:?}")).unwrap_or_default();
        let cache_key = format!("file:{}:{mtime}", path.display());
        if let Some(p) = s.images.get(&cache_key).and_then(|w| w.upgrade()) {
            send(Some(cache_key), Ok(p));
            return;
        }
        std::thread::spawn(move || {
            let r = crate::host::trust::held::read(&path).map_err(|e| format!("{}: {e}", path.display())).and_then(|b| crate::ui::decode(&b));
            send(Some(cache_key), r)
        });
    }
}
