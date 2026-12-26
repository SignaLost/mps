//! The element type plugins hold: its methods, and animating its properties (`el:animate`).

use crate::host::api::handle;
use crate::host::api::player::convert;
use crate::host::api::ui::pictures::source_value;
use crate::host::api::ui::motion::{animate, leave, take_away, throw};
use crate::host::api::ui::props::{apply, get_popup, scroll_prop, set_parent, POPUP};
use crate::host::api::ui::shaders::{param_to_lua, shader_prop};
use crate::host::api::ui::styles::set_prop;
use crate::host::api::ui::values::{get_visual, motion, set_visual, svg_path};
use crate::host::api::ui::{el, err, get_el, on_args, takes_pointer, EVENTS, El, UiHandler};
use crate::ui::layout::popup::At;
use crate::ui::look::anim::{self, arrives, Amount, Anim, Motion};
use crate::ui::look::size::INSETS;
use crate::ui::{ColorSpec, FocusKeys, Kind, VISUAL, Visual};
use mlua::{Function, Lua, MetaMethod, Table, UserData, UserDataMethods, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) fn kind_name(k: &Kind) -> &'static str {
    match k {
        Kind::Box => "box",
        Kind::Text { .. } => "text",
        Kind::Icon { .. } => "icon",
        Kind::Image { .. } => "image",
        Kind::Shape { .. } => "shape",
        Kind::Shader { .. } => "shader",
        Kind::Input(_) => "input",
    }
}

