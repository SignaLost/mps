//! Property values from Lua and back: lengths, edges, alignment, colours, fills, shadows, strokes, motions, visuals, text spans.

use crate::host::api::ui::{err, need_num, num, seconds};
use crate::ui::look::anim::{Ease, Motion};
use crate::ui::text::Span;
use crate::ui::{ColorSpec, FillSpec, GradientKind, GradientSpec, ShadowSpec, StrokeSpec, Transitions, VISUAL, Visual};
use mlua::{Lua, Table, Value};
use taffy::prelude::*;
use vello_common::kurbo::BezPath;

pub(super) enum Len {
    Px(f32),
    Pct(f32),
    Auto,
}

pub(super) fn len(key: &str, v: &Value) -> mlua::Result<Len> {
    if let Some(n) = num(v) {
        return Ok(Len::Px(n as f32));
    }
    match v {
        Value::Nil => Ok(Len::Auto),
        Value::String(s) => {
            let s = s.to_str()?.to_string();
            if s == "auto" {
                return Ok(Len::Auto);
            }
            if let Some(p) = s.strip_suffix('%') {
                if let Ok(p) = p.trim().parse::<f32>() {
                    return Ok(Len::Pct(p / 100.0));
                }
            }
            err(format!("{key}: \"{s}\" is not a size (a number, \"50%\" or \"auto\")"))
        }
        _ => err(format!("{key} must be a number, a percentage like \"50%\", or \"auto\"")),
    }
}

pub(super) fn dim(key: &str, v: &Value) -> mlua::Result<Dimension> {
    Ok(match len(key, v)? {
        Len::Px(p) => Dimension::length(p),
        Len::Pct(p) => Dimension::percent(p),
        Len::Auto => Dimension::auto(),
    })
}

pub(super) fn lpa(key: &str, v: &Value) -> mlua::Result<LengthPercentageAuto> {
    Ok(match len(key, v)? {
        Len::Px(p) => LengthPercentageAuto::length(p),
        Len::Pct(p) => LengthPercentageAuto::percent(p),
        Len::Auto => LengthPercentageAuto::auto(),
    })
}

pub(super) fn lp(key: &str, v: &Value) -> mlua::Result<LengthPercentage> {
    Ok(match len(key, v)? {
        Len::Px(p) => LengthPercentage::length(p),
        Len::Pct(p) => LengthPercentage::percent(p),
        Len::Auto => LengthPercentage::length(0.0),
    })
}

/// 8, { 4, 8 } (vertical, horizontal), { 1, 2, 3, 4 } (top, right, bottom, left), or
/// { top = .., left = .. }
pub(super) fn edges<T: Copy>(key: &str, v: &Value, zero: T, one: impl Fn(&str, &Value) -> mlua::Result<T>) -> mlua::Result<taffy::Rect<T>> {
    match v {
        Value::Table(t) => {
            let n = t.raw_len();
            let g = |i: usize| -> mlua::Result<T> { one(key, &t.raw_get::<Value>(i)?) };
            if n == 0 {
                let f = |k: &str| -> mlua::Result<T> {
                    let v: Value = t.get(k)?;
                    if v.is_nil() {
                        Ok(zero)
                    } else {
                        one(key, &v)
                    }
                };
                return Ok(taffy::Rect { top: f("top")?, right: f("right")?, bottom: f("bottom")?, left: f("left")? });
            }
            Ok(match n {
                1 => {
                    let a = g(1)?;
                    taffy::Rect { top: a, right: a, bottom: a, left: a }
                }
                2 => {
                    let (a, b) = (g(1)?, g(2)?);
                    taffy::Rect { top: a, right: b, bottom: a, left: b }
                }
                4 => taffy::Rect { top: g(1)?, right: g(2)?, bottom: g(3)?, left: g(4)? },
                _ => return err(format!("{key} takes 1, 2 or 4 numbers")),
            })
        }
        Value::Nil => Ok(taffy::Rect { top: zero, right: zero, bottom: zero, left: zero }),
        _ => {
            let a = one(key, v)?;
            Ok(taffy::Rect { top: a, right: a, bottom: a, left: a })
        }
    }
}

pub(super) fn word(key: &str, v: &Value) -> mlua::Result<String> {
    match v {
        Value::String(s) => Ok(s.to_str()?.to_string()),
        _ => err(format!("{key} must be a string")),
    }
}

