//! Setting an element's properties: each one by name, popups, text, scrolling, and a table of them at once.

use crate::host::api::player::convert;
use crate::host::api::ui::pictures::load_image;
use crate::host::api::ui::shaders::shader_prop;
use crate::host::api::ui::styles::set_prop;
use crate::host::api::ui::values::{align_items, color, dim, edges, justify, lp, lpa, pair, set_visual, spans, stroke, svg_path, transitions, visual_table, word};
use crate::host::api::ui::{err, get_el, need_num, seconds, truthy, El};
use crate::host::State;
use crate::mpv::PVal;
use crate::ui::layout::popup::{At, Dismiss, Side};
use crate::ui::look::anim::Motion;
use crate::ui::look::moves::Stagger;
use crate::ui::text::{Glide, TextStyle};
use crate::ui::{Blend, ColorSpec, Fit, FocusKeys, Id, Kind};
use mlua::{Lua, Table, Value};
use smithay_client_toolkit::seat::pointer::CursorIcon;
use std::sync::Arc;
use taffy::prelude::*;

/// what a property is when it was never set, where nil alone doesn't say it
pub(crate) fn default_of(lua: &Lua, kind: &Kind, key: &str) -> mlua::Result<Value> {
    let text = matches!(kind, Kind::Text { .. } | Kind::Input(_));
    let word = |w: &str| lua.create_string(w).map(Value::String);
    Ok(match key {
        "direction" => word("row")?,
        "position" => word("relative")?,
        "fit" => word("contain")?,
        "text_align" if text => word("start")?,
        "icon" => word("")?,
        "size" if text => Value::Number(14.0),
        "size" => Value::Number(24.0),
        "weight" => Value::Number(400.0),
        "line_height" => Value::Number(1.25),
        "zoom" if matches!(kind, Kind::Image { .. }) => Value::Number(1.0),
        "smooth" => Value::Boolean(true),
        "ellipsis" => Value::Boolean(matches!(kind, Kind::Text { .. })),
        "focus" => Value::Table(lua.create_sequence_from([0.5, 0.5])?),
        _ => Value::Nil,
    })
}

