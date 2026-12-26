//! `shell.json`, `shell.toml` and `shell.gzip`: text to tables and back, and gzip.

use crate::host::api::files::{run, Done, MOST};
use crate::host::api::St;
use mlua::{Function, Lua, Table, Value};
use serde_json::{Map, Value as Json};

fn to_lua(lua: &Lua, v: &Json) -> mlua::Result<Value> {
    Ok(match v {
        // (an entry that is null isn't there)
        Json::Null => Value::Nil,
        Json::Bool(b) => Value::Boolean(*b),
        Json::Number(n) => Value::Number(n.as_f64().unwrap_or(f64::NAN)),
        Json::String(s) => Value::String(lua.create_string(s)?),
        Json::Array(l) => {
            let t = lua.create_table_with_capacity(l.len(), 0)?;
            for (i, v) in l.iter().enumerate() {
                t.raw_set(i + 1, to_lua(lua, v)?)?;
            }
            // (so an empty list is written as a list again)
            t.set_metatable(Some(mlua::LuaSerdeExt::array_metatable(lua)))?;
            Value::Table(t)
        }
        Json::Object(m) => {
            let t = lua.create_table_with_capacity(0, m.len())?;
            for (k, v) in m {
                t.raw_set(k.as_str(), to_lua(lua, v)?)?;
            }
            Value::Table(t)
        }
    })
}

/// `at`: where in the value, for the error
fn from_lua(lua: &Lua, v: &Value, at: &str, depth: usize) -> Result<Json, String> {
    let here = || if at.is_empty() { "the value".to_string() } else { at.to_string() };
    Ok(match v {
        Value::Nil => Json::Null,
        Value::Boolean(b) => Json::Bool(*b),
        Value::Integer(i) => Json::from(*i),
        Value::Number(n) if n.fract() == 0.0 && n.abs() < 9.0e15 => Json::from(*n as i64),
        Value::Number(n) => serde_json::Number::from_f64(*n).map(Json::Number).ok_or_else(|| format!("{} is {n}, which can't be written", here()))?,
        Value::String(s) => Json::String(s.to_str().map_err(|_| format!("{} isn't text (UTF-8)", here()))?.to_string()),
        Value::Table(t) => {
            if depth > 100 {
                return Err("the tables go too deep: does one contain itself?".into());
            }
            table(lua, t, at, depth)?
        }
        o => return Err(format!("{} is a {}, which can't be written", here(), o.type_name())),
    })
}

fn table(lua: &Lua, t: &Table, at: &str, depth: usize) -> Result<Json, String> {
    let n = t.raw_len();
    let here = if at.is_empty() { "the table" } else { at };
    let (mut names, mut others) = (Map::new(), 0);
    for pair in t.pairs::<Value, Value>() {
        let (k, v) = pair.map_err(|e| e.to_string())?;
        match &k {
            Value::String(k) => {
                let k = k.to_str().map_err(|_| format!("a key in {here} isn't text (UTF-8)"))?.to_string();
                let v = from_lua(lua, &v, &if at.is_empty() { k.clone() } else { format!("{at}.{k}") }, depth + 1)?;
                names.insert(k, v);
            }
            _ => others += 1,
        }
    }
    if others == 0 && n == 0 {
        let list = names.is_empty() && t.metatable().is_some_and(|m| m == mlua::LuaSerdeExt::array_metatable(lua));
        return Ok(if list { Json::Array(vec![]) } else { Json::Object(names) });
    }
    if !names.is_empty() || others != n {
        return Err(format!("{here} must be a list without gaps, or have only names (texts) as keys"));
    }
    (1..=n).map(|i| from_lua(lua, &t.raw_get::<Value>(i).map_err(|e| e.to_string())?, &format!("{at}[{i}]"), depth + 1)).collect::<Result<_, _>>().map(Json::Array)
}