pub(super) fn align_items(key: &str, v: &Value) -> mlua::Result<AlignItems> {
    Ok(match word(key, v)?.as_str() {
        "start" => AlignItems::FLEX_START,
        "end" => AlignItems::FLEX_END,
        "center" => AlignItems::CENTER,
        "stretch" => AlignItems::STRETCH,
        "baseline" => AlignItems::BASELINE,
        o => return err(format!("{key}: \"{o}\" is not one of start, center, end, stretch, baseline")),
    })
}

pub(super) fn justify(key: &str, v: &Value) -> mlua::Result<JustifyContent> {
    Ok(match word(key, v)?.as_str() {
        "start" => JustifyContent::FLEX_START,
        "end" => JustifyContent::FLEX_END,
        "center" => JustifyContent::CENTER,
        "stretch" => JustifyContent::STRETCH,
        "between" => JustifyContent::SPACE_BETWEEN,
        "around" => JustifyContent::SPACE_AROUND,
        "evenly" => JustifyContent::SPACE_EVENLY,
        o => return err(format!("{key}: \"{o}\" is not one of start, center, end, between, around, evenly, stretch")),
    })
}

pub fn color(key: &str, v: &Value) -> mlua::Result<Option<ColorSpec>> {
    match v {
        Value::Nil => Ok(None),
        Value::String(s) => ColorSpec::parse(&s.to_str()?).map(Some).map_err(|e| mlua::Error::runtime(format!("{key}: {e}"))),
        _ => err(format!("{key} must be a colour string (\"#rrggbb\", \"#rrggbbaa\" or a theme colour's name)")),
    }
}

/// a colour, or a gradient:
/// { linear = 90, stops = { { 0, "#000" }, { 1, "#0000" } } } (degrees: 0 up, 90 right)
/// { radial = { 0.5, 0.5 }, radius = 0.7, stops = ... } (centre in fractions of the box)
/// { sweep = { 0.5, 0.5 }, start = 0, stops = ... }
pub(super) fn fill(key: &str, v: &Value) -> mlua::Result<Option<FillSpec>> {
    let Value::Table(t) = v else { return Ok(color(key, v)?.map(FillSpec::Color)) };
    for pair in t.pairs::<String, Value>() {
        let (k, _) = pair?;
        if !["linear", "radial", "sweep", "radius", "start", "stops"].contains(&k.as_str()) {
            return err(format!("{key}.{k}: a gradient takes linear, radial or sweep, with stops (and radius for radial, start for sweep)"));
        }
    }
    let centre = |v: Value, what: &str| -> mlua::Result<(f32, f32)> {
        let (x, y) = pair(&format!("{key}.{what}"), &v)?;
        Ok((x, y))
    };
    let lin: Value = t.get("linear")?;
    let rad: Value = t.get("radial")?;
    let swp: Value = t.get("sweep")?;
    let kind = match (lin.is_nil(), rad.is_nil(), swp.is_nil()) {
        (false, true, true) => GradientKind::Linear { angle: need_num(&format!("{key}.linear"), &lin)? },
        (true, false, true) => {
            let (cx, cy) = centre(rad, "radial")?;
            GradientKind::Radial { cx, cy, radius: need_num(&format!("{key}.radius"), &t.get::<Value>("radius")?)? }
        }
        (true, true, false) => {
            let (cx, cy) = centre(swp, "sweep")?;
            GradientKind::Sweep { cx, cy, start: t.get::<Option<Value>>("start")?.map_or(Ok(0.0), |v| need_num(&format!("{key}.start"), &v))? }
        }
        _ => return err(format!("{key}: a gradient is exactly one of linear, radial or sweep")),
    };
    let Value::Table(list) = t.get::<Value>("stops")? else { return err(format!("{key}.stops: a list of {{ offset, colour }}")) };
    let mut stops = vec![];
    for item in list.sequence_values::<Table>() {
        let item = item.map_err(|_| mlua::Error::runtime(format!("{key}.stops: each stop is {{ offset 0 to 1, colour }}")))?;
        let o = need_num(&format!("{key}.stops"), &item.raw_get::<Value>(1)?)?;
        let c = color(&format!("{key}.stops"), &item.raw_get::<Value>(2)?)?.ok_or_else(|| mlua::Error::runtime(format!("{key}.stops: each stop needs a colour")))?;
        stops.push((o.clamp(0.0, 1.0), c));
    }
    if stops.len() < 2 {
        return err(format!("{key}.stops: a gradient needs at least two stops"));
    }
    Ok(Some(FillSpec::Gradient(GradientSpec { kind, stops })))
}

