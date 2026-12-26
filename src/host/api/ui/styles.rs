//! Names and styles: a plugin names parts of its interface, others find them by that name
//! (ui.find) and change how they look (ui.style). A style lies over what an element was given:
//! that is kept in `Own`, and is there again once the style goes. A style's value can be a
//! function of what would be there without it; `settle` calls those before a frame is made.

use crate::host::api::{handle, St};
use crate::host::api::player::convert;
use crate::host::api::ui::{default_of, el, get_visual, num, put_prop};
use crate::host::{log, State};
use crate::mpv::PVal;
use crate::ui::look::anim::Motion;
use crate::ui::{Elem, Id, Visual, VISUAL};
use mlua::{Function, Lua, Table, Value};

/// what `plugin` wants the elements called `name` ("base:controls") to look like
pub struct Style {
    plugin: usize,
    name: String,
    priority: i64,
    props: Vec<(String, Look)>,
}

#[derive(Clone)]
enum Look {
    Is(PVal),
    /// works it out from what would be there without it
    From(Function),
}

/// who wants to hear of elements called `name`
pub struct Finder {
    pub id: u64,
    pub plugin: usize,
    pub name: String,
    /// elements from this one on are new to it
    since: Id,
    pub func: Function,
}

/// what a style can change, besides `VISUAL`: how things look and where they are, not what
/// they show or do
const LOOKS: [&str; 73] = [
    "theme", "strike", "tight",
    "min_width", "min_height", "max_width", "max_height", "grow", "shrink", "basis", "aspect_ratio", "direction", "flex_wrap", "align", "self_align", "justify",
    "gap", "column_gap", "row_gap", "padding", "margin", "position", "left", "right", "top", "bottom", "inset", "border", "hover", "pressed", "focused",
    "transition", "motion", "fps", "clip", "push_subs", "backdrop_blur", "origin", "blend", "fade", "visible", "interactive", "cursor", "cues", "size", "weight", "family",
    "line_height", "tabular", "text_align", "wrap", "max_lines", "ellipsis", "glide", "stagger", "outline", "icon", "fit", "focus", "part", "slice", "zoom", "smooth", "tint", "stroke", "caret_color", "selection_color",
    "placeholder_color", "side", "at_gap", "edge_gap", "dim", "closed",
];

fn is_look(key: &str) -> bool {
    VISUAL.contains(&key) || LOOKS.contains(&key)
}

/// `inset` sets four others at once, `gap` two
fn parts(key: &str) -> &'static [&'static str] {
    match key {
        "inset" => &["left", "right", "top", "bottom"],
        "gap" => &["column_gap", "row_gap"],
        _ => &[],
    }
}
fn whole(key: &str) -> Option<&'static str> {
    ["inset", "gap"].into_iter().find(|w| parts(w).contains(&key))
}

pub fn good_name(n: &str) -> bool {
    !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
}

/// "base:controls", or "controls" of one's own: whose it is, its short and its full name
pub fn full_name(st: &St, plugin: usize, given: &str) -> Result<(usize, String, String), String> {
    let (owner, short) = match given.split_once(':') {
        Some((p, n)) => (crate::host::plugins::modules::dependency(st, plugin, p)?, n),
        None => (plugin, given),
    };
    if !good_name(short) {
        return Err("that isn't a name (letters, digits, _ - .)".into());
    }
    let full = format!("{}:{short}", st.borrow().plugins[owner].name);
    Ok((owner, short.into(), full))
}

fn named(s: &State, owner: usize, short: &str) -> Vec<Id> {
    let mut ids: Vec<Id> = s.ui.elems.iter().filter(|(_, e)| e.owner == Some(owner) && e.name.as_deref() == Some(short)).map(|(i, _)| *i).collect();
    ids.sort();
    ids
}

// ---------------------------------------------------------------- an element's own values