/// sets one property, whatever styles say (`set_prop` is what goes by them); returns whether
/// its visual values need updating
pub(crate) fn put_prop(lua: &Lua, s: &mut State, by: usize, id: Id, key: &str, v: &Value) -> mlua::Result<bool> {
    let ui = &mut s.ui;
    if !ui.exists(id) {
        return err("this element was removed");
    }
    // (nil: back to how it was)
    let or = if v.is_nil() { default_of(lua, &ui.elems[&id].kind, key)? } else { Value::Nil };
    let v = if v.is_nil() { &or } else { v };
    let is_root = id == ui.root;
    // layout
    macro_rules! style {
        ($body:expr) => {{
            if is_root {
                return err(format!("a window's root fills the window: its {key} can't change"));
            }
            let f = $body;
            // (set_style looks at whether "shrink" was given)
            let raw = convert::from_lua(v).unwrap_or(PVal::Nil);
            let given = &mut ui.elems.get_mut(&id).unwrap().raw;
            if v.is_nil() { given.remove(key) } else { given.insert(key.to_string(), raw) };
            ui.set_style(id, f);
            return Ok(false);
        }};
    }
    match key {
        "width" => { let d = dim(key, v)?; style!(move |st: &mut Style| st.size.width = d) }
        "height" => { let d = dim(key, v)?; style!(move |st: &mut Style| st.size.height = d) }
        "min_width" => { let d = lpa(key, v)?; style!(move |st: &mut Style| st.min_size.width = d) }
        "min_height" => { let d = lpa(key, v)?; style!(move |st: &mut Style| st.min_size.height = d) }
        "max_width" => { let d = lpa(key, v)?; style!(move |st: &mut Style| st.max_size.width = d) }
        "max_height" => { let d = lpa(key, v)?; style!(move |st: &mut Style| st.max_size.height = d) }
        "grow" => { let n = if v.is_nil() { 0.0 } else { need_num(key, v)? }; style!(move |st: &mut Style| st.flex_grow = n) }
        "shrink" => { let n = if v.is_nil() { 1.0 } else { need_num(key, v)? }; style!(move |st: &mut Style| st.flex_shrink = n) }
        "basis" => { let d = dim(key, v)?; style!(move |st: &mut Style| st.flex_basis = d) }
        "aspect_ratio" => { let n = if v.is_nil() { None } else { Some(need_num(key, v)?) }; style!(move |st: &mut Style| st.aspect_ratio = n) }
        "direction" => {
            let d = match word(key, v)?.as_str() {
                "row" => FlexDirection::Row,
                "column" => FlexDirection::Column,
                "row_reverse" => FlexDirection::RowReverse,
                "column_reverse" => FlexDirection::ColumnReverse,
                o => return err(format!("direction: \"{o}\" is not one of row, column, row_reverse, column_reverse")),
            };
            style!(move |st: &mut Style| st.flex_direction = d)
        }
        "flex_wrap" => { let w = if truthy(v) { FlexWrap::Wrap } else { FlexWrap::NoWrap }; style!(move |st: &mut Style| st.flex_wrap = w) }
        "align" => { let a = if v.is_nil() { <Style>::default().align_items } else { align_items(key, v)? }; style!(move |st: &mut Style| st.align_items = a) }
        "self_align" => { let a = if v.is_nil() { None } else { Some(align_items(key, v)?) }; style!(move |st: &mut Style| st.align_self = a) }
        "justify" => { let j = if v.is_nil() { <Style>::default().justify_content } else { justify(key, v)? }; style!(move |st: &mut Style| st.justify_content = j) }
        "gap" => { let g = lp(key, v)?; style!(move |st: &mut Style| st.gap = Size { width: g, height: g }) }
        "column_gap" => { let g = lp(key, v)?; style!(move |st: &mut Style| st.gap.width = g) }
        "row_gap" => { let g = lp(key, v)?; style!(move |st: &mut Style| st.gap.height = g) }
        "padding" => { let e = edges(key, v, LengthPercentage::length(0.0), lp)?; style!(move |st: &mut Style| st.padding = e) }
        "margin" => { let e = edges(key, v, LengthPercentageAuto::length(0.0), lpa)?; style!(move |st: &mut Style| st.margin = e) }
        "position" => {
            let p = match word(key, v)?.as_str() {
                "relative" => Position::Relative,
                "absolute" => Position::Absolute,
                o => return err(format!("position: \"{o}\" is not relative or absolute")),
            };
            style!(move |st: &mut Style| st.position = p)
        }
        "left" => { let d = lpa(key, v)?; style!(move |st: &mut Style| st.inset.left = d) }
        "right" => { let d = lpa(key, v)?; style!(move |st: &mut Style| st.inset.right = d) }
        "top" => { let d = lpa(key, v)?; style!(move |st: &mut Style| st.inset.top = d) }
        "bottom" => { let d = lpa(key, v)?; style!(move |st: &mut Style| st.inset.bottom = d) }
        "inset" => { let e = edges(key, v, LengthPercentageAuto::auto(), lpa)?; style!(move |st: &mut Style| st.inset = e) }
        "border" => {
            let b = if v.is_nil() { 0.0 } else { need_num(key, v)?.max(0.0) };
            if is_root {
                return err("a window's root has no border");
            }
            ui.elems.get_mut(&id).unwrap().border = b;
            ui.set_style(id, move |st: &mut Style| st.border = taffy::Rect { top: LengthPercentage::length(b), right: LengthPercentage::length(b), bottom: LengthPercentage::length(b), left: LengthPercentage::length(b) });
            ui.dirty_paint();
            return Ok(false);
        }
        _ => {}
    }
    if matches!(key, "source" | "data") && matches!(ui.elems[&id].kind, Kind::Image { .. }) {
        load_image(s, by, id, key, v)?;
        return Ok(false);
    }
    if matches!(key, "source" | "code" | "params" | "inputs" | "running" | "loop_budget" | "backdrop" | "filter" | "layers") && matches!(ui.elems[&id].kind, Kind::Shader { .. }) {
        shader_prop(lua, s, by, id, key, v, None)?;
        return Ok(false);
    }
    let ui = &mut s.ui;
    if matches!(key, "scroll" | "scroll_x" | "scroll_y" | "scroll_step" | "scroll_drag") {
        scroll_prop(ui, id, key, v, None)?;
        return Ok(false);
    }
    let e = ui.elems.get_mut(&id).unwrap();
    // visuals and states
    if set_visual(&mut e.base, key, v)? {
        // (it goes round no longer)
        e.loops.retain(|l| l.key != key);
        return Ok(true);
    }
    if POPUP.contains(&key) {
        let pointer = [(s.pointer.0 as f32) / ui.scale, (s.pointer.1 as f32) / ui.scale];
        return popup_prop(ui, id, key, v, pointer);
    }
    match key {
        "theme" => {
            let mut given = vec![];
            match v {
                Value::Nil => {}
                Value::Table(t) => {
                    for pair in t.pairs::<String, Value>() {
                        let (k, v) = pair?;
                        let c = color(&format!("theme.{k}"), &v)?.ok_or_else(|| mlua::Error::runtime("theme: a colour is missing"))?;
                        given.push((k, c));
                    }
                }
                _ => return err("theme is a table of colours: { text = \"#000000\", ... }"),
            }
            let raw = convert::from_lua(v)?;
            if v.is_nil() { e.raw.remove(key) } else { e.raw.insert(key.into(), raw) };
            // (without a transition of its own, each element in it moves as it does)
            let motion = ui.elems[&id].transitions.each.get("theme").copied().flatten();
            ui.set_scope(id, given, motion);
            return Ok(false);
        }
        "hover" => {
            e.hover = visual_table(key, v)?;
            ui.dirty_paint();
            return Ok(true);
        }
        "pressed" => {
            e.pressed = visual_table(key, v)?;
            return Ok(true);
        }
        "focused" => {
            e.focused = visual_table(key, v)?;
            return Ok(true);
        }
        "focusable" => {
            e.focusable = truthy(v);
            return Ok(false);
        }
        "focus_keys" => {
            e.focus_keys = match v {
                Value::Nil | Value::Boolean(false) => FocusKeys::default(),
                v => match word(key, v)?.as_str() {
                    "tab" => FocusKeys { tab: true, arrows: false },
                    "arrows" => FocusKeys { tab: false, arrows: true },
                    "both" => FocusKeys { tab: true, arrows: true },
                    o => return err(format!("focus_keys: \"{o}\" is not tab, arrows or both")),
                },
            };
            return Ok(false);
        }
        "cursor" => {
            e.cursor = match v {
                Value::Nil => matches!(e.kind, Kind::Input(_)).then_some(CursorIcon::Text),
                v => {
                    let w = word(key, v)?;
                    Some(w.parse().map_err(|_| mlua::Error::runtime(format!("cursor: \"{w}\" is not a pointer shape (they're named as in CSS: default, pointer, text, grab, ew-resize, ...)")))?)
                }
            };
            return Ok(false);
        }
        "cues" => {
            e.cues = crate::host::api::sounds::cues(v, &s.plugins[by].name)?;
            return Ok(false);
        }
        "transition" => {
            e.transitions = crate::ui::Transitions { amount: e.transitions.amount, ..transitions(v)? };
            return Ok(false);
        }
        // (shell.ui.motion, for this one)
        "motion" => {
            e.transitions.amount = match v {
                Value::Nil => None,
                v => Some(super::values::amount(v)?),
            };
            // (what goes round starts or stops)
            return Ok(true);
        }
        "fps" => {
            e.fps = if v.is_nil() { 0.0 } else { need_num(key, v)?.max(0.0) };
            return Ok(true);
        }
        "clip" => {
            e.clip = truthy(v);
            ui.set_style(id, |_| {});
            ui.dirty_paint();
            return Ok(false);
        }
        "push_subs" => {
            e.push_subs = truthy(v);
            ui.dirty_paint();
            return Ok(false);
        }
        "backdrop_blur" => {
            e.backdrop_blur = if v.is_nil() { 0.0 } else { need_num(key, v)?.max(0.0) };
            ui.dirty_paint();
            return Ok(false);
        }
        "origin" => {
            let (x, y) = if v.is_nil() { (0.5, 0.5) } else { pair(key, v)? };
            e.origin = [x, y];
            ui.dirty_paint();
            return Ok(false);
        }
        "blend" => {
            e.blend = match v {
                Value::Nil => None,
                v => {
                    let w = word(key, v)?;
                    if w == "normal" {
                        None
                    } else {
                        let names: Vec<&str> = Blend::NAMES.iter().map(|(n, _)| *n).collect();
                        Some(Blend::NAMES.iter().find(|(n, _)| *n == w).map(|(_, b)| *b).ok_or_else(|| {
                            mlua::Error::runtime(format!("blend: \"{w}\" is not normal, {}", names.join(", ")))
                        })?)
                    }
                }
            };
            ui.dirty_paint();
            return Ok(false);
        }
        "fade" => {
            let f = edges(key, v, 0.0f32, |k, v| need_num(k, v).map(|n| n.max(0.0)))?;
            e.fade = [f.top, f.right, f.bottom, f.left];
            ui.dirty_paint();
            return Ok(false);
        }
        "visible" => {
            let vis = !matches!(v, Value::Boolean(false));
            ui.set_visible(id, vis);
            return Ok(false);
        }
        "interactive" => {
            e.interactive = match v {
                Value::Nil => None,
                v => Some(truthy(v)),
            };
            return Ok(false);
        }
        "stagger" => {
            // seconds, or { each =, most = }
            e.stagger = match v {
                Value::Nil | Value::Boolean(false) => None,
                Value::Table(t) => {
                    for pair in t.pairs::<String, Value>() {
                        let (k, _) = pair?;
                        if k != "each" && k != "most" {
                            return err(format!("stagger.{k}: stagger is seconds, or {{ each =, most = }}"));
                        }
                    }
                    let most: Value = t.get("most")?;
                    let most = if most.is_nil() { f32::MAX } else { seconds("stagger.most", &most)? };
                    Some(Stagger::new(seconds("stagger.each", &t.get::<Value>("each")?)?, most))
                }
                v => Some(Stagger::new(seconds(key, v)?, f32::MAX)),
            };
            let raw = convert::from_lua(v)?;
            if v.is_nil() { e.raw.remove(key) } else { e.raw.insert(key.into(), raw) };
            return Ok(false);
        }
        "over" => {
            if ui.is_layer_root(id) || is_root || ui.popup(id).is_some() {
                return err("over: a popup, or a layer's root, can't lie over an element");
            }
            let over = match v {
                Value::Nil | Value::Boolean(false) => None,
                v => match get_el(v) {
                    Some(o) if o.id != id => Some(o.id),
                    _ => return err("over is another element (in the same box)"),
                },
            };
            ui.set_over(id, over);
            return Ok(false);
        }
        "name" => return err("name: an element gets its name when it's made"),
        _ => {}
    }
    // text and icons
    let mut glide = None;
    let changed = match (&mut e.kind, key) {
        (Kind::Text { spans: sp, .. }, "text") => {
            // (the same text again changes nothing)
            let new = spans(v)?;
            let changed = *sp != new;
            *sp = new;
            changed
        }
        (Kind::Text { .. }, "outline") => {
            e.outline = match v {
                Value::Nil | Value::Boolean(false) => None,
                Value::Table(t) => {
                    let w = need_num("outline.width", &t.get::<Value>("width")?)?;
                    let c = color("outline.color", &t.get::<Value>("color")?)?.ok_or_else(|| mlua::Error::runtime("outline needs color"))?;
                    Some((w.max(0.0), c))
                }
                _ => return err("outline is { width =, color = }, or false"),
            };
            ui.dirty_paint();
            return Ok(false);
        }
        (Kind::Text { style, .. }, _) => {
            let was = style.clone();
            if !text_style(style, key, v)? {
                match key {
                    "wrap" => style.wrap = truthy(v),
                    "strike" => style.strike = truthy(v),
                    "max_lines" => style.max_lines = if v.is_nil() { 0 } else { need_num(key, v)?.max(0.0) as u32 },
                    "ellipsis" => style.ellipsis = truthy(v),
                    "glide" => {
                        style.glide = match v {
                            Value::Nil | Value::Boolean(false) => Glide::No,
                            Value::Boolean(true) => Glide::Always,
                            v if word(key, v)? == "hover" => Glide::Hover,
                            _ => return err("glide is true, false or \"hover\" (while the pointer is on what it's in)"),
                        };
                        glide = Some(style.glide != Glide::No);
                        let raw = convert::from_lua(v)?;
                        if v.is_nil() { e.raw.remove(key) } else { e.raw.insert(key.into(), raw) };
                    }
                    _ => return unknown(lua, key),
                }
            }
            *style != was
        }
        (Kind::Input(i), _) => {
            let mut resized = false;
            match key {
                "text" => {
                    i.field.set(&if v.is_nil() { String::new() } else { v.to_string()? });
                    i.preedit = None;
                }
                "placeholder" => i.placeholder = if v.is_nil() { String::new() } else { v.to_string()? },
                "password" => i.field.password = truthy(v),
                "multiline" => {
                    i.field.set_multiline(truthy(v));
                    resized = true;
                }
                "max_length" => i.field.max = if v.is_nil() { None } else { Some(need_num(key, v)?.max(0.0) as usize) },
                "caret" => {
                    let at = i.field.at(need_num(key, v)?.max(0.0) as usize);
                    i.field.go(at, false);
                }
                "caret_color" => i.caret_color = color(key, v)?,
                "selection_color" => i.selection_color = color(key, v)?,
                "placeholder_color" => i.placeholder_color = color(key, v)?,
                _ => {
                    if !text_style(&mut i.style, key, v)? {
                        return unknown(lua, key);
                    }
                    resized = true;
                }
            }
            if resized {
                ui.content_changed(id);
            } else {
                ui.touch_input(id);
            }
            return Ok(false);
        }
        (Kind::Image { fit, align, sprite, .. }, _) => {
            match key {
                "part" | "slice" | "zoom" | "smooth" | "tint" => {
                    crate::host::api::ui::pictures::sprite_prop(sprite, key, v)?;
                    // (its own size can be another)
                    ui.content_changed(id);
                    return Ok(false);
                }
                "fit" => {
                    *fit = match word(key, v)?.as_str() {
                        "cover" => Fit::Cover,
                        "contain" => Fit::Contain,
                        "fill" => Fit::Fill,
                        "none" => Fit::None,
                        "scale_down" => Fit::ScaleDown,
                        "tile" => Fit::Tile,
                        o => return err(format!("fit: \"{o}\" is not cover, contain, fill, none, scale_down or tile")),
                    }
                }
                "focus" => {
                    let (x, y) = pair(key, v)?;
                    *align = [x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)];
                }
                _ => return unknown(lua, key),
            }
            ui.dirty_paint();
            return Ok(false);
        }
        (Kind::Shape { path, view_box, stroke: st, morph }, _) => {
            match key {
                "path" => {
                    *path = Arc::new(svg_path(key, v)?);
                    *morph = None;
                }
                "view_box" => match v {
                    Value::Table(t) if t.raw_len() == 4 => {
                        let mut b = [0.0f32; 4];
                        for (i, x) in b.iter_mut().enumerate() {
                            *x = need_num(key, &t.raw_get::<Value>(i + 1)?)?;
                        }
                        if b[2] <= 0.0 || b[3] <= 0.0 {
                            return err("view_box: width and height must be above 0");
                        }
                        *view_box = b;
                    }
                    _ => return err("view_box is { x, y, width, height }"),
                },
                "stroke" => {
                    *st = stroke(key, v)?;
                    ui.dirty_paint();
                    return Ok(false);
                }
                _ => return unknown(lua, key),
            }
            true
        }
        (Kind::Icon { name, size, family, tight, .. }, _) => {
            let was = (name.clone(), *size, family.clone(), *tight);
            match key {
                "icon" => *name = word(key, v)?,
                "size" => *size = need_num(key, v)?.max(1.0),
                "family" => *family = if v.is_nil() { None } else { Some(word(key, v)?) },
                "tight" => *tight = truthy(v),
                _ => return unknown(lua, key),
            }
            (name.clone(), *size, family.clone(), *tight) != was
        }
        _ => return unknown(lua, key),
    };
    if let Some(on) = glide {
        ui.set_glide(id, on);
    }
    if changed {
        ui.content_changed(id);
    }
    Ok(false)
}

