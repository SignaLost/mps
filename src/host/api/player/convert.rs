//! mpv values to Luau values and back.

use crate::mpv::PVal;
use mlua::{Lua, Value};

pub fn to_lua(lua: &Lua, v: &PVal) -> mlua::Result<Value> {
    Ok(match v {
        PVal::Nil => Value::Nil,
        PVal::Bool(b) => Value::Boolean(*b),
        PVal::Int(i) => Value::Number(*i as f64),
        PVal::Num(f) => Value::Number(*f),
        PVal::Str(s) => Value::String(lua.create_string(s)?),
        PVal::List(items) => {
            let t = lua.create_table_with_capacity(items.len(), 0)?;
            for (i, it) in items.iter().enumerate() {
                t.raw_set(i + 1, to_lua(lua, it)?)?;
            }
            Value::Table(t)
        }
        PVal::Map(items) => {
            let t = lua.create_table_with_capacity(0, items.len())?;
            for (k, it) in items {
                t.raw_set(k.as_str(), to_lua(lua, it)?)?;
            }
            Value::Table(t)
        }
    })
}

fn number(f: f64) -> PVal {
    // (whole numbers go to mpv as integers: integer options take nothing else)
    if f.fract() == 0.0 && f.abs() < 9.0e15 {
        PVal::Int(f as i64)
    } else {
        PVal::Num(f)
    }
}

pub fn from_lua(v: &Value) -> mlua::Result<PVal> {
    Ok(match v {
        Value::Nil => PVal::Nil,
        Value::Boolean(b) => PVal::Bool(*b),
        Value::Integer(i) => PVal::Int(*i),
        Value::Number(f) => number(*f),
        Value::String(s) => PVal::Str(s.to_string_lossy().to_string()),
        Value::Table(t) => {
            let n = t.raw_len();
            let mut count = 0usize;
            let mut map = Vec::new();
            for pair in t.pairs::<Value, Value>() {
                let (k, val) = pair?;
                count += 1;
                let key = match &k {
                    Value::String(s) => s.to_string_lossy().to_string(),
                    Value::Number(f) => format!("{f}"),
                    Value::Integer(i) => format!("{i}"),
                    other => return Err(mlua::Error::runtime(format!("a table key can't be a {}", other.type_name()))),
                };
                map.push((key, from_lua(&val)?));
            }
            if n > 0 && count == n {
                let mut list = Vec::with_capacity(n);
                for i in 1..=n {
                    list.push(from_lua(&t.raw_get::<Value>(i)?)?);
                }
                PVal::List(list)
            } else if count == 0 {
                PVal::List(Vec::new())
            } else {
                PVal::Map(map)
            }
        }
        other => return Err(mlua::Error::runtime(format!("a {} can't be passed to mpv", other.type_name()))),
    })
}

/// a command argument in a positional list: mpv reads these as text
pub fn arg(v: &Value) -> mlua::Result<PVal> {
    Ok(match v {
        Value::Boolean(b) => PVal::Str(if *b { "yes" } else { "no" }.into()),
        Value::Integer(i) => PVal::Str(i.to_string()),
        Value::Number(f) => PVal::Str(if f.fract() == 0.0 && f.abs() < 9.0e15 { format!("{}", *f as i64) } else { format!("{f}") }),
        other => from_lua(other)?,
    })
}