pub fn styled(e: &Elem, key: &str) -> bool {
    let Some(own) = &e.own else { return false };
    let has = |k: &str| own.styled.iter().any(|x| x.0 == k);
    has(key) || whole(key).is_some_and(has)
}

/// keeps what an element was given, if it can be styled; true if a style hides it
pub fn keep(s: &mut State, id: Id, key: &str, v: &Value) -> bool {
    let Some(e) = s.ui.elems.get_mut(&id) else { return false };
    if e.own.is_none() || !is_look(key) {
        return false;
    }
    let Ok(val) = convert::from_lua(v) else { return false };
    let hidden = styled(e, key);
    let given = &mut e.own.as_mut().unwrap().given;
    for p in parts(key) {
        given.remove(*p);
    }
    if v.is_nil() { given.remove(key) } else { given.insert(key.into(), val) };
    // (a style's function goes by it)
    let live = &e.own.as_ref().unwrap().live;
    if live.iter().any(|l| l == key || whole(l) == Some(key) || whole(key) == Some(l)) {
        s.unsettled.push(id);
    }
    hidden
}

/// an element's plugin animates a property that a style hides: if it's worked out from the
/// plugin's value, it moves the same way
pub fn moves(s: &mut State, id: Id, key: &str, m: Option<Motion>) {
    let Some(own) = s.ui.elems.get_mut(&id).and_then(|e| e.own.as_mut()) else { return };
    if own.live.iter().any(|l| l == key) {
        own.moving.retain(|x| x.0 != key);
        own.moving.push((key.into(), m));
    }
}

/// sets one property of an element, under its styles; whether its visual values need updating
/// `by`: the plugin setting it, whose permissions count for what it loads (a picture, a shader)
pub fn set_prop(lua: &Lua, s: &mut State, by: usize, id: Id, key: &str, v: &Value) -> mlua::Result<bool> {
    if s.ui.elems.get(&id).is_some_and(|e| styled(e, key)) && keep(s, id, key, v) {
        return Ok(false);
    }
    let visual = put_prop(lua, s, by, id, key, v)?;
    keep(s, id, key, v);
    if !parts(key).is_empty() {
        let over: Vec<(String, PVal)> = s.ui.elems[&id].own.iter().flat_map(|o| &o.styled).filter(|x| parts(key).contains(&x.0.as_str())).cloned().collect();
        for (k, v) in over {
            put_prop(lua, s, by, id, &k, &convert::to_lua(lua, &v)?)?;
        }
    }
    Ok(visual)
}

/// what a property hidden by a style was set to (None: no style hides it)
pub fn own_value(lua: &Lua, e: &Elem, key: &str) -> mlua::Result<Option<Value>> {
    if !styled(e, key) {
        return Ok(None);
    }
    if let Some(v) = e.own.as_ref().unwrap().given.get(key) {
        return convert::to_lua(lua, v).map(Some);
    }
    unset(lua, e, key).map(Some)
}

/// what a property is when it was never set
fn unset(lua: &Lua, e: &Elem, key: &str) -> mlua::Result<Value> {
    Ok(match key {
        "strike" => Value::Boolean(false),
        "visible" => Value::Boolean(true),
        "clip" | "push_subs" => Value::Boolean(false),
        "border" | "fps" => Value::Number(0.0),
        "width" | "height" => Value::Nil,
        k if VISUAL.contains(&k) => get_visual(lua, &Visual::default(), k)?,
        k => default_of(lua, &e.kind, k)?,
    })
}

// ---------------------------------------------------------------- styles

/// one property of one style, for an element
#[derive(Clone)]
struct Layer {
    key: String,
    look: Look,
    plugin: usize,
    style: String,
}

/// a property as the styles have it, and who said so
struct Worked {
    key: String,
    val: PVal,
    plugin: usize,
    style: String,
}

