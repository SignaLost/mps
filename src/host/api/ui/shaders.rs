//! Shader elements: their source, parameters and inputs.

use crate::host::api::ui::pictures::{fetch_picture, source_of};
use crate::host::api::ui::values::color;
use crate::host::api::ui::{err, num};
use crate::host::State;
use crate::ui::draw::shader::{self, ParamVal};
use crate::ui::look::anim::{Anim, Motion};
use crate::ui::{Behind, Id, Kind, Source};
use mlua::{Lua, Value};
use std::sync::Arc;
use std::time::Instant;

/// The shaders that were checked last, by their code and name, the newest at the end: many elements run the same one (every pane
/// of glass), and checking one takes about as long as making all else of such an element
#[derive(Default)]
pub struct Checked(Vec<(String, String, Arc<shader::Program>)>);

impl Checked {
    const MOST: usize = 32;

    fn program(&mut self, code: &str, origin: &str) -> mlua::Result<Arc<shader::Program>> {
        let entry = match self.0.iter().position(|(c, o, _)| c == code && o == origin) {
            Some(i) => self.0.remove(i),
            None => (code.to_string(), origin.to_string(), Arc::new(shader::compile(code, origin).map_err(mlua::Error::runtime)?)),
        };
        if self.0.len() >= Self::MOST {
            self.0.remove(0);
        }
        let program = entry.2.clone();
        self.0.push(entry);
        Ok(program)
    }
}

/// a value for a member of a shader's Params: a number, a list of numbers, or a colour
pub(super) fn param_value(name: &str, v: &Value) -> mlua::Result<ParamVal> {
    Ok(match v {
        Value::Integer(_) | Value::Number(_) => ParamVal::Nums(vec![num(v).unwrap()]),
        Value::String(_) => match color(name, v)? {
            Some(c) => ParamVal::Color(c),
            None => return err(format!("params.{name}: not a colour")),
        },
        Value::Table(t) => {
            let mut n = vec![];
            for x in t.sequence_values::<Value>() {
                let x = x?;
                n.push(num(&x).ok_or_else(|| mlua::Error::runtime(format!("params.{name}: a list of numbers")))?);
            }
            ParamVal::Nums(n)
        }
        _ => return err(format!("params.{name}: a number, a list of numbers, or a colour")),
    })
}