/// (dates become texts)
fn toml_to_json(v: toml::Value) -> Json {
    match v {
        toml::Value::String(s) => Json::String(s),
        toml::Value::Integer(i) => Json::from(i),
        toml::Value::Float(f) => serde_json::Number::from_f64(f).map_or(Json::Null, Json::Number),
        toml::Value::Boolean(b) => Json::Bool(b),
        toml::Value::Datetime(d) => Json::String(d.to_string()),
        toml::Value::Array(l) => Json::Array(l.into_iter().map(toml_to_json).collect()),
        toml::Value::Table(t) => Json::Object(t.into_iter().map(|(k, v)| (k, toml_to_json(v))).collect()),
    }
}

fn answer(lua: &Lua, r: Result<Value, String>) -> mlua::Result<(Value, Option<String>)> {
    let _ = lua;
    Ok(match r {
        Ok(v) => (v, None),
        Err(e) => (Value::Nil, Some(e)),
    })
}

/// `.decode(text)` gives nil and why if the text is bad; `.encode(table)` fails if the table is
/// (that's the plugin's mistake)
pub fn install(lua: &Lua, shell: &Table) -> mlua::Result<()> {
    let json = lua.create_table()?;
    json.set(
        "decode",
        lua.create_function(|lua, text: mlua::LuaString| match serde_json::from_slice::<Json>(&text.as_bytes()) {
            Ok(v) => answer(lua, Ok(to_lua(lua, &v)?)),
            Err(e) => answer(lua, Err(format!("bad JSON: {e}"))),
        })?,
    )?;
    json.set(
        "encode",
        lua.create_function(|lua, (v, o): (Value, Option<Table>)| {
            let mut pretty = false;
            for pair in o.iter().flat_map(|o| o.pairs::<String, Value>()) {
                match pair? {
                    (k, Value::Boolean(b)) if k == "pretty" => pretty = b,
                    _ => return Err(mlua::Error::runtime("json.encode takes (value, { pretty = true }?)")),
                }
            }
            let v = from_lua(lua, &v, "", 0).map_err(|e| mlua::Error::runtime(format!("json.encode: {e}")))?;
            if pretty { serde_json::to_string_pretty(&v) } else { serde_json::to_string(&v) }.map_err(mlua::Error::external)
        })?,
    )?;
    shell.set("json", json)?;

    let toml_t = lua.create_table()?;
    toml_t.set(
        "decode",
        lua.create_function(|lua, text: mlua::LuaString| {
            let t = text.to_str().map_err(|_| "bad TOML: it isn't text (UTF-8)".to_string()).and_then(|t| t.parse::<toml::Table>().map_err(|e| format!("bad TOML: {}", e.to_string().trim())));
            match t {
                Ok(t) => answer(lua, Ok(to_lua(lua, &toml_to_json(toml::Value::Table(t)))?)),
                Err(e) => answer(lua, Err(e)),
            }
        })?,
    )?;
    toml_t.set(
        "encode",
        lua.create_function(|lua, t: Table| {
            let bad = |e: String| mlua::Error::runtime(format!("toml.encode: {e}"));
            let v = from_lua(lua, &Value::Table(t), "", 0).map_err(bad)?;
            if !v.is_object() {
                return Err(bad("a TOML file is a table with names, not a list".into()));
            }
            toml::to_string(&v).map_err(|e| bad(e.to_string()))
        })?,
    )?;
    shell.set("toml", toml_t)
}

/// `shell.gzip`: data packed and unpacked, at once or in the background like `shell.fs`
pub fn install_gzip(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    for (name, pack) in [("encode", true), ("decode", false)] {
        let st = st.clone();
        t.set(
            name,
            lua.create_function(move |lua, (data, then): (mlua::LuaString, Option<Function>)| {
                let data = data.as_bytes().to_vec();
                run(lua, &st, plugin, then, true, Ok(move || crate::host::api::web::gzip(&data, pack, MOST).map(Done::Bytes)))
            })?,
        )?;
    }
    Ok(t)
}
