//! Motion beyond a plain change: steps and loops, leaving before being removed, going on with a speed,
//! and moving many elements with one call.

use crate::host::api::ui::element::glide;
use crate::host::api::ui::styles::{keep, set_prop, styled};
use crate::host::api::ui::values::{motion, set_visual};
use crate::host::api::ui::{err, get_el, need_num, num, seconds, El, St};
use crate::host::State;
use crate::ui::look::anim::{self, Amount, Ease, Motion, Pace};
use crate::ui::{FillSpec, Id, Loop, LoopStep, VISUAL, Visual};
use mlua::{ffi, Function, Lua, Table, UserData, UserDataMethods, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// the values one property goes through, with how each step moves
struct Course {
    key: String,
    steps: Vec<LoopStep>,
}

/// `loop`, `times` and `pause` in what `animate` is given
struct Again {
    back: bool,
    times: u32,
    pause: f32,
}

fn again(tr: &Value) -> mlua::Result<Option<Again>> {
    let Value::Table(t) = tr else { return Ok(None) };
    let (pause, times): (Value, Value) = (t.get("pause")?, t.get("times")?);
    let back = match t.get::<Value>("loop")? {
        Value::Nil | Value::Boolean(false) if pause.is_nil() && times.is_nil() => return Ok(None),
        Value::Nil | Value::Boolean(false) => return err("animate: pause and times are for a loop"),
        Value::Boolean(true) => false,
        Value::String(s) if s == "alternate" => true,
        _ => return err("animate.loop is true (it starts over each time) or \"alternate\" (there and back)"),
    };
    let pause = if pause.is_nil() { 0.0 } else { seconds("animate.pause", &pause)? };
    let times = match num(&times) {
        None if times.is_nil() => 0,
        Some(n) if n >= 1.0 && n.fract() == 0.0 => n.min(u32::MAX as f64) as u32,
        _ => return err("animate.times is a whole number from 1 (leave it out to go on for ever)"),
    };
    Ok(Some(Again { back, times, pause }))
}

/// what `animate` is given, without what's about a loop
fn one_way(lua: &Lua, tr: &Value) -> mlua::Result<Value> {
    let Value::Table(t) = tr else { return Ok(tr.clone()) };
    let way = lua.create_table()?;
    for pair in t.pairs::<Value, Value>() {
        let (k, v) = pair?;
        if !["loop", "pause", "times"].iter().any(|n| k.as_string().is_some_and(|k| k == n)) {
            way.set(k, v)?;
        }
    }
    Ok(Value::Table(way))
}

/// how long an animation goes on (None: for ever), and which loop it is, if it's one
struct Going {
    arrives: Option<Duration>,
    id: Option<u64>,
}

/// el:animate({ opacity = 0 }, 0.3, done): changes properties with a transition of its own, and calls back
/// once they have arrived. With `loop` it goes round; a list of such tables is gone through step by step
pub(super) fn animate(lua: &Lua, this: &El, props: &Table, tr: &Value, done: Option<Function>) -> mlua::Result<Value> {
    let going = go(lua, this, props, tr)?;
    if let (Some(f), Some(t)) = (done, going.arrives) {
        this.st.borrow_mut().add_timer(this.plugin, t, None, f);
    }
    let Some(id) = going.id else { return Ok(Value::Nil) };
    let (st, elem) = (this.st.clone(), this.id);
    crate::host::api::handle(lua, "cancel", move || {
        let mut s = st.borrow_mut();
        let Some(e) = s.ui.elems.get_mut(&elem) else { return };
        let n = e.loops.len();
        e.loops.retain(|l| l.id != id);
        if e.loops.len() < n {
            s.ui.update_visual(elem, false);
        }
    })
    .map(Value::Table)
}

fn go(lua: &Lua, this: &El, props: &Table, tr: &Value) -> mlua::Result<Going> {
    let again = again(tr)?;
    let m = motion("animate", &one_way(lua, tr)?)?;
    let list = props.raw_len() > 0;
    if !list && again.is_none() {
        return Ok(Going { arrives: Some(glide(lua, this, props, m)?), id: None });
    }
    if !this.st.borrow().ui.exists(this.id) {
        return err("this element was removed");
    }
    let amount = this.st.borrow().ui.elems[&this.id].transitions.amount();
    let now = Instant::now();
    let (courses, since) = if list { (steps(props, m, again.as_ref(), amount)?, now) } else {
        let Some(m) = m else { return err("animate: a loop needs a duration above 0, or a spring") };
        // (its delay comes before the first time only)
        (there_and_back(props, m.without_delay(), again.as_ref().unwrap())?, now + Duration::from_secs_f32(m.delay()))
    };
    let times = again.as_ref().map_or(1, |a| a.times);
    let once = again.is_none();
    let mut s = this.st.borrow_mut();
    if once {
        // it ends at its last step, which is the element's own from now on
        let mut last = vec![];
        for c in &courses {
            let to = c.steps.iter().rev().find_map(|s| s.target.clone()).unwrap_or_default();
            last.push((c.key.clone(), to));
        }
        let own = props.raw_len();
        for i in 1..=own {
            let step: Table = props.raw_get(i)?;
            for (key, _) in &last {
                let v: Value = step.raw_get(key.as_str())?;
                if !v.is_nil() {
                    keep(&mut s, this.id, key, &v);
                }
            }
        }
        let e = s.ui.elems.get_mut(&this.id).unwrap();
        for (key, to) in last {
            if !styled(e, &key) {
                e.base.over(&to);
            }
        }
    }
    let id = s.id();
    let e = s.ui.elems.get_mut(&this.id).unwrap();
    let mut longest = Some(Duration::ZERO);
    // (with no motion at all, steps are just their end)
    let still = once && amount == Amount::None;
    for c in courses {
        let all = anim::rounds(c.steps.iter().map(|s| s.pace), times).map(Duration::from_secs_f64);
        longest = longest.zip(all).map(|(a, b)| a.max(b));
        e.loops.retain(|l| l.key != c.key);
        // (a style has the last word)
        if !still && !styled(e, &c.key) {
            e.loops.push(Loop { id, key: c.key, steps: c.steps, times, once, since, ends: all.map(|t| since + t) });
        }
    }
    s.ui.update_visual(this.id, false);
    let arrives = if still { Some(Duration::ZERO) } else { longest.map(|t| t + (since - now)) };
    Ok(Going { arrives, id: Some(id) })
}

fn target(key: &str, v: &Value) -> mlua::Result<Visual> {
    let mut to = Visual::default();
    if key == "width" || key == "height" || !set_visual(&mut to, key, v)? {
        let can: Vec<&str> = VISUAL.iter().copied().filter(|k| *k != "width" && *k != "height").collect();
        return err(format!("animate: only these can loop or go by steps: {}", can.join(", ")));
    }
    if matches!(to.fill, Some(FillSpec::Gradient(_))) {
        return err("animate: a gradient doesn't move, so it can't loop or go by steps");
    }
    Ok(to)
}

/// a loop between the element's own values and these
fn there_and_back(props: &Table, m: Motion, a: &Again) -> mlua::Result<Vec<Course>> {
    let pace = Pace::of(Some(m), a.pause);
    let mut out = vec![];
    for pair in props.pairs::<String, Value>() {
        let (key, v) = pair?;
        let mut steps = vec![LoopStep { target: Some(target(&key, &v)?), motion: Some(m), pace }];
        if a.back {
            steps.push(LoopStep { target: None, motion: Some(m), pace });
        }
        out.push(Course { key, steps });
    }
    Ok(out)
}

/// { { scale = 1.2 }, { scale = 1, transition = { spring = 0.3 } } }: each step's own transition, or `m`
fn steps(list: &Table, m: Option<Motion>, again: Option<&Again>, amount: Amount) -> mlua::Result<Vec<Course>> {
    if again.is_some_and(|a| a.back) {
        return err("animate: a list of steps starts over by itself: loop = true");
    }
    // (what each step takes, its wait included)
    type Step = (Vec<(String, Visual)>, Option<Motion>, Pace);
    let mut all: Vec<Step> = vec![];
    for step in list.sequence_values::<Value>() {
        let Value::Table(step) = step? else { return err("animate: a step is a table of properties: { { scale = 1.2 }, { scale = 1 } }") };
        let (mut to, mut own) = (vec![], m);
        for pair in step.pairs::<String, Value>() {
            let (key, v) = pair?;
            if key == "transition" {
                own = motion("animate.transition", &v)?;
            } else {
                to.push((key.clone(), target(&key, &v)?));
            }
        }
        // (less motion: no bounce here either)
        let own = if amount == Amount::None { own } else { amount.of(own) };
        all.push((to, own, Pace::of(own, 0.0)));
    }
    if let (Some(a), Some(last)) = (again, all.last_mut()) {
        last.2.goes_on += a.pause;
        if all.iter().all(|s| s.2.goes_on <= 0.0) {
            return err("animate: a loop needs a duration above 0, or a spring");
        }
    }
    let mut keys: Vec<String> = vec![];
    for (key, _) in all.iter().flat_map(|s| &s.0) {
        if !keys.contains(key) {
            keys.push(key.clone());
        }
    }
    Ok(keys
        .into_iter()
        .map(|key| {
            let mut steps: Vec<LoopStep> = vec![];
            // (steps that leave it alone: it stays as it is meanwhile)
            let mut wait = 0.0;
            for (to, m, pace) in &all {
                match to.iter().find(|t| t.0 == key) {
                    Some((_, to)) => {
                        let (m, pace) = (m.map_or((wait > 0.0).then_some(Motion::Ease { duration: 0.0, ease: Ease::Out, delay: 0.0 }), Some), *pace);
                        steps.push(LoopStep {
                            target: Some(to.clone()),
                            motion: m.map(|m| m.later(wait)),
                            pace: Pace { arrives: pace.arrives + wait, goes_on: pace.goes_on + wait },
                        });
                        wait = 0.0;
                    }
                    None if steps.is_empty() => wait += pace.goes_on,
                    None => steps.last_mut().unwrap().pace.goes_on += pace.goes_on,
                }
            }
            Course { key, steps }
        })
        .collect())
}

/// el:remove({ opacity = 0 }, 0.2, done): the same as `animate`, and then it's removed. It counts as removed
/// from now on: the pointer goes through it, and the focus can't be in it
pub(super) fn leave(lua: &Lua, this: &El, props: &Table, tr: &Value, done: Option<Function>) -> mlua::Result<()> {
    if matches!(tr, Value::Table(t) if !t.get::<Value>("loop")?.is_nil()) {
        return err("remove: what leaves can't loop");
    }
    {
        let s = this.st.borrow();
        if s.ui.is_layer_root(this.id) || this.id == s.ui.root {
            return err("a layer's root can't be removed on its own: layer:remove() takes the layer away");
        }
        // (gone, or going already)
        if s.ui.elems.get(&this.id).is_none_or(|e| e.leaving) {
            return Ok(());
        }
    }
    let arrives = go(lua, this, props, tr)?.arrives.unwrap_or_default();
    let mut s = this.st.borrow_mut();
    let owner = s.ui.elems[&this.id].owner.unwrap_or(this.plugin);
    s.ui.set_leaving(this.id);
    if arrives.is_zero() {
        take_away(&mut s, this.id);
        drop(s);
        return done.map_or(Ok(()), |f| f.call(()));
    }
    let (st, id) = (this.st.clone(), this.id);
    let end = lua.create_function(move |_, ()| {
        take_away(&mut st.borrow_mut(), id);
        done.as_ref().map_or(Ok(()), |f| f.call(()))
    })?;
    // (of the plugin that made it: the element goes when that stops, so does this)
    s.add_timer(owner, arrives, None, end);
    Ok(())
}

/// removes an element, with everything that waited for it
pub(super) fn take_away(s: &mut State, id: Id) {
    let gone = s.ui.remove(id);
    s.ui_handlers.retain(|h| !gone.contains(&h.elem));
    // (pictures they were waiting for aren't read)
    s.pictures.forget(&gone);
}

/// how long something let go of takes to come to rest, and how far it gets for its speed: easing out starts at
/// three times its average speed
const COAST: f32 = 0.9;

/// el:throw("offset_x", speed, { snap = 200, min = 0, max = 800 }, done): goes on with a speed (units, or degrees, a second)
/// and comes to rest, at one of the places it's given if there are any. Gives where that is
pub(super) fn throw(this: &El, key: &str, speed: f32, how: Option<Table>, done: Option<Function>) -> mlua::Result<f32> {
    if !["offset_x", "offset_y", "rotate"].contains(&key) {
        return err(format!("throw: \"{key}\" is not one of offset_x, offset_y, rotate"));
    }
    let speed = if speed.is_finite() { speed } else { 0.0 };
    let (mut snap, mut min, mut max, mut spring, mut bounce) = (Value::Nil, f32::MIN, f32::MAX, 0.45, 0.0);
    for pair in how.iter().flat_map(|t| t.pairs::<String, Value>()) {
        let (k, v) = pair?;
        match k.as_str() {
            "snap" => snap = v,
            "min" => min = need_num("throw.min", &v)?,
            "max" => max = need_num("throw.max", &v)?,
            "spring" => spring = seconds("throw.spring", &v)?,
            "bounce" => bounce = seconds("throw.bounce", &v)?.min(0.9),
            _ => return err(format!("throw.{k}: it takes snap, min, max, spring and bounce")),
        }
    }
    let now = Instant::now();
    let mut s = this.st.borrow_mut();
    let Some(e) = s.ui.elems.get(&this.id) else { return err("this element was removed") };
    let from = match key {
        "offset_x" => e.anim.offset_x.value(now),
        "offset_y" => e.anim.offset_y.value(now),
        _ => e.anim.rotate.value(now),
    };
    let free = from + speed * COAST / 3.0;
    let to = nearest(free, &snap)?.min(max).max(min);
    if !to.is_finite() {
        return err("throw: there's no place to go to");
    }
    // (nothing in its way: it just slows down)
    let (m, v0) = if to == free {
        (Motion::Ease { duration: COAST, ease: Ease::Out, delay: 0.0 }, 0.0)
    } else {
        // (without a bounce it never goes past: a spring that fast would)
        let most = (to - from).abs() * 2.0 * std::f32::consts::PI / spring.max(0.05);
        (Motion::Spring { duration: spring, bounce, delay: 0.0 }, if bounce > 0.0 { speed } else { speed.clamp(-most, most) })
    };
    let m = e.transitions.amount().of(Some(m));
    let hidden = keep(&mut s, this.id, key, &Value::Number(to as f64));
    let e = s.ui.elems.get_mut(&this.id).unwrap();
    let mut arrives = Duration::ZERO;
    if !hidden {
        e.loops.retain(|l| l.key != key);
        let fps = e.fps;
        let anims = Arc::make_mut(&mut e.anim);
        let (own, a) = match key {
            "offset_x" => (&mut e.base.offset_x, &mut anims.offset_x),
            "offset_y" => (&mut e.base.offset_y, &mut anims.offset_y),
            _ => (&mut e.base.rotate, &mut anims.rotate),
        };
        *own = Some(to);
        match m {
            Some(m) => a.throw(to, m, [v0, 0.0, 0.0, 0.0], now),
            None => *a = anim::Anim { fps, ..anim::Anim::still(to) },
        }
        arrives = anim::arrives(a, now);
        s.ui.update_visual(this.id, false);
    }
    if let Some(f) = done {
        s.add_timer(this.plugin, arrives, None, f);
    }
    Ok(to)
}

/// the place to stop at that's nearest: a list of them, or a distance between them
fn nearest(at: f32, snap: &Value) -> mlua::Result<f32> {
    if let Some(n) = num(snap) {
        return if n > 0.0 { Ok(((at as f64 / n).round() * n) as f32) } else { err("throw.snap: the distance must be above 0") };
    }
    match snap {
        Value::Nil => Ok(at),
        Value::Table(t) => {
            let mut best: Option<f32> = None;
            for v in t.sequence_values::<Value>() {
                let v = need_num("throw.snap", &v?)?;
                if best.is_none_or(|b| (v - at).abs() < (b - at).abs()) {
                    best = Some(v);
                }
            }
            Ok(best.unwrap_or(at))
        }
        _ => err("throw.snap is a list of places, or the distance between them"),
    }
}

/// what a group can set: numbers only, that take no layout
const MANY: [&str; 7] = ["offset_x", "offset_y", "scale", "scale_x", "scale_y", "rotate", "opacity"];

/// elements that are moved together (`shell.ui.group`)
pub(super) struct Group {
    ids: Vec<Id>,
    st: St,
    plugin: usize,
}

pub(super) fn group(st: &St, plugin: usize, list: &Table) -> mlua::Result<Group> {
    let mut ids = Vec::with_capacity(list.raw_len());
    for v in list.sequence_values::<Value>() {
        let Some(e) = get_el(&v?) else { return err("group: a list of elements") };
        ids.push(e.id);
    }
    Ok(Group { ids, st: st.clone(), plugin })
}

impl UserData for Group {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        // group:set({ offset_x = xs, offset_y = ys }, transition): the first value is the first element's
        m.add_method("set", |lua, this, (props, tr): (Table, Value)| {
            let mut given = vec![];
            for pair in props.pairs::<String, Value>() {
                let (k, v) = pair?;
                let Some(i) = MANY.iter().position(|m| *m == k) else { return err(format!("group: \"{k}\" is not one of {}", MANY.join(", "))) };
                given.push((MANY[i], numbers(lua, &k, &v, this.ids.len())?));
            }
            let own = if tr.is_nil() { None } else { Some(Amount::now().of(motion("group", &tr)?)) };
            let now = Instant::now();
            let mut s = this.st.borrow_mut();
            for (i, id) in this.ids.iter().enumerate() {
                for (key, all) in &given {
                    // (NaN: this one stays as it is)
                    if all[i].is_finite() {
                        one(lua, &mut s, this.plugin, *id, key, all[i], own, now)?;
                    }
                }
            }
            s.ui.dirty_paint();
            Ok(())
        });
        m.add_meta_method(mlua::MetaMethod::Len, |_, this, ()| Ok(this.ids.len()));
    }
}