impl UserData for El {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::Index, |lua, this, key: String| {
            // (how far it's scrolled, how much there is, and a popup's side go by the layout)
            if matches!(key.as_str(), "placed" | "scroll_x" | "scroll_y" | "content_width" | "content_height") {
                this.st.borrow_mut().ui.layout();
            }
            let s = this.st.borrow();
            let Some(e) = s.ui.elems.get(&this.id) else {
                return if key == "removed" { Ok(Value::Boolean(true)) } else { err("this element was removed") };
            };
            if let Some(v) = crate::host::api::ui::styles::own_value(lua, e, &key)? {
                return Ok(v);
            }
            if VISUAL.contains(&key.as_str()) && key != "width" && key != "height" {
                return get_visual(lua, &e.base, &key);
            }
            if key == "at" {
                return Ok(match e.popup.as_ref().map(|p| p.at) {
                    Some(At::Elem(a)) => {
                        drop(s);
                        el(lua, &this.st, this.plugin, a)?
                    }
                    Some(At::Point(p)) => Value::Table(lua.create_sequence_from(p)?),
                    Some(At::Pointer) => Value::String(lua.create_string("pointer")?),
                    _ => Value::Nil,
                });
            }
            if key == "placed" || POPUP.contains(&key.as_str()) {
                return e.popup.as_ref().map_or(Ok(Value::Nil), |p| get_popup(lua, p, &key));
            }
            Ok(match key.as_str() {
                "id" => Value::Integer(this.id as i64),
                "kind" => Value::String(lua.create_string(kind_name(&e.kind))?),
                "removed" => Value::Boolean(e.leaving),
                "over" => match s.ui.over(this.id) {
                    Some(o) => {
                        let st = this.st.clone();
                        drop(s);
                        el(lua, &st, this.plugin, o)?
                    }
                    None => Value::Nil,
                },
                "is_hovered" => Value::Boolean(e.is_hovered),
                "is_pressed" => Value::Boolean(e.is_pressed),
                "is_focused" => Value::Boolean(e.is_focused),
                "shows_focus" => Value::Boolean(s.ui.shows_focus(this.id)),
                "is_shown" => Value::Boolean(s.ui.is_shown(this.id)),
                "focusable" => Value::Boolean(e.focusable),
                "focus_keys" => match e.focus_keys {
                    FocusKeys { tab: false, arrows: false } => Value::Nil,
                    k => Value::String(lua.create_string(if !k.arrows { "tab" } else if !k.tab { "arrows" } else { "both" })?),
                },
                "cursor" => e.cursor.map_or(Ok(Value::Nil), |c| lua.create_string(c.name()).map(Value::String))?,
                "cues" => crate::host::api::sounds::cues_value(lua, e.cues.as_deref())?,
                "placeholder" | "password" | "multiline" | "max_length" | "caret" | "selected" => match &e.kind {
                    Kind::Input(i) => match key.as_str() {
                        "placeholder" => Value::String(lua.create_string(&i.placeholder)?),
                        "password" => Value::Boolean(i.field.password),
                        "multiline" => Value::Boolean(i.field.multiline),
                        "max_length" => i.field.max.map_or(Value::Nil, |m| Value::Integer(m as i64)),
                        "caret" => Value::Integer(i.field.count(i.field.caret()) as i64),
                        _ => Value::String(lua.create_string(i.field.selected())?),
                    },
                    _ => Value::Nil,
                },
                "caret_color" | "selection_color" | "placeholder_color" => match &e.kind {
                    Kind::Input(i) => {
                        let c = [&i.caret_color, &i.selection_color, &i.placeholder_color][["caret_color", "selection_color", "placeholder_color"].iter().position(|k| *k == key).unwrap()];
                        c.as_ref().map_or(Ok(Value::Nil), |c| lua.create_string(c.describe()).map(Value::String))?
                    }
                    _ => Value::Nil,
                },
                "visible" => Value::Boolean(e.visible),
                "clip" => Value::Boolean(e.clip),
                "push_subs" => Value::Boolean(e.push_subs),
                "scroll" => match e.scroll.as_ref().map(|s| s.axes) {
                    Some([true, true]) => Value::String(lua.create_string("both")?),
                    Some([x, _]) => Value::String(lua.create_string(if x { "x" } else { "y" })?),
                    None => Value::Nil,
                },
                // (where it's going)
                "scroll_x" => e.scroll.as_ref().map_or(Value::Nil, |s| Value::Number(s.to[0].round() as f64)),
                "scroll_y" => e.scroll.as_ref().map_or(Value::Nil, |s| Value::Number(s.to[1].round() as f64)),
                "content_width" => e.scroll.as_ref().map_or(Value::Nil, |s| Value::Number((s.max[0] + e.local[2]) as f64)),
                "content_height" => e.scroll.as_ref().map_or(Value::Nil, |s| Value::Number((s.max[1] + e.local[3]) as f64)),
                "scroll_step" => e.scroll.as_ref().map_or(Value::Nil, |s| Value::Number(s.step as f64)),
                "scroll_drag" => e.scroll.as_ref().map_or(Value::Nil, |s| Value::Boolean(s.drag)),
                "border" => Value::Number(e.border as f64),
                "fps" => Value::Number(e.fps as f64),
                "motion" => match e.transitions.amount.and_then(|a| Amount::NAMES.iter().find(|n| n.1 == a)) {
                    Some(n) => Value::String(lua.create_string(n.0)?),
                    None => Value::Nil,
                },
                // (another plugin's: as it's called here, "base:controls.play")
                "name" => match (&e.name, e.owner) {
                    (None, _) => Value::Nil,
                    (Some(n), Some(o)) if o != this.plugin => Value::String(lua.create_string(format!("{}:{n}", s.plugins[o].name))?),
                    (Some(n), _) => Value::String(lua.create_string(n)?),
                },
                "interactive" => e.interactive.map_or(Value::Nil, Value::Boolean),
                "parent" => match e.parent {
                    Some(p) => {
                        let st = this.st.clone();
                        drop(s);
                        el(lua, &st, this.plugin, p)?
                    }
                    None => Value::Nil,
                },
                "text" => match &e.kind {
                    Kind::Text { spans, .. } => Value::String(lua.create_string(spans.iter().map(|s| s.text.as_str()).collect::<String>())?),
                    Kind::Input(i) => Value::String(lua.create_string(i.field.text())?),
                    _ => Value::Nil,
                },
                "icon" => match &e.kind {
                    Kind::Icon { name, .. } => Value::String(lua.create_string(name)?),
                    _ => Value::Nil,
                },
                "size" => match &e.kind {
                    Kind::Text { style, .. } => Value::Number(style.size as f64),
                    Kind::Input(i) => Value::Number(i.style.size as f64),
                    Kind::Icon { size, .. } => Value::Number(*size as f64),
                    _ => Value::Nil,
                },
                "source" => match &e.kind {
                    Kind::Image { source: Some(src), .. } => source_value(lua, src, this.plugin, &this.st)?,
                    Kind::Shader { source: Some(src), .. } => Value::String(lua.create_string(src)?),
                    _ => Value::Nil,
                },
                "loaded" => Value::Boolean(matches!(&e.kind, Kind::Image { pixels: Some(_), .. })),
                "natural_width" => match &e.kind {
                    Kind::Image { pixels: Some(p), .. } => Value::Integer(p.width as i64),
                    _ => Value::Nil,
                },
                "code" => Value::Nil,
                "running" => match &e.kind {
                    Kind::Shader { running, .. } => Value::Boolean(*running),
                    _ => Value::Nil,
                },
                "backdrop" => match &e.kind {
                    Kind::Shader { backdrop, .. } => match backdrop {
                        Some(b) if *b != crate::ui::Behind::default() => {
                            let t = lua.create_table()?;
                            if b.reach.is_finite() {
                                t.set("reach", b.reach)?;
                            }
                            t.set("sharp", b.sharp)?;
                            t.set("soft", b.soft)?;
                            Value::Table(t)
                        }
                        b => Value::Boolean(b.is_some()),
                    },
                    _ => Value::Nil,
                },
                "filter" => match &e.kind {
                    Kind::Shader { filter, .. } => Value::Boolean(*filter),
                    _ => Value::Nil,
                },
                "layers" => match &e.kind {
                    Kind::Shader { layers, .. } => {
                        let t = lua.create_table()?;
                        for (i, n) in layers.iter().enumerate() {
                            t.raw_set(i + 1, n.as_str())?;
                        }
                        Value::Table(t)
                    }
                    _ => Value::Nil,
                },
                "loop_budget" => match &e.kind {
                    Kind::Shader { budget, .. } => Value::Integer(*budget as i64),
                    _ => Value::Nil,
                },
                "stopped" => match &e.kind {
                    Kind::Shader { stopped: Some(why), .. } => Value::String(lua.create_string(why)?),
                    _ => Value::Nil,
                },
                "params" => match &e.kind {
                    Kind::Shader { values, .. } => {
                        let t = lua.create_table()?;
                        for (k, v) in values {
                            t.set(k.as_str(), param_to_lua(lua, v)?)?;
                        }
                        Value::Table(t)
                    }
                    _ => Value::Nil,
                },
                "inputs" => match &e.kind {
                    Kind::Shader { input_sources, .. } => {
                        let t = lua.create_table()?;
                        for (i, x) in input_sources.iter().enumerate() {
                            if let Some(x) = x {
                                t.raw_set(i + 1, source_value(lua, x, this.plugin, &this.st)?)?;
                            }
                        }
                        Value::Table(t)
                    }
                    _ => Value::Nil,
                },
                "natural_height" => match &e.kind {
                    Kind::Image { pixels: Some(p), .. } => Value::Integer(p.height as i64),
                    _ => Value::Nil,
                },
                "weight" => match &e.kind {
                    Kind::Text { style, .. } => Value::Integer(style.weight as i64),
                    Kind::Input(i) => Value::Integer(i.style.weight as i64),
                    _ => Value::Nil,
                },
                k => match e.raw.get(k) {
                    Some(v) => convert::to_lua(lua, v)?,
                    None => Value::Nil,
                },
            })
        });
        m.add_meta_method(MetaMethod::NewIndex, |lua, this, (key, v): (String, Value)| {
            match key.as_str() {
                "parent" => return set_parent(this, &v),
                "from" => return err("from is only for creating an element"),
                _ => {}
            }
            let mut s = this.st.borrow_mut();
            if set_prop(lua, &mut s, this.plugin, this.id, &key, &v)? {
                s.ui.update_visual(this.id, false);
            }
            Ok(())
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, other: Value| Ok(get_el(&other).is_some_and(|o| o.id == this.id)));
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            let s = this.st.borrow();
            Ok(match s.ui.elems.get(&this.id) {
                Some(e) => format!("element {} ({}{})", this.id, kind_name(&e.kind), e.name.as_ref().map(|n| format!(" \"{n}\"")).unwrap_or_default()),
                None => format!("element {} (removed)", this.id),
            })
        });

        m.add_method("set", |lua, this, t: Table| apply(lua, this, &t, false));
        // el:on("click", fn), with which button between them, and { priority = 10 } after them
        m.add_method("on", |lua, this, (ev, a, b, c): (String, Value, Value, Option<Table>)| {
            if !EVENTS.contains(&ev.as_str()) {
                return err(format!("elements have no \"{ev}\" event (they have {})", EVENTS.join(", ")));
            }
            let (button, f, priority) = on_args(&ev, a, b, c)?;
            let (hid, pointer) = {
                let mut s = this.st.borrow_mut();
                if !s.ui.exists(this.id) {
                    return err("this element was removed");
                }
                let hid = s.id();
                let pointer = takes_pointer(&ev);
                s.ui_handlers.push(UiHandler { id: hid, elem: this.id, event: ev, button, priority, plugin: this.plugin, func: f });
                s.ui.elems.get_mut(&this.id).unwrap().handlers += pointer as u32;
                s.ui.dirty_paint();
                (hid, pointer)
            };
            let st = this.st.clone();
            let elem = this.id;
            handle(lua, "remove", move || {
                let mut s = st.borrow_mut();
                let before = s.ui_handlers.len();
                s.ui_handlers.retain(|h| h.id != hid);
                if s.ui_handlers.len() < before && pointer {
                    if let Some(e) = s.ui.elems.get_mut(&elem) {
                        e.handlers = e.handlers.saturating_sub(1);
                    }
                }
            })
        });
        m.add_method("add", |_, this, (child, index): (Value, Option<usize>)| {
            let Some(c) = get_el(&child) else { return err("add: that is not an element") };
            this.st.borrow_mut().ui.adopt(this.id, c.id, index.map(|i| i.saturating_sub(1))).map_err(mlua::Error::runtime)
        });
        // el:remove(), or el:remove({ opacity = 0 }, 0.2): on its way out first
        m.add_method("remove", |lua, this, (props, tr, done): (Option<Table>, Value, Option<Function>)| {
            if let Some(props) = props {
                return leave(lua, this, &props, &tr, done);
            }
            let mut s = this.st.borrow_mut();
            if s.ui.is_layer_root(this.id) {
                return err("a layer's root can't be removed on its own: layer:remove() takes the layer away");
            }
            take_away(&mut s, this.id);
            Ok(())
        });
        // shape:morph_to("M...", transition, function() ... end): moves the shape to another
        // path (point by point when both have the same commands, else fading between them)
        m.add_method("morph_to", |_, this, (d, tr, done): (Value, Value, Option<Function>)| {
            let to = Arc::new(svg_path("morph_to", &d)?);
            let m = crate::ui::look::anim::Amount::now().of(motion("morph_to", &tr)?);
            let settle = {
                let mut s = this.st.borrow_mut();
                let Some(e) = s.ui.elems.get_mut(&this.id) else { return err("this element was removed") };
                let Kind::Shape { path, morph, .. } = &mut e.kind else { return err("morph_to is for shapes") };
                let now = Instant::now();
                let old = std::mem::replace(path, to);
                // (a morph on its way starts from where it is, not from where it was heading)
                let from = match morph.take() {
                    Some((was, p)) if !p.done(now) => {
                        let at = p.value(now).clamp(0.0, 1.0) as f64;
                        crate::ui::draw::paint::lerp_path(&was, &old, at).map(Arc::new).unwrap_or(old)
                    }
                    _ => old,
                };
                let mut a = Anim::still(0.0f32);
                a.fps = e.fps;
                a.retarget(1.0, m, now);
                *morph = if m.is_some() { Some((from, a.clone())) } else { None };
                s.ui.dirty_paint();
                let mut t = Duration::ZERO;
                while !a.done(now + t) && t < Duration::from_secs(30) {
                    t += Duration::from_millis(5);
                }
                t
            };
            if let Some(f) = done {
                let plugin = this.plugin;
                this.st.borrow_mut().add_timer(plugin, settle, None, f);
            }
            Ok(())
        });
        // el:focus() gives it the keyboard's focus (or the first in it that takes it), el:focus(false)
        // takes it away again; true if it did
        m.add_method("focus", |_, this, on: Option<bool>| {
            let mut s = this.st.borrow_mut();
            if !s.ui.exists(this.id) {
                return err("this element was removed");
            }
            if on == Some(false) {
                let had = s.ui.focus.contains(&this.id);
                if had {
                    s.ui.set_focus(None);
                }
                return Ok(had);
            }
            // (not to what an open modal popup covers, or into a closed one)
            let Some(to) = s.ui.focus_target(this.id).filter(|t| s.ui.may_focus(*t)) else { return Ok(false) };
            s.ui.set_focus(Some(to));
            s.ui.reveal(to);
            Ok(true)
        });
        // input:select() selects all of it, input:select(1, 3) its first three characters (as
        // string.sub counts)
        m.add_method("select", |_, this, (from, to): (Option<i64>, Option<i64>)| {
            let mut s = this.st.borrow_mut();
            let Some(i) = s.ui.input_mut(this.id) else { return err("select is for inputs") };
            let n = i.field.count(i.field.text().len()) as i64;
            let place = |v: i64| if v < 0 { n + v + 1 } else { v };
            let (a, b) = (place(from.unwrap_or(1)).max(1), place(to.unwrap_or(-1)).min(n));
            let (a, b) = (i.field.at((a - 1) as usize), i.field.at(b.max(a - 1) as usize));
            i.field.select(a, b);
            s.ui.touch_input(this.id);
            Ok(())
        });
        m.add_method("children", |lua, this, ()| {
            let ids = this.st.borrow().ui.elems.get(&this.id).map(|e| e.children.clone()).unwrap_or_default();
            let t = lua.create_table()?;
            for (i, c) in ids.into_iter().enumerate() {
                t.raw_set(i + 1, el(lua, &this.st, this.plugin, c)?)?;
            }
            Ok(t)
        });
        m.add_method("rect", |lua, this, ()| {
            let mut s = this.st.borrow_mut();
            s.ui.layout();
            let Some(r) = s.ui.absolute(this.id) else { return Ok(Value::Nil) };
            let t = lua.create_table()?;
            t.set("x", r[0])?;
            t.set("y", r[1])?;
            t.set("width", r[2])?;
            t.set("height", r[3])?;
            Ok(Value::Table(t))
        });
        // list:scroll_to(item), or (item, "start" | "center" | "end"): until something in it shows
        m.add_method("scroll_to", |_, this, (inner, place): (Value, Option<String>)| {
            let Some(i) = get_el(&inner) else { return err("scroll_to takes an element in this box (a position: set scroll_x or scroll_y)") };
            let place = place.as_deref().unwrap_or("nearest");
            if !["nearest", "start", "center", "end"].contains(&place) {
                return err(format!("scroll_to: \"{place}\" is not nearest, start, center or end"));
            }
            let mut s = this.st.borrow_mut();
            if s.ui.elems.get(&this.id).is_none_or(|e| e.scroll.is_none()) {
                return err("scroll_to: this box doesn't scroll (set scroll to \"x\", \"y\" or \"both\" first)");
            }
            let Some(to) = s.ui.scroll_place(this.id, i.id, None, place) else { return err("scroll_to: that element isn't in this box") };
            s.ui.scroll_to(this.id, to, None);
            Ok(())
        });
        // el:color("accent") -> "#rrggbbaa": a colour as this element sees it (the theme's, under
        // its own and its parents' `theme` and styles); "accent/40" and "#hex" too. nil: no such name
        m.add_method("color", |_, this, name: String| {
            let s = this.st.borrow();
            if !s.ui.exists(this.id) {
                return err("this element was removed");
            }
            let c = match ColorSpec::parse(&name).map_err(mlua::Error::runtime)? {
                ColorSpec::Fixed(c) => c,
                ColorSpec::Theme(n, a) => match s.ui.colours(this.id).get(&n) {
                    Some(c) => [c[0], c[1], c[2], c[3] * a],
                    None => return Ok(None),
                },
            };
            let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            Ok(Some(format!("#{:02x}{:02x}{:02x}{:02x}", b(c[0]), b(c[1]), b(c[2]), b(c[3]))))
        });
        // el:animate({ opacity = 0 }, 0.3, function() ... end), { loop = ... }, or a list of steps
        m.add_method("animate", |lua, this, (props, tr, done): (Table, Value, Option<Function>)| animate(lua, this, &props, &tr, done));
        m.add_method("throw", |_, this, (key, speed, how, done): (String, f32, Option<Table>, Option<Function>)| throw(this, &key, speed, how, done));
    }
}