/// { x =, y =, blur =, spread =, color = }, what's left out 0 (but the colour); nil or false: none
pub(super) fn shadow(key: &str, v: &Value) -> mlua::Result<Option<ShadowSpec>> {
    let t = match v {
        Value::Nil | Value::Boolean(false) => return Ok(None),
        Value::Table(t) => t,
        _ => return err(format!("{key} is {{ x =, y =, blur =, spread =, color = }}, or false")),
    };
    for pair in t.pairs::<String, Value>() {
        let (k, _) = pair?;
        if !["x", "y", "blur", "spread", "color"].contains(&k.as_str()) {
            return err(format!("{key}.{k}: a shadow takes x, y, blur, spread and color"));
        }
    }
    let num = |k: &str| -> mlua::Result<f32> {
        let v: Value = t.get(k)?;
        if v.is_nil() {
            return Ok(0.0);
        }
        need_num(&format!("{key}.{k}"), &v)
    };
    let c = color(&format!("{key}.color"), &t.get::<Value>("color")?)?.ok_or_else(|| mlua::Error::runtime(format!("{key} needs color")))?;
    Ok(Some(ShadowSpec { x: num("x")?, y: num("y")?, blur: num("blur")?.max(0.0), spread: num("spread")?, color: c }))
}

/// (cap and join as in SVG if left out: the first)
/// { width =, color =, cap = "butt" | "round" | "square", join = "miter" | "round" | "bevel", dash = { on, off, ... } }
pub(super) fn stroke(key: &str, v: &Value) -> mlua::Result<Option<StrokeSpec>> {
    let t = match v {
        Value::Nil | Value::Boolean(false) => return Ok(None),
        Value::Table(t) => t,
        _ => return err(format!("{key} is {{ width =, color =, cap =, join = }} (dash optional), or false")),
    };
    for pair in t.pairs::<String, Value>() {
        let (k, _) = pair?;
        if !["width", "color", "cap", "join", "dash"].contains(&k.as_str()) {
            return err(format!("{key}.{k}: a stroke takes width, color, cap, join and dash"));
        }
    }
    let width = need_num(&format!("{key}.width"), &t.get::<Value>("width")?)?;
    let c = color(&format!("{key}.color"), &t.get::<Value>("color")?)?.ok_or_else(|| mlua::Error::runtime(format!("{key} needs color")))?;
    let or = |k: &str, default: &str| -> mlua::Result<String> {
        let v: Value = t.get(k)?;
        if v.is_nil() { Ok(default.into()) } else { word(&format!("{key}.{k}"), &v) }
    };
    let cap = match or("cap", "butt")?.as_str() {
        "butt" => 0,
        "round" => 1,
        "square" => 2,
        o => return err(format!("{key}.cap: \"{o}\" is not butt, round or square")),
    };
    let join = match or("join", "miter")?.as_str() {
        "miter" => 0,
        "round" => 1,
        "bevel" => 2,
        o => return err(format!("{key}.join: \"{o}\" is not miter, round or bevel")),
    };
    let mut dash = vec![];
    if let Some(d) = t.get::<Option<Table>>("dash")? {
        for x in d.sequence_values::<f32>() {
            dash.push(x?.max(0.0));
        }
    }
    Ok(Some(StrokeSpec { width: width.max(0.0), color: c, cap, join, dash }))
}

/// { x, y }
pub(super) fn pair(key: &str, v: &Value) -> mlua::Result<(f32, f32)> {
    match v {
        Value::Table(t) if t.raw_len() == 2 => Ok((need_num(key, &t.raw_get::<Value>(1)?)?, need_num(key, &t.raw_get::<Value>(2)?)?)),
        _ => err(format!("{key} is a pair of numbers, {{ x, y }}")),
    }
}

pub(super) fn svg_path(key: &str, v: &Value) -> mlua::Result<BezPath> {
    let d = word(key, v)?;
    BezPath::from_svg(&d).map_err(|e| mlua::Error::runtime(format!("{key}: not SVG path data ({e:?})")))
}