/// the properties only popups have
pub(super) const POPUP: [&str; 9] = ["open", "at", "side", "at_gap", "edge_gap", "modal", "dismiss", "dim", "closed"];

pub(super) fn popup_prop(ui: &mut crate::ui::Ui, id: Id, key: &str, v: &Value, pointer: [f32; 2]) -> mlua::Result<bool> {
    let Some(p) = ui.popup_mut(id) else { return err(format!("{key}: only popups have this (shell.ui.popup)")) };
    let gap = |or: f32| if v.is_nil() { Ok(or) } else { need_num(key, v).map(|n| n.max(0.0)) };
    match key {
        "open" => {
            if truthy(v) {
                ui.open_popup(id, pointer).map_err(mlua::Error::runtime)?;
            } else {
                ui.close_popup(id, None);
            }
            return Ok(false);
        }
        "closed" => {
            let look = visual_table(key, v)?;
            if look.opacity.is_some_and(|o| o != 0.0) {
                return err("closed.opacity: a closed popup is always see-through (leave it out)");
            }
            p.closed = look;
            return Ok(true);
        }
        "at" => {
            p.at = match v {
                Value::Nil => At::Window,
                Value::String(_) => match word(key, v)?.as_str() {
                    "pointer" => At::Pointer,
                    o => return err(format!("at: \"{o}\" is not an element, \"pointer\" or {{ x, y }}")),
                },
                Value::Table(_) => {
                    let (x, y) = pair(key, v)?;
                    At::Point([x, y])
                }
                v => match get_el(v) {
                    Some(e) if e.id != id => At::Elem(e.id),
                    _ => return err("at: an element, \"pointer\", { x, y } in the window, or nil for the middle of it"),
                },
            }
        }
        "side" => {
            let w = if v.is_nil() { "bottom".into() } else { word(key, v)? };
            let (side, align) = w.split_once('-').unwrap_or((&w, "start"));
            let side = Side::NAMES.iter().find(|n| n.0 == side).map(|n| n.1);
            let align = ["start", "center", "end"].iter().position(|a| *a == align);
            let (Some(side), Some(align)) = (side, align) else {
                return err(format!("side: \"{w}\" is not top, right, bottom or left, with -center or -end if it isn't to start where the element does"));
            };
            (p.side, p.align) = (side, align as u8);
        }
        "at_gap" => p.at_gap = gap(0.0)?,
        "edge_gap" => p.edge_gap = gap(8.0)?,
        "modal" => p.modal = truthy(v),
        "dismiss" => {
            p.dismiss = match v {
                Value::Nil | Value::Boolean(true) => Dismiss::Yes,
                Value::Boolean(false) => Dismiss::No,
                v => match word(key, v)?.as_str() {
                    "through" => Dismiss::Through,
                    "escape" => Dismiss::Escape,
                    o => return err(format!("dismiss: \"{o}\" is not true, false, \"through\" or \"escape\"")),
                },
            }
        }
        _ => p.dim = if v.is_nil() { None } else { Some(ColorSpec::parse(&word(key, v)?).map_err(|m| mlua::Error::runtime(format!("dim: {m}")))?) },
    }
    // (its room goes by edge_gap; its place by the others)
    ui.set_style(id, |_| {});
    ui.dirty_layout();
    Ok(false)
}