/// what the styles for an element say, the ones that count most last: of the highest
/// priority, then of the plugin that loaded last
fn layers(s: &State, id: Id) -> Vec<Layer> {
    let Some((owner, short)) = s.ui.elems.get(&id).and_then(|e| Some((e.owner?, e.name.as_ref()?))) else { return vec![] };
    let full = format!("{}:{short}", s.plugins[owner].name);
    let mut mine: Vec<&Style> = s.styles.iter().filter(|x| x.name == full).collect();
    mine.sort_by_key(|x| (x.priority, x.plugin));
    let layer = |x: &Style, p: &(String, Look)| Layer { key: p.0.clone(), look: p.1.clone(), plugin: x.plugin, style: x.name.clone() };
    mine.into_iter().flat_map(|x| x.props.iter().map(move |p| layer(x, p))).collect()
}

fn lay(over: &mut Vec<Worked>, l: &Layer, val: PVal) {
    over.retain(|w| w.key != l.key && !parts(&l.key).contains(&w.key.as_str()));
    over.push(Worked { key: l.key.clone(), val, plugin: l.plugin, style: l.style.clone() });
}

/// what one side of an `inset` is, or one way of a `gap`
fn part_of(all: &PVal, key: &str) -> Option<PVal> {
    match all {
        // (as `edges` reads them: one; top and bottom, left and right; or from the top on round)
        PVal::List(l) => {
            let i = ["top", "right", "bottom", "left"].iter().position(|k| *k == key)?;
            match l.len() {
                1 => l.first(),
                2 => l.get(i % 2),
                4 => l.get(i),
                _ => None,
            }
            .cloned()
        }
        PVal::Map(m) => m.iter().find(|x| x.0 == key).map(|x| x.1.clone()),
        v => Some(v.clone()),
    }
}

/// what's under a style's function: what the styles below it say, or what the element was given
fn under(lua: &Lua, s: &State, id: Id, key: &str, over: &[Worked]) -> mlua::Result<Value> {
    let Some(e) = s.ui.elems.get(&id) else { return Ok(Value::Nil) };
    let Some(own) = &e.own else { return Ok(Value::Nil) };
    let w = whole(key);
    let laid = |k: &str| over.iter().find(|o| o.key == k).map(|o| &o.val);
    let v = laid(key).cloned().or_else(|| w.and_then(laid).and_then(|v| part_of(v, key)));
    let v = v.or_else(|| own.given.get(key).cloned()).or_else(|| w.and_then(|w| own.given.get(w)).and_then(|v| part_of(v, key)));
    v.map_or_else(|| unset(lua, e, key), |v| convert::to_lua(lua, &v))
}

/// gives an element the styles for its name, but for the functions in them (`settle` calls
/// those, and until then what they said last stays); see `apply`
fn restyle(lua: &Lua, s: &mut State, id: Id, instant: Option<bool>) -> Option<(usize, String, String)> {
    let all = layers(s, id);
    let own = s.ui.elems.get(&id)?.own.as_ref()?;
    if all.is_empty() && own.styled.is_empty() {
        return None;
    }
    let mut over = vec![];
    for l in &all {
        match &l.look {
            Look::Is(v) => lay(&mut over, l, v.clone()),
            Look::From(_) => {
                if let Some((_, v)) = own.styled.iter().find(|x| x.0 == l.key) {
                    lay(&mut over, l, v.clone());
                }
            }
        }
    }
    let live: Vec<String> = all.iter().filter(|l| matches!(l.look, Look::From(_))).map(|l| l.key.clone()).collect();
    if !live.is_empty() {
        s.unsettled.push(id);
    }
    s.ui.elems.get_mut(&id).unwrap().own.as_mut().unwrap().live = live;
    apply(lua, s, id, over, instant)
}