/// "full", "less" or "none"
pub(super) fn amount(v: &Value) -> mlua::Result<crate::ui::look::anim::Amount> {
    use crate::ui::look::anim::Amount;
    let w = word("motion", v)?;
    Amount::NAMES.iter().find(|n| n.0 == w).map(|n| n.1).ok_or_else(|| mlua::Error::runtime(format!("motion is full, less or none, not \"{w}\"")))
}

pub(super) fn motion(key: &str, v: &Value) -> mlua::Result<Option<Motion>> {
    if num(v).is_some() {
        let d = seconds(key, v)?;
        return Ok(if d <= 0.0 { None } else { Some(Motion::Ease { duration: d, ease: Ease::Out, delay: 0.0 }) });
    }
    match v {
        Value::Nil | Value::Boolean(false) => Ok(None),
        Value::Table(t) => {
            for pair in t.pairs::<Value, Value>() {
                let (k, _) = pair?;
                let k = k.to_string()?;
                if !["duration", "ease", "spring", "bounce", "delay"].contains(&k.as_str()) {
                    return err(format!("{key}.{k}: a transition has duration and ease, or spring and bounce (and a delay)"));
                }
            }
            let dl: Value = t.get("delay")?;
            let delay = if dl.is_nil() { 0.0 } else { seconds(&format!("{key}.delay"), &dl)? };
            let spring: Value = t.get("spring")?;
            if !spring.is_nil() {
                let d = seconds(&format!("{key}.spring"), &spring)?;
                let b: Value = t.get("bounce")?;
                let bounce = if b.is_nil() { 0.0 } else { seconds(&format!("{key}.bounce"), &b)?.min(0.9) };
                return Ok(Some(Motion::Spring { duration: d, bounce, delay }));
            }
            let dv: Value = t.get("duration")?;
            let d = if dv.is_nil() && delay > 0.0 { 0.0 } else { seconds(&format!("{key}.duration"), &dv)? };
            let e: Value = t.get("ease")?;
            let ease = if e.is_nil() {
                Ease::Out
            } else {
                let w = word(key, &e)?;
                Ease::parse(&w).ok_or_else(|| mlua::Error::runtime(format!("{key}.ease: \"{w}\" is not one of linear, in, out, in_out")))?
            };
            // (none, but after a while: a change that waits)
            Ok(if d <= 0.0 && delay <= 0.0 { None } else { Some(Motion::Ease { duration: d.max(0.0), ease, delay }) })
        }
        _ => err(format!("{key}: a transition is seconds, {{ duration =, ease = }}, or {{ spring =, bounce = }}")),
    }
}