/// sets one number of one element, without looking at everything else about it where that's no different
#[allow(clippy::too_many_arguments)]
fn one(lua: &Lua, s: &mut State, plugin: usize, id: Id, key: &str, v: f32, own: Option<Option<Motion>>, now: Instant) -> mlua::Result<()> {
    let Some(e) = s.ui.elems.get_mut(&id) else { return Ok(()) };
    let name = if key.starts_with("scale") { "scale" } else { key };
    let was = e.base.scale.unwrap_or([1.0; 2]);
    let scale = match key {
        "scale_x" => [v, was[1]],
        "scale_y" => [was[0], v],
        _ => [v, v],
    };
    // (styles count, and what it looks like under the pointer)
    if e.own.is_some() || !e.loops.is_empty() || e.is_hovered || e.is_focused || e.is_pressed || e.popup.is_some() {
        let val = if name == "scale" { Value::Table(lua.create_sequence_from(scale)?) } else { Value::Number(v as f64) };
        let before = e.transitions.clone();
        if let Some(m) = own {
            e.transitions.each.insert(name.into(), m);
        }
        let set = set_prop(lua, s, plugin, id, name, &val);
        s.ui.update_visual(id, false);
        if let Some(e) = s.ui.elems.get_mut(&id) {
            e.transitions = before;
        }
        return set.map(|_| ());
    }
    let m = own.unwrap_or_else(|| e.transitions.get(name));
    let a = Arc::make_mut(&mut e.anim);
    match name {
        "offset_x" => { e.base.offset_x = Some(v); a.offset_x.retarget(v, m, now) }
        "offset_y" => { e.base.offset_y = Some(v); a.offset_y.retarget(v, m, now) }
        "rotate" => { e.base.rotate = Some(v); a.rotate.retarget(v, m, now) }
        "opacity" => { e.base.opacity = Some(v); a.opacity.retarget(v.clamp(0.0, 1.0), m, now) }
        _ => { e.base.scale = Some(scale); a.scale.retarget([scale[0], scale[1], 0.0, 0.0], m, now) }
    }
    Ok(())
}