/// lays `over` over an element's own values, and gives it those back that nothing lies over any
/// more. `instant`: without its transitions (None: the caller updates its looks). Gives the first
/// thing that was wrong: whose style, its name, and what
fn apply(lua: &Lua, s: &mut State, id: Id, mut over: Vec<Worked>, instant: Option<bool>) -> Option<(usize, String, String)> {
    // (transitions first, as the others go by them; `inset` before `left`)
    let moves = |k: &str| matches!(k, "transition" | "motion");
    over.sort_by_key(|w| (!moves(&w.key), parts(&w.key).is_empty()));
    let own = s.ui.elems.get_mut(&id)?.own.as_mut()?;
    let old = std::mem::take(&mut own.styled);
    let moving = std::mem::take(&mut own.moving);
    let given = own.given.clone();
    let mut back: Vec<String> = vec![];
    for (k, _) in &old {
        if !over.iter().any(|w| w.key == *k) {
            let w = whole(k).unwrap_or(k);
            let given = parts(w).iter().copied().filter(|p| given.contains_key(*p));
            back.extend(std::iter::once(w).chain(given).map(String::from));
        }
    }
    let mut bad = None;
    // (styles only set looks, which load nothing: the element's owner is named as the one setting them)
    let owner = s.ui.elems.get(&id).and_then(|e| e.owner).unwrap_or(usize::MAX);
    let put = |s: &mut State, k: &str, v: &PVal| convert::to_lua(lua, v).and_then(|v| put_prop(lua, s, owner, id, k, &v));
    for k in &back {
        let _ = put(s, k, given.get(k).unwrap_or(&PVal::Nil));
    }
    let mut touched = back;
    let mut done = vec![];
    let mut saved = None;
    for w in over {
        if !moves(&w.key) && saved.is_none() {
            // (what its plugin animates goes the way that plugin said)
            let t = &mut s.ui.elems.get_mut(&id).unwrap().transitions;
            saved = Some(t.clone());
            t.each.extend(moving.iter().cloned());
        }
        let same = old.iter().any(|o| o.0 == w.key && o.1 == w.val) && !touched.iter().any(|t| *t == w.key || whole(&w.key) == Some(t));
        if !same {
            if let Err(e) = put(s, &w.key, &w.val) {
                // (once is enough, also when there will be many elements of that name)
                for x in s.styles.iter_mut().filter(|x| x.plugin == w.plugin && x.name == w.style) {
                    x.props.retain(|p| p.0 != w.key || matches!(p.1, Look::From(_)));
                }
                bad.get_or_insert((w.plugin, w.style, said(&e)));
                continue;
            }
            touched.push(w.key.clone());
        }
        done.push((w.key, w.val));
    }
    s.ui.elems.get_mut(&id).unwrap().own.as_mut().unwrap().styled = done;
    if let (Some(i), false) = (instant, touched.is_empty()) {
        s.ui.update_visual(id, i);
    }
    if let Some(t) = saved {
        s.ui.elems.get_mut(&id).unwrap().transitions = t;
    }
    bad
}

fn said(e: &mlua::Error) -> String {
    e.to_string().trim_start_matches("runtime error: ").into()
}