/// a shader element's own properties; `motion` (from animate) overrides its transition
/// `by`: the plugin setting it, whose permissions count for the files and pictures it reads
pub(super) fn shader_prop(_lua: &Lua, s: &mut State, by: usize, id: Id, key: &str, v: &Value, motion: Option<Option<Motion>>) -> mlua::Result<()> {
    s.ui.elems[&id].owner.ok_or_else(|| mlua::Error::runtime("a window's root isn't a shader"))?;
    match key {
        "source" | "code" => {
            let (program, source) = match v {
                Value::Nil => (None, None),
                Value::String(x) if key == "code" => {
                    let origin = format!("{} (code)", s.plugins[by].name);
                    (Some(s.shaders.program(&x.to_str()?, &origin)?), None)
                }
                Value::String(x) => {
                    let src = x.to_str()?.to_string();
                    let path = crate::host::api::files::may_read(s, by, src.as_bytes(), "read the shader").map_err(mlua::Error::runtime)?;
                    let code = crate::host::trust::held::read(&path).and_then(|b| String::from_utf8(b).map_err(std::io::Error::other)).map_err(|e| mlua::Error::runtime(format!("{}: {e}", path.display())))?;
                    (Some(s.shaders.program(&code, &src)?), Some(src))
                }
                _ => return err(format!("{key} is {}", if key == "code" { "the shader's WGSL (a string)" } else { "a .wgsl file" })),
            };
            let Some(Kind::Shader { program: p, source: so, values, from, stopped, .. }) = s.ui.elems.get_mut(&id).map(|e| &mut e.kind) else { return Ok(()) };
            // (a new shader starts with no params, and runs again if mps had turned it off)
            *p = program;
            *so = source;
            values.clear();
            *from = None;
            *stopped = None;
            s.ui.dirty_paint();
        }
        "params" => {
            let now = Instant::now();
            let theme = s.ui.colours(id);
            let e = s.ui.elems.get_mut(&id).unwrap();
            let m = match motion {
                Some(m) => m,
                None => e.transitions.get("params"),
            };
            let fps = e.fps;
            let Kind::Shader { program, values, from, .. } = &mut e.kind else { return Ok(()) };
            let Some(prog) = program.clone() else { return err("params: set the shader's source or code first") };
            // where the params are now (partway, if they're moving, or the colours they're of)
            let shown = match from {
                Some((a, t)) if !t.done(now) => prog.lerp(a, &prog.layout(values, theme.colours()), t.value(now).clamp(0.0, 1.0)),
                _ => prog.layout(values, &theme.at(now)),
            };
            match v {
                Value::Nil => values.clear(),
                Value::Table(t) => {
                    let mut new = values.clone();
                    for pair in t.pairs::<String, Value>() {
                        let (k, x) = pair?;
                        let pv = param_value(&k, &x)?;
                        prog.check(&k, &pv).map_err(mlua::Error::runtime)?;
                        new.insert(k, pv);
                    }
                    *values = new;
                }
                _ => return err("params is a table of the shader's Params members, by name"),
            }
            *from = m.map(|m| {
                let mut a = Anim::still(0.0f32);
                a.fps = fps;
                a.retarget(1.0, Some(m), now);
                (Arc::new(shown), a)
            });
            s.ui.dirty_paint();
        }
        "inputs" => {
            let mut srcs: [Option<Source>; shader::INPUTS] = Default::default();
            match v {
                Value::Nil => {}
                Value::Table(t) => {
                    for pair in t.pairs::<Value, Value>() {
                        let (k, _) = pair?;
                        if !matches!(k, Value::Integer(1..=4)) && !matches!(k, Value::Number(n) if [1.0, 2.0, 3.0, 4.0].contains(&n)) {
                            return err("inputs is a list of up to 4 pictures (files or addresses)");
                        }
                    }
                    for (i, slot) in srcs.iter_mut().enumerate() {
                        match t.raw_get::<Value>(i + 1)? {
                            Value::Nil => {}
                            x => match source_of(&x)? {
                                Some(src) => *slot = Some(src),
                                None => return err(format!("inputs[{}] is a file, an address, or a picture from shell.media", i + 1)),
                            },
                        }
                    }
                }
                _ => return err("inputs is a list of up to 4 pictures (files or addresses)"),
            }
            let generation = {
                let Some(Kind::Shader { inputs, input_sources, generation, .. }) = s.ui.elems.get_mut(&id).map(|e| &mut e.kind) else { return Ok(()) };
                *generation += 1;
                for (i, src) in srcs.iter().enumerate() {
                    if src.is_none() {
                        inputs[i] = None;
                    }
                }
                *input_sources = srcs.clone();
                *generation
            };
            for (i, src) in srcs.into_iter().enumerate() {
                let Some(src) = src else { continue };
                let tx = s.to_host.clone();
                let send = move |key: Option<String>, result: Result<Arc<crate::ui::Pixels>, String>| {
                    let _ = tx.send(crate::host::Msg::ImageLoaded { elem: id, slot: Some(i), generation, key, result });
                };
                match src {
                    Source::Named(src) => fetch_picture(s, by, &src, send),
                    Source::Media(p) => crate::host::api::media::fetch(s, by, &p, (id, Some(i)), move |r| send(None, r)),
                }
            }
            s.ui.dirty_paint();
        }
        "backdrop" => {
            let new = match v {
                Value::Nil => None,
                Value::Boolean(on) => on.then(Behind::default),
                Value::Table(t) => {
                    let mut b = Behind::default();
                    for pair in t.pairs::<String, Value>() {
                        let (k, v) = pair?;
                        match (k.as_str(), &v) {
                            ("reach", Value::Integer(_) | Value::Number(_)) => b.reach = super::num(&v).map_or(0.0, |n| n as f32).max(0.0),
                            ("sharp", Value::Boolean(on)) => b.sharp = *on,
                            ("soft", Value::Integer(_) | Value::Number(_)) => b.soft = super::num(&v).filter(|s| s.is_finite()).map_or(0.0, |s| s.clamp(0.0, 1000.0) as f32),
                            _ => return err("backdrop is true, false or { reach = units outside its box, sharp = true or false, soft = units }"),
                        }
                    }
                    Some(b)
                }
                _ => return err("backdrop is true, false or { reach = units outside its box, sharp = true or false, soft = units }"),
            };
            let Some(Kind::Shader { backdrop, .. }) = s.ui.elems.get_mut(&id).map(|e| &mut e.kind) else { return Ok(()) };
            if *backdrop != new {
                *backdrop = new;
                s.ui.dirty_paint();
            }
        }
        "filter" => {
            let Value::Boolean(on) = v else { return err("filter is true or false") };
            let Some(Kind::Shader { filter, .. }) = s.ui.elems.get_mut(&id).map(|e| &mut e.kind) else { return Ok(()) };
            *filter = *on;
            s.ui.dirty_paint();
        }
        "layers" => {
            let mut names = vec![];
            match v {
                Value::Nil => {}
                Value::Table(t) => {
                    for x in t.sequence_values::<Value>() {
                        match x? {
                            Value::String(n) => names.push(n.to_str()?.to_string()),
                            _ => return err("layers is a list of up to 4 layer names"),
                        }
                    }
                }
                _ => return err("layers is a list of up to 4 layer names"),
            }
            if names.len() > shader::LAYERS {
                return err(format!("layers: a shader can read at most {} layers", shader::LAYERS));
            }
            for n in &names {
                if !s.ui.layers.iter().any(|l| &l.name == n) {
                    return err(format!("layers: there is no layer called \"{n}\""));
                }
            }
            let Some(Kind::Shader { layers, .. }) = s.ui.elems.get_mut(&id).map(|e| &mut e.kind) else { return Ok(()) };
            *layers = names;
            s.ui.dirty_paint();
        }
        "loop_budget" => {
            let n = num(v).filter(|n| *n >= 1.0 && *n <= 1e9).ok_or_else(|| mlua::Error::runtime("loop_budget is a whole number from 1: loop iterations per pixel, all loops together"))?;
            let Some(Kind::Shader { budget, .. }) = s.ui.elems.get_mut(&id).map(|e| &mut e.kind) else { return Ok(()) };
            *budget = n as u32;
            s.ui.dirty_paint();
        }
        "running" => {
            let Value::Boolean(on) = v else { return err("running is true or false") };
            let Some(Kind::Shader { running, clock, .. }) = s.ui.elems.get_mut(&id).map(|e| &mut e.kind) else { return Ok(()) };
            let now = Instant::now();
            if *on && !*running {
                clock.1 = Some(now);
            } else if !*on && *running {
                clock.0 += clock.1.take().map(|t| now.saturating_duration_since(t).as_secs_f64()).unwrap_or(0.0);
            }
            *running = *on;
            s.ui.dirty_paint();
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn param_to_lua(lua: &Lua, v: &ParamVal) -> mlua::Result<Value> {
    Ok(match v {
        ParamVal::Nums(n) if n.len() == 1 => Value::Number(n[0]),
        ParamVal::Nums(n) => {
            let t = lua.create_table()?;
            for (i, x) in n.iter().enumerate() {
                t.raw_set(i + 1, *x)?;
            }
            Value::Table(t)
        }
        ParamVal::Color(c) => Value::String(lua.create_string(c.describe())?),
    })
}