pub(super) fn is_motion_table(t: &Table) -> mlua::Result<bool> {
    for k in ["duration", "spring", "ease", "bounce", "delay"] {
        if !t.get::<Value>(k)?.is_nil() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn transitions(v: &Value) -> mlua::Result<Transitions> {
    let mut tr = Transitions::default();
    match v {
        Value::Table(t) if !is_motion_table(t)? => {
            for pair in t.pairs::<String, Value>() {
                let (k, v) = pair?;
                let m = motion(&format!("transition.{k}"), &v)?;
                if k == "all" {
                    tr.all = m;
                } else if VISUAL.contains(&k.as_str()) || ["params", "scroll", "inset", "place", "theme"].contains(&k.as_str()) || crate::ui::look::size::INSETS.contains(&k.as_str()) {
                    // (params: a shader's; scroll: both of a box's scroll_x and scroll_y; inset:
                    // all four of left, right, top and bottom; place: where the layout has it; theme: the colours
                    // of its own)
                    tr.each.insert(k, m);
                } else {
                    return err(format!("transition.{k}: only these change smoothly: {}, left, right, top, bottom (inset: all four), place, scroll, theme, and a shader's params", VISUAL.join(", ")));
                }
            }
        }
        _ => tr.all = motion("transition", v)?,
    }
    Ok(tr)
}

/// sets one visual property; false if `key` isn't one
pub(super) fn set_visual(vis: &mut Visual, key: &str, v: &Value) -> mlua::Result<bool> {
    let n = |v: &Value| -> mlua::Result<Option<f32>> { if v.is_nil() { Ok(None) } else { need_num(key, v).map(Some) } };
    let size = |v: &Value| -> mlua::Result<Option<Dimension>> { if v.is_nil() { Ok(None) } else { dim(key, v).map(Some) } };
    match key {
        "width" => vis.size[0] = size(v)?,
        "height" => vis.size[1] = size(v)?,
        "opacity" => vis.opacity = n(v)?,
        "fill" => vis.fill = fill(key, v)?,
        "shadow" => vis.shadow = shadow(key, v)?,
        "blur" => {
            vis.blur = match v {
                Value::Nil => None,
                Value::Table(t) => {
                    for pair in t.pairs::<String, Value>() {
                        let (k, _) = pair?;
                        if k != "x" && k != "y" {
                            return err(format!("blur.{k}: blur is a number, or {{ x =, y = }}"));
                        }
                    }
                    Some([need_num("blur.x", &t.get::<Value>("x")?)?, need_num("blur.y", &t.get::<Value>("y")?)?])
                }
                v => {
                    let b = need_num(key, v)?;
                    Some([b, b])
                }
            }
        }
        "drop_shadow" => {
            vis.drop_shadow = shadow(key, v)?;
            if let Some(d) = &vis.drop_shadow {
                if d.spread != 0.0 {
                    return err("drop_shadow: spread isn't possible for a shadow shaped like the content; write spread = 0");
                }
            }
        }
        "border_color" => vis.border_color = color(key, v)?,
        "color" => vis.color = color(key, v)?,
        "radius" => {
            vis.radius = match v {
                Value::Table(t) => {
                    if t.raw_len() != 4 {
                        return err("radius is a number, or one for each corner: { top left, top right, bottom right, bottom left }");
                    }
                    let mut r = [0.0; 4];
                    for (i, x) in r.iter_mut().enumerate() {
                        *x = need_num("radius", &t.raw_get(i + 1)?)?;
                    }
                    Some(r)
                }
                v => n(v)?.map(|r| [r; 4]),
            }
        }
        "offset_x" => vis.offset_x = n(v)?,
        "offset_y" => vis.offset_y = n(v)?,
        "scale" => {
            vis.scale = match v {
                Value::Nil => None,
                Value::Table(t) => {
                    let mut s = [1.0, 1.0];
                    for pair in t.pairs::<Value, Value>() {
                        let (k, v) = pair?;
                        match ["x", "y"].iter().position(|n| k.as_string().is_some_and(|k| k == n)) {
                            Some(i) => s[i] = need_num("scale", &v)?,
                            None => return err("scale is a number, or { x =, y = }"),
                        }
                    }
                    Some(s)
                }
                v => {
                    let s = need_num(key, v)?;
                    Some([s, s])
                }
            }
        }
        "rotate" => vis.rotate = n(v)?,
        "underline" => {
            vis.underline = match v {
                Value::Boolean(b) => Some(*b as u8 as f32),
                Value::Nil => None,
                v => Some(num(v).ok_or_else(|| mlua::Error::runtime("underline is true, false, or how much of it is there, from 0 to 1"))?.clamp(0.0, 1.0) as f32),
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub(super) fn visual_table(key: &str, v: &Value) -> mlua::Result<Visual> {
    let mut vis = Visual::default();
    match v {
        Value::Nil => {}
        Value::Table(t) => {
            for pair in t.pairs::<String, Value>() {
                let (k, v) = pair?;
                if !set_visual(&mut vis, &k, &v)? {
                    return err(format!("{key}.{k}: a state can change only {}", VISUAL.join(", ")));
                }
            }
        }
        _ => return err(format!("{key} must be a table of properties")),
    }
    Ok(vis)
}

pub(crate) fn get_visual(lua: &Lua, vis: &Visual, key: &str) -> mlua::Result<Value> {
    let n = |v: Option<f32>, d: f32| Value::Number(v.unwrap_or(d) as f64);
    let c = |v: &Option<ColorSpec>| -> mlua::Result<Value> {
        Ok(match v {
            Some(c) => Value::String(lua.create_string(c.describe())?),
            None => Value::Nil,
        })
    };
    Ok(match key {
        "opacity" => n(vis.opacity, 1.0),
        "fill" => match &vis.fill {
            None => Value::Nil,
            Some(FillSpec::Color(col)) => Value::String(lua.create_string(col.describe())?),
            Some(FillSpec::Gradient(g)) => {
                let t = lua.create_table()?;
                match g.kind {
                    GradientKind::Linear { angle } => t.set("linear", angle)?,
                    GradientKind::Radial { cx, cy, radius } => {
                        t.set("radial", vec![cx, cy])?;
                        t.set("radius", radius)?;
                    }
                    GradientKind::Sweep { cx, cy, start } => {
                        t.set("sweep", vec![cx, cy])?;
                        t.set("start", start)?;
                    }
                }
                let stops = lua.create_table()?;
                for (i, (o, col)) in g.stops.iter().enumerate() {
                    let st = lua.create_table()?;
                    st.raw_set(1, *o)?;
                    st.raw_set(2, col.describe())?;
                    stops.raw_set(i + 1, st)?;
                }
                t.set("stops", stops)?;
                Value::Table(t)
            }
        },
        "shadow" => match &vis.shadow {
            None => Value::Nil,
            Some(sh) => {
                let t = lua.create_table()?;
                t.set("x", sh.x)?;
                t.set("y", sh.y)?;
                t.set("blur", sh.blur)?;
                t.set("spread", sh.spread)?;
                t.set("color", sh.color.describe())?;
                Value::Table(t)
            }
        },
        "blur" => match vis.blur {
            None => Value::Number(0.0),
            Some([x, y]) if x == y => Value::Number(x as f64),
            Some([x, y]) => {
                let t = lua.create_table()?;
                t.set("x", x)?;
                t.set("y", y)?;
                Value::Table(t)
            }
        },
        "drop_shadow" => match &vis.drop_shadow {
            None => Value::Nil,
            Some(sh) => {
                let t = lua.create_table()?;
                t.set("x", sh.x)?;
                t.set("y", sh.y)?;
                t.set("blur", sh.blur)?;
                t.set("spread", sh.spread)?;
                t.set("color", sh.color.describe())?;
                Value::Table(t)
            }
        },
        "border_color" => c(&vis.border_color)?,
        "color" => c(&vis.color)?,
        "radius" => match vis.radius.unwrap_or([0.0; 4]) {
            [a, b, c, d] if a == b && b == c && c == d => Value::Number(a as f64),
            each => Value::Table(lua.create_sequence_from(each)?),
        },
        "offset_x" => n(vis.offset_x, 0.0),
        "offset_y" => n(vis.offset_y, 0.0),
        "underline" => match vis.underline.unwrap_or(0.0) {
            0.0 => Value::Boolean(false),
            1.0 => Value::Boolean(true),
            u => Value::Number(u as f64),
        },
        "scale" => match vis.scale {
            None => Value::Number(1.0),
            Some([x, y]) if x == y => Value::Number(x as f64),
            Some([x, y]) => {
                let t = lua.create_table()?;
                t.set("x", x)?;
                t.set("y", y)?;
                Value::Table(t)
            }
        },
        "rotate" => n(vis.rotate, 0.0),
        _ => Value::Nil,
    })
}

pub(super) fn spans(v: &Value) -> mlua::Result<Vec<Span>> {
    let one = |text: String| Span { text, family: None, weight: 0, size: None, color: None, opacity: 1.0, underline: None, strike: None };
    match v {
        Value::Nil => Ok(vec![]),
        Value::String(s) => Ok(vec![one(s.to_str()?.to_string())]),
        Value::Integer(_) | Value::Number(_) => Ok(vec![one(v.to_string()?)]),
        Value::Table(t) => {
            let mut out = vec![];
            for item in t.sequence_values::<Value>() {
                match item? {
                    Value::Table(p) => {
                        let mut s = one(p.get::<Option<String>>("text")?.unwrap_or_default());
                        s.family = p.get("family")?;
                        s.weight = p.get::<Option<u16>>("weight")?.unwrap_or(0);
                        s.size = p.get("size")?;
                        s.color = color("text color", &p.get::<Value>("color")?)?;
                        s.opacity = p.get::<Option<f32>>("opacity")?.unwrap_or(1.0);
                        s.underline = p.get("underline")?;
                        s.strike = p.get("strike")?;
                        out.push(s);
                    }
                    other => out.push(one(other.to_string()?)),
                }
            }
            Ok(out)
        }
        _ => err("text is a string, or a list of strings and { text =, color =, weight =, size =, family =, opacity = } pieces"),
    }
}