/// changes properties with a transition of its own; how long they take to arrive
pub(super) fn glide(lua: &Lua, this: &El, props: &Table, m: Option<Motion>) -> mlua::Result<Duration> {
    let mut s = this.st.borrow_mut();
    let Some(e) = s.ui.elems.get(&this.id) else { return err("this element was removed") };
    let saved = e.transitions.clone();
    let shader = matches!(e.kind, Kind::Shader { .. });
    let (mut params, mut theme) = (None, None);
    let mut settled = Duration::ZERO;
    let (mut scroll, mut sizes) = (vec![], vec![]);
    for pair in props.pairs::<String, Value>() {
        let (k, v) = pair?;
        if k == "params" && shader {
            params = Some(v);
            continue;
        }
        if k == "scroll_x" || k == "scroll_y" {
            scroll.push((k, v));
            continue;
        }
        if k == "theme" {
            theme = Some(v);
            continue;
        }
        // (sizes and insets are laid out on their way)
        if k == "width" || k == "height" || k == "inset" || INSETS.contains(&k.as_str()) {
            sizes.push((k, v));
            continue;
        }
        // (one a style has changed stays as it is; what it was given is kept)
        let mut unseen = Visual::default();
        let hidden = VISUAL.contains(&k.as_str()) && crate::host::api::ui::styles::keep(&mut s, this.id, &k, &v);
        if hidden {
            crate::host::api::ui::styles::moves(&mut s, this.id, &k, m);
            settled = motion_time(m);
        }
        let e = s.ui.elems.get_mut(&this.id).unwrap();
        e.loops.retain(|l| l.key != k);
        if !set_visual(if hidden { &mut unseen } else { &mut e.base }, &k, &v)? {
            return err(format!("animate: only these change smoothly: {}, left, right, top, bottom, inset, scroll_x, scroll_y and theme", VISUAL.join(", ")));
        }
        e.transitions.each.insert(k, m);
    }
    let recoloured = theme.map_or(Ok(()), |v| {
        s.ui.elems.get_mut(&this.id).unwrap().transitions.each.insert("theme".into(), m);
        settled = settled.max(motion_time(m));
        set_prop(lua, &mut s, this.plugin, this.id, "theme", &v).map(|_| ())
    });
    let e = s.ui.elems.get_mut(&this.id).unwrap();
    for (k, _) in &sizes {
        e.transitions.each.insert(k.clone(), m);
    }
    for (k, _) in &sizes {
        crate::host::api::ui::styles::moves(&mut s, this.id, k, m);
    }
    let sized = sizes.iter().try_for_each(|(k, v)| set_prop(lua, &mut s, this.plugin, this.id, k, v).map(|_| ()));
    s.ui.update_visual(this.id, false);
    let e = s.ui.elems.get_mut(&this.id).unwrap();
    e.transitions = saved;
    recoloured?;
    sized?;
    let mut settle = settle_time(&e.anim).max(settled);
    if !sizes.is_empty() {
        s.ui.layout();
        settle = settle.max(s.ui.sizes_arrive(this.id));
    }
    for (k, v) in scroll {
        scroll_prop(&mut s.ui, this.id, &k, &v, Some(m))?;
        s.ui.layout();
        if let Some(sc) = s.ui.elems.get(&this.id).and_then(|e| e.scroll.as_ref()) {
            settle = settle.max(arrives(&sc.pos, Instant::now()));
        }
    }
    if let Some(v) = params {
        shader_prop(lua, &mut s, this.plugin, this.id, "params", &v, Some(m))?;
        if let Some(Kind::Shader { from: Some((_, a)), .. }) = s.ui.elems.get(&this.id).map(|e| &e.kind) {
            let now = Instant::now();
            let mut t = Duration::ZERO;
            while !a.done(now + t) && t < Duration::from_secs(30) {
                t += Duration::from_millis(5);
            }
            settle = settle.max(t);
        }
    }
    Ok(settle)
}

/// how long something takes to arrive
pub(super) fn motion_time(m: Option<Motion>) -> Duration {
    m.map_or(Duration::ZERO, anim::time)
}

/// how long until every animation of an element has arrived
pub(super) fn settle_time(a: &crate::ui::Animated) -> Duration {
    let now = Instant::now();
    [
        arrives(&a.opacity, now),
        arrives(&a.fill, now),
        arrives(&a.border_color, now),
        arrives(&a.color, now),
        arrives(&a.radius, now),
        arrives(&a.offset_x, now),
        arrives(&a.offset_y, now),
        arrives(&a.scale, now),
        arrives(&a.rotate, now),
        arrives(&a.underline, now),
    ]
    .into_iter()
    .max()
    .unwrap_or_default()
}