/// works out the functions in styles for what's new or was given something else since (`luas`:
/// the plugins'). They may call anything, so nothing is borrowed meanwhile
pub fn settle(st: &St, luas: &[Option<Lua>]) {
    for _ in 0..4 {
        let mut ids = std::mem::take(&mut st.borrow_mut().unsettled);
        if ids.is_empty() {
            return;
        }
        ids.sort();
        ids.dedup();
        let mut told: Vec<(usize, String, String)> = vec![];
        let mut tell = |plugin: usize, style: &str, key: &str, e: String| {
            // (a list may have 2000 rows)
            let what = (plugin, style.to_string(), key.to_string());
            if !told.contains(&what) {
                log(&st.borrow().plugins[plugin].name, "error", &format!("style \"{style}\": {e}"));
                told.push(what);
            }
        };
        for id in ids {
            let all = layers(&st.borrow(), id);
            let mut over = vec![];
            for l in &all {
                let f = match &l.look {
                    Look::Is(v) => {
                        lay(&mut over, l, v.clone());
                        continue;
                    }
                    Look::From(f) => f,
                };
                let Some(Some(lua)) = luas.get(l.plugin) else { continue };
                let given = under(lua, &st.borrow(), id, &l.key, &over);
                let _running = crate::host::plugins::watchdog::running(l.plugin);
                match given.and_then(|v| f.call::<Value>(v)).and_then(|v| convert::from_lua(&v)) {
                    // (nothing: as if the style didn't have it)
                    Ok(PVal::Nil) => {}
                    Ok(v) => lay(&mut over, l, v),
                    Err(e) => tell(l.plugin, &l.style, &l.key, format!("{}: {e}", l.key)),
                }
            }
            let Some(lua) = all.first().and_then(|l| luas.get(l.plugin)?.as_ref()) else { continue };
            let mut s = st.borrow_mut();
            let Some(own) = s.ui.elems.get_mut(&id).and_then(|e| e.own.as_mut()) else { continue };
            let new = std::mem::take(&mut own.new);
            let wrong = apply(lua, &mut s, id, over, Some(new));
            drop(s);
            if let Some((p, style, e)) = wrong {
                tell(p, &style, "", e);
            }
        }
    }
}

/// names a new element, which then has the styles for that name
pub fn name(lua: &Lua, s: &mut State, id: Id, name: &str) -> mlua::Result<()> {
    if !good_name(name) {
        return Err(mlua::Error::runtime(format!("name: \"{name}\" isn't one (letters, digits, _ - .)")));
    }
    let Some(e) = s.ui.elems.get_mut(&id) else { return Ok(()) };
    e.name = Some(name.into());
    e.own = Some(Box::new(crate::ui::Own { new: true, ..Default::default() }));
    s.named.push(id);
    if let Some((p, style, e)) = restyle(lua, s, id, None) {
        log(&s.plugins[p].name, "error", &format!("style \"{style}\": {e}"));
    }
    Ok(())
}

/// drops a plugin's styles and what it looks for
pub fn forget(s: &mut State, plugin: usize) {
    s.finders.retain(|f| f.plugin != plugin);
    let names: Vec<String> = s.styles.iter().filter(|x| x.plugin == plugin).map(|x| x.name.clone()).collect();
    s.styles.retain(|x| x.plugin != plugin);
    if names.is_empty() {
        return;
    }
    let lua = Lua::new();
    let ids: Vec<Id> = s.ui.elems.iter().filter(|(_, e)| e.own.as_ref().is_some_and(|o| !o.styled.is_empty())).map(|(i, _)| *i).collect();
    for id in ids {
        restyle(&lua, s, id, Some(false));
    }
}

/// the next element a plugin asked to hear of: whose function to call with which
pub fn news(s: &mut State) -> Vec<(usize, Function, Id)> {
    let made = std::mem::take(&mut s.named);
    let mut out = vec![];
    for id in made {
        let Some((owner, short)) = s.ui.elems.get(&id).and_then(|e| Some((e.owner?, e.name.as_ref()?))) else { continue };
        let full = format!("{}:{short}", s.plugins[owner].name);
        out.extend(s.finders.iter().filter(|f| f.name == full && id >= f.since).map(|f| (f.plugin, f.func.clone(), id)));
    }
    out
}

/// `priority` of the options table, which takes nothing else
pub fn priority(what: &str, opts: &Option<Table>) -> mlua::Result<Option<i64>> {
    let mut p = None;
    for pair in opts.iter().flat_map(|t| t.pairs::<String, Value>()) {
        match pair? {
            (k, v) if k == "priority" => match num(&v) {
                Some(n) if n.fract() == 0.0 => p = Some(n as i64),
                _ => return Err(mlua::Error::runtime(format!("{what}: priority must be a whole number"))),
            },
            (k, _) => return Err(mlua::Error::runtime(format!("{what}: unknown option \"{k}\" (it takes priority)"))),
        }
    }
    Ok(p)
}