pub(super) fn get_popup(lua: &Lua, p: &crate::ui::layout::popup::Popup, key: &str) -> mlua::Result<Value> {
    Ok(match key {
        "open" => Value::Boolean(p.open),
        "modal" => Value::Boolean(p.modal),
        "at_gap" => Value::Number(p.at_gap as f64),
        "edge_gap" => Value::Number(p.edge_gap as f64),
        "dismiss" => match p.dismiss {
            Dismiss::Yes => Value::Boolean(true),
            Dismiss::No => Value::Boolean(false),
            Dismiss::Through => Value::String(lua.create_string("through")?),
            Dismiss::Escape => Value::String(lua.create_string("escape")?),
        },
        "side" => Value::String(lua.create_string(format!("{}{}", p.side.name(), ["", "-center", "-end"][p.align as usize]))?),
        "placed" => Value::String(lua.create_string(p.placed.name())?),
        "dim" => p.dim.as_ref().map_or(Ok(Value::Nil), |c| lua.create_string(c.describe()).map(Value::String))?,
        _ => Value::Nil,
    })
}

/// how text looks, the same for texts and inputs; false if `key` isn't about that
pub(super) fn text_style(style: &mut TextStyle, key: &str, v: &Value) -> mlua::Result<bool> {
    match key {
        "size" => style.size = need_num(key, v)?.max(1.0),
        "weight" => style.weight = need_num(key, v)?.clamp(1.0, 1000.0) as u16,
        "family" => style.family = if v.is_nil() { None } else { Some(word(key, v)?) },
        "line_height" => style.line_height = need_num(key, v)?.max(0.5),
        "tabular" => style.tabular = truthy(v),
        "text_align" => {
            style.align = match word(key, v)?.as_str() {
                "start" => 0,
                "center" => 1,
                "end" => 2,
                o => return err(format!("text_align: \"{o}\" is not start, center or end")),
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// a scrolling box's properties; `motion` (from animate) overrides its transition
pub(super) fn scroll_prop(ui: &mut crate::ui::Ui, id: Id, key: &str, v: &Value, motion: Option<Option<Motion>>) -> mlua::Result<()> {
    if id == ui.root || !matches!(ui.elems[&id].kind, Kind::Box) {
        return err(format!("{key}: only boxes scroll"));
    }
    if key == "scroll" {
        let axes = match v {
            Value::Nil | Value::Boolean(false) => [false, false],
            v => match word(key, v)?.as_str() {
                "x" => [true, false],
                "y" => [false, true],
                "both" => [true, true],
                o => return err(format!("scroll: \"{o}\" is not x, y or both")),
            },
        };
        ui.set_scroll(id, axes);
        return Ok(());
    }
    let Some(s) = ui.elems.get_mut(&id).and_then(|e| e.scroll.as_mut()) else {
        return err(format!("{key}: this box doesn't scroll (set scroll to \"x\", \"y\" or \"both\" first)"));
    };
    match key {
        "scroll_step" => s.step = if v.is_nil() { crate::ui::SCROLL_STEP } else { need_num(key, v)?.max(0.0) },
        "scroll_drag" => s.drag = truthy(v),
        _ => {
            let axis = (key == "scroll_y") as usize;
            if !s.axes[axis] {
                return err(format!("{key}: this box doesn't scroll that way"));
            }
            let mut to = s.to;
            to[axis] = need_num(key, v)?;
            ui.scroll_to(id, to, motion);
        }
    }
    Ok(())
}

pub(super) fn unknown<T>(_lua: &Lua, key: &str) -> mlua::Result<T> {
    err(format!("elements have no property \"{key}\""))
}

/// sets properties from a table, then children and parent; `instant` skips transitions
pub(super) fn apply(lua: &Lua, this: &El, t: &Table, instant: bool) -> mlua::Result<()> {
    let mut later: Vec<(String, Value)> = vec![];
    let mut visual = false;
    {
        let mut s = this.st.borrow_mut();
        // (its name before anything else: what there is for that name lies over the rest)
        if let (true, Some(n)) = (instant, t.get::<Option<String>>("name")?) {
            crate::host::api::ui::styles::name(lua, &mut s, this.id, &n)?;
            visual = true;
        }
        // (transitions first, so the other changes in the same table use them)
        for k in ["transition", "motion"] {
            let Some(tv) = t.get::<Option<Value>>(k)? else { continue };
            set_prop(lua, &mut s, this.plugin, this.id, k, &tv)?;
        }
        // (before where it's scrolled to)
        if let Some(v) = t.get::<Option<Value>>("scroll")? {
            set_prop(lua, &mut s, this.plugin, this.id, "scroll", &v)?;
        }
        // (a shader's code before its params, which are checked against it)
        for k in ["source", "code"] {
            if let Some(v) = t.get::<Option<Value>>(k)? {
                if matches!(s.ui.elems.get(&this.id).map(|e| &e.kind), Some(Kind::Shader { .. })) {
                    set_prop(lua, &mut s, this.plugin, this.id, k, &v)?;
                }
            }
        }
        // (whether an input takes several lines before its text, and that before its caret)
        if let (Some(v), Some(_)) = (t.get::<Option<Value>>("multiline")?, s.ui.input(this.id)) {
            set_prop(lua, &mut s, this.plugin, this.id, "multiline", &v)?;
        }
        if let (Some(v), Some(_)) = (t.get::<Option<Value>>("text")?, s.ui.input(this.id)) {
            set_prop(lua, &mut s, this.plugin, this.id, "text", &v)?;
        }
        if let Some(v) = t.get::<Option<Value>>("stagger")? {
            set_prop(lua, &mut s, this.plugin, this.id, "stagger", &v)?;
        }
        let shader = matches!(s.ui.elems.get(&this.id).map(|e| &e.kind), Some(Kind::Shader { .. }));
        for pair in t.pairs::<String, Value>() {
            let (k, v) = pair?;
            match k.as_str() {
                "source" | "code" if shader => {}
                "scroll" => {}
                // (what's in it goes by this as it's put in)
                "stagger" => {}
                "name" if instant => {}
                "parent" | "children" | "from" | "transition" | "motion" | "open" => later.push((k, v)),
                _ => visual |= set_prop(lua, &mut s, this.plugin, this.id, &k, &v)?,
            }
        }
        if visual {
            s.ui.update_visual(this.id, instant);
        }
    }
    let (mut from, mut open) = (None, None);
    for (k, v) in later {
        match k.as_str() {
            "children" => {
                let Value::Table(list) = v else { return err("children must be a list of elements") };
                for c in list.sequence_values::<Value>() {
                    let c = c?;
                    // (`cond and el`: false leaves it out; a nil ends the list, as Lua counts it)
                    if c == Value::Boolean(false) {
                        continue;
                    }
                    let Some(ch) = get_el(&c) else { return err("children must be a list of elements") };
                    this.st.borrow_mut().ui.adopt(this.id, ch.id, None).map_err(mlua::Error::runtime)?;
                }
            }
            "parent" => set_parent(this, &v)?,
            "from" => from = Some(visual_table("from", &v)?),
            "open" => open = Some(v),
            _ => {}
        }
    }
    if let Some(f) = from {
        // starts at `from` and moves to its real values with its transitions
        let mut s = this.st.borrow_mut();
        let Some(e) = s.ui.elems.get_mut(&this.id) else { return Ok(()) };
        let real = e.base.clone();
        let mut start = real.clone();
        macro_rules! m { ($($f:ident),*) => { $( if f.$f.is_some() { start.$f = f.$f.clone(); } )* }; }
        m!(opacity, fill, border_color, color, radius, offset_x, offset_y, scale, rotate);
        start.size = f.size;
        e.base = start;
        // (it's on its way from there: what styles work out goes along)
        if let Some(own) = &mut e.own {
            own.new = false;
        }
        s.ui.update_visual(this.id, true);
        s.ui.elems.get_mut(&this.id).unwrap().base = real;
        s.ui.update_visual(this.id, false);
        s.ui.comes_in(this.id);
    }
    // (a popup opens once it's whole)
    if let Some(v) = open {
        set_prop(lua, &mut this.st.borrow_mut(), this.plugin, this.id, "open", &v)?;
    }
    Ok(())
}

pub(super) fn set_parent(this: &El, v: &Value) -> mlua::Result<()> {
    let mut s = this.st.borrow_mut();
    match v {
        Value::Nil => {
            // (out of the tree: kept, but not drawn, until it's put back)
            let id = this.id;
            if id == s.ui.root {
                return err("a window's root can't be moved");
            }
            if s.ui.is_layer_root(id) {
                return err("a layer's root can't be moved (layer:remove() takes the layer away)");
            }
            s.ui.take_out(id);
            Ok(())
        }
        v => {
            // (a layer stands for its root)
            let root = match v {
                Value::Table(t) => match t.raw_get::<Value>("root")? {
                    Value::Nil if t.contains_key("owner")? => return err("parent: mps's own layers can't be drawn in"),
                    r => Some(r),
                },
                _ => None,
            };
            let Some(p) = get_el(root.as_ref().unwrap_or(v)) else { return err("parent must be an element or a layer") };
            s.ui.adopt(p.id, this.id, None).map_err(mlua::Error::runtime)
        }
    }
}