/// one number for each of `n` elements: a list, or a buffer of f32
fn numbers(lua: &Lua, key: &str, v: &Value, n: usize) -> mlua::Result<Vec<f32>> {
    match v {
        Value::Buffer(b) => {
            let all = b.to_vec();
            if all.len() < n * 4 {
                return err(format!("group: {key} has {} numbers for {n} elements (4 bytes each: buffer.writef32)", all.len() / 4));
            }
            Ok(all.as_chunks::<4>().0.iter().take(n).map(|c| f32::from_le_bytes(*c)).collect())
        }
        Value::Table(t) => {
            if t.raw_len() < n {
                return err(format!("group: {key} has {} numbers for {n} elements", t.raw_len()));
            }
            let mut out = vec![f32::NAN; n];
            let mut bad = None;
            // (all in one call into Lua: one for each number takes far longer)
            // SAFETY: only reads numbers from the table on top of the stack, which is as it was after each
            unsafe {
                lua.exec_raw::<()>(t, |l| {
                    for (i, x) in out.iter_mut().enumerate() {
                        ffi::lua_rawgeti_(l, -1, i as i32 + 1);
                        if ffi::lua_type(l, -1) == ffi::LUA_TNUMBER {
                            *x = ffi::lua_tonumber(l, -1) as f32;
                        } else {
                            bad = bad.or(Some(i + 1));
                        }
                        ffi::lua_pop(l, 1);
                    }
                    ffi::lua_pop(l, 1);
                })?;
            }
            bad.map_or(Ok(out), |i| err(format!("group: {key}[{i}] is not a number")))
        }
        _ => err(format!("group: {key} is a list of numbers, or a buffer of them")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_at_the_nearest_place() {
        let lua = Lua::new();
        let list = Value::Table(lua.create_sequence_from([0, -300, -700]).unwrap());
        assert_eq!(nearest(-420.0, &list).unwrap(), -300.0);
        assert_eq!(nearest(-420.0, &Value::Integer(200)).unwrap(), -400.0);
        assert_eq!(nearest(-420.0, &Value::Nil).unwrap(), -420.0);
        assert!(nearest(0.0, &Value::Integer(0)).is_err());
    }

    #[test]
    fn steps_that_leave_a_property_alone_take_their_time() {
        let lua = Lua::new();
        let list: Table = lua.load("return { { scale = 2 }, { opacity = 0, scale = 1 }, { scale = 3 }, { opacity = 1 } }").eval().unwrap();
        let m = Some(Motion::Ease { duration: 1.0, ease: Ease::Linear, delay: 0.0 });
        let all = steps(&list, m, None, Amount::Full).unwrap();
        let of = |k: &str| all.iter().find(|c| c.key == k).unwrap();
        let near = |a: f32, b: f32| (a - b).abs() < 0.02;
        let opacity = of("opacity");
        assert_eq!((of("scale").steps.len(), opacity.steps.len()), (3, 2));
        // (waits a step, moves, rests a step)
        assert!(near(opacity.steps[0].motion.unwrap().delay(), 1.0) && near(opacity.steps[0].pace.arrives, 2.0) && near(opacity.steps[0].pace.goes_on, 3.0));
        for c in &all {
            assert!(near(c.steps.iter().map(|s| s.pace.goes_on).sum::<f32>(), 4.0), "{}", c.key);
        }
        assert!(steps(&lua.load("return { { width = 2 } }").eval::<Table>().unwrap(), m, None, Amount::Full).is_err());
    }

    #[test]
    fn numbers_come_from_lists_and_buffers() {
        let lua = Lua::new();
        let list: Value = lua.load("return { 1, 2.5, 3 }").eval().unwrap();
        assert_eq!(numbers(&lua, "x", &list, 2).unwrap(), [1.0, 2.5]);
        assert!(numbers(&lua, "x", &list, 4).is_err());
        let b = Value::Buffer(lua.create_buffer([1.5f32, -2.0].iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<u8>>()).unwrap());
        assert_eq!(numbers(&lua, "x", &b, 2).unwrap(), [1.5, -2.0]);
        let bad: Value = lua.load("return { 1, 'two' }").eval().unwrap();
        assert!(numbers(&lua, "x", &bad, 2).is_err());
    }
}