pub fn install(lua: &Lua, ui: &Table, plugin: usize, st: &St) -> mlua::Result<()> {
    // ui.find("base:controls.play"): that element, or nil. ui.find(name, function(el) end) calls
    // it for each there is, and for those made later
    let s = st.clone();
    ui.set(
        "find",
        lua.create_function(move |lua, (given, f): (String, Option<Function>)| {
            let (owner, short, name) = full_name(&s, plugin, &given).map_err(|m| mlua::Error::runtime(format!("find \"{given}\": {m}")))?;
            let ids = named(&s.borrow(), owner, &short);
            let Some(f) = f else {
                return ids.first().map_or(Ok(Value::Nil), |id| el(lua, &s, plugin, *id));
            };
            let id = {
                let mut s = s.borrow_mut();
                let (id, since) = (s.id(), s.ui.next_id());
                s.finders.push(Finder { id, plugin, name, since, func: f.clone() });
                id
            };
            for i in ids {
                if s.borrow().ui.exists(i) {
                    f.call::<()>(el(lua, &s, plugin, i)?)?;
                }
            }
            let s = s.clone();
            handle(lua, "remove", move || s.borrow_mut().finders.retain(|f| f.id != id)).map(Value::Table)
        })?,
    )?;

    // ui.style("base:controls", { radius = 4 }, { priority = 10 }), and nil for none: this
    // plugin's style for that name. Gives how many elements have the name now
    let s = st.clone();
    ui.set(
        "style",
        lua.create_function(move |lua, (given, props, opts): (String, Option<Table>, Option<Table>)| {
            let bad = |m: String| mlua::Error::runtime(format!("style \"{given}\": {m}"));
            let (owner, short, name) = full_name(&s, plugin, &given).map_err(bad)?;
            let first = priority(&format!("style \"{given}\""), &opts)?;
            let mut list = vec![];
            for pair in props.iter().flat_map(|t| t.pairs::<String, Value>()) {
                let (k, v) = pair?;
                if !is_look(&k) {
                    return Err(bad(format!("a style can't set \"{k}\", only how something looks and where it is")));
                }
                list.push((k, match v {
                    Value::Function(f) => Look::From(f),
                    v => Look::Is(convert::from_lua(&v)?),
                }));
            }
            let mut s = s.borrow_mut();
            for o in s.styles.iter().filter(|o| o.name == name && o.plugin != plugin && o.plugin != owner && plugin != owner && o.priority == first.unwrap_or(0)) {
                if let Some((k, _)) = list.iter().find(|(k, _)| o.props.iter().any(|p| p.0 == *k || parts(k).contains(&p.0.as_str()) || parts(&p.0).contains(&k.as_str()))) {
                    let last = &s.plugins[o.plugin.max(plugin)].name;
                    log(&s.plugins[plugin].name, "warn", &format!("style \"{name}\": {} sets \"{k}\" too, with the same priority; {last}'s counts, as it loaded last; a higher priority settles it", s.plugins[o.plugin].name));
                }
            }
            let old = s.styles.iter().position(|x| x.plugin == plugin && x.name == name).map(|i| s.styles.remove(i));
            if !list.is_empty() {
                s.styles.push(Style { plugin, name: name.clone(), priority: first.unwrap_or(0), props: list });
            }
            let ids = named(&s, owner, &short);
            let mut wrong = None;
            for id in &ids {
                wrong = restyle(lua, &mut s, *id, Some(false));
                if wrong.is_some() {
                    break;
                }
            }
            if let Some((.., e)) = wrong {
                // (all or nothing: the style there was stays)
                s.styles.retain(|x| x.plugin != plugin || x.name != name);
                s.styles.extend(old);
                for id in &ids {
                    restyle(lua, &mut s, *id, Some(false));
                }
                return Err(bad(e));
            }
            Ok(ids.len())
        })?,
    )
}
