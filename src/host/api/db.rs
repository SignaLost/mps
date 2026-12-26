//! `shell.db`: a plugin's own database (SQLite), a file in its data folder, or one in memory.
//! SQL can't reach any other file: attaching one is refused, and so are extensions and the
//! settings (pragmas) that aren't about the tables.
//!
//! With a function as the last argument, a statement is done in the background: on a thread of the
//! database's own, over a second connection to the file, so nothing waits for it (`Behind`).

use crate::host::{api::files, api::St, Msg, State};
use mlua::{Function, IntoLuaMulti, Lua, MultiValue, Table, UserData, UserDataMethods, Value, Variadic};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::types::{ToSqlOutput, Value as Sql, ValueRef};
use rusqlite::{limits::Limit, Connection, Statement};
use std::cell::{Cell, OnceCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// gets a row of a query, and the columns' names; says whether more are wanted
type OnRow<'a> = dyn FnMut(&rusqlite::Row<'_>, &[String]) -> Result<bool, String> + 'a;

/// how long one statement may take: everything waits for it (less than a plugin's call may, so this ends first)
const PATIENCE: Duration = Duration::from_secs(4);
/// how long one waits for another that writes to the file
const WAIT: Duration = Duration::from_secs(2);
/// both of these, in the background
const PATIENCE_BEHIND: Duration = Duration::from_secs(60);
/// the most a statement in the background gives
const MOST: usize = 256 << 20;

fn err<T>(m: impl Into<String>) -> mlua::Result<T> {
    Err(mlua::Error::runtime(m.into()))
}

fn allowed(c: AuthContext<'_>) -> Authorization {
    match c.action {
        AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
        AuthAction::Function { function_name } if function_name.eq_ignore_ascii_case("load_extension") => Authorization::Deny,
        AuthAction::Pragma { pragma_name, .. } => {
            let fine = ["user_version", "data_version", "foreign_keys", "table_info", "table_xinfo", "index_list", "index_info", "foreign_key_check", "optimize"];
            if fine.iter().any(|f| pragma_name.eq_ignore_ascii_case(f)) { Authorization::Allow } else { Authorization::Deny }
        }
        _ => Authorization::Allow,
    }
}

/// None: in memory. `wait`: how long, for another that writes to it
fn open(path: Option<&Path>, wait: Duration) -> rusqlite::Result<Connection> {
    let c = match path {
        Some(p) => Connection::open(p)?,
        None => Connection::open_in_memory()?,
    };
    c.busy_timeout(wait)?;
    // (a crash loses nothing that was saved; a power cut the last moments at most)
    c.pragma_update(None, "journal_mode", "wal")?;
    c.pragma_update(None, "synchronous", "normal")?;
    c.pragma_update(None, "trusted_schema", false)?;
    c.pragma_update(None, "foreign_keys", true)?;
    // (VACUUM INTO, which writes a file, attaches it: that's refused, too)
    c.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    c.set_prepared_statement_cache_capacity(64);
    // (whether it's a database at all shows with the first look into it)
    c.query_row("select count(*) from sqlite_schema", [], |_| Ok(()))?;
    c.authorizer(Some(allowed));
    Ok(c)
}

/// a connection, and the clock for the statement that runs
struct Line {
    conn: Connection,
    patience: Duration,
    began: Instant,
    /// when the statement that runs has to be done: milliseconds after `began`
    until: Arc<AtomicU64>,
}

struct Db {
    line: Line,
    /// transactions inside each other
    depth: Cell<u32>,
    /// None: in memory, which only this connection sees
    behind: Option<Behind>,
}

/// where statements in the background go
struct Behind {
    st: St,
    plugin: usize,
    path: PathBuf,
    /// to its thread, once there is one (it ends when this does)
    jobs: OnceCell<mpsc::Sender<Job>>,
}

struct Job {
    id: u64,
    what: What,
    sql: String,
    given: Filled,
    /// mps doesn't close before this is written
    _left: Option<files::Left>,
}

/// what's wanted of a statement
#[derive(Clone, Copy, PartialEq)]
pub enum What {
    Run,
    Rows,
    Row,
    Value,
}

/// what a statement in the background gave
pub enum Got {
    Run(u64, i64),
    Rows { what: What, names: Vec<String>, rows: Vec<Vec<Sql>> },
}

/// what stands for `?`, in order, or for `:name`
enum Filled {
    List(Vec<Sql>),
    Names(std::collections::HashMap<String, Sql>),
}

struct Given<'a>(&'a Sql);

impl rusqlite::ToSql for Given<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(ValueRef::from(self.0)))
    }
}

fn to_sql(v: &Value) -> Result<Sql, String> {
    Ok(match v {
        Value::Nil => Sql::Null,
        Value::Boolean(b) => Sql::Integer(*b as i64),
        Value::Integer(i) => Sql::Integer(*i),
        Value::Number(n) if n.fract() == 0.0 && n.abs() < 9.0e15 => Sql::Integer(*n as i64),
        Value::Number(n) => Sql::Real(*n),
        // (bytes that are no text stay bytes)
        Value::String(s) => match s.to_str() {
            Ok(t) => Sql::Text(t.to_string()),
            Err(_) => Sql::Blob(s.as_bytes().to_vec()),
        },
        o => return Err(format!("a {} can't be in a database (shell.json.encode makes text of a table)", o.type_name())),
    })
}

impl Filled {
    fn of(given: &[Value]) -> Result<Filled, String> {
        let [Value::Table(t)] = given else { return Ok(Filled::List(given.iter().map(to_sql).collect::<Result<_, _>>()?)) };
        let mut l = std::collections::HashMap::new();
        for pair in t.pairs::<Value, Value>() {
            let (k, v) = pair.map_err(|e| e.to_string())?;
            l.insert(k.to_string().map_err(|e| e.to_string())?, to_sql(&v)?);
        }
        Ok(Filled::Names(l))
    }
    fn none(&self) -> bool {
        matches!(self, Filled::List(l) if l.is_empty())
    }
}

fn to_lua(lua: &Lua, v: ValueRef<'_>) -> mlua::Result<Value> {
    Ok(match v {
        ValueRef::Null => Value::Nil,
        ValueRef::Integer(i) => Value::Number(i as f64),
        ValueRef::Real(n) => Value::Number(n),
        ValueRef::Text(t) | ValueRef::Blob(t) => Value::String(lua.create_string(t)?),
    })
}

/// fills in what stands for `?`, in order, or for `:name`
fn bind(st: &mut Statement<'_>, given: &Filled) -> Result<(), String> {
    let bad = |e: rusqlite::Error| e.to_string();
    let n = st.parameter_count();
    match given {
        Filled::Names(l) => {
            // (a name that isn't there is NULL)
            for i in 1..=n {
                let Some(name) = st.parameter_name(i).map(|n| n[1..].to_string()) else { return Err("a table fills in names (:name), and this has a \"?\"".into()) };
                st.raw_bind_parameter(i, Given(l.get(&name).unwrap_or(&Sql::Null))).map_err(bad)?;
            }
            for k in l.keys() {
                if st.parameter_index(&format!(":{k}")).map_err(bad)?.is_none() {
                    return Err(format!("there's no :{k} in it"));
                }
            }
        }
        Filled::List(l) if l.len() != n => return Err(format!("it has {n} \"?\", and {} values were given", l.len())),
        Filled::List(l) => {
            for (i, v) in l.iter().enumerate() {
                st.raw_bind_parameter(i + 1, Given(v)).map_err(bad)?;
            }
        }
    }
    Ok(())
}

impl Line {
    fn new(conn: Connection, patience: Duration) -> rusqlite::Result<Line> {
        let (began, until) = (Instant::now(), Arc::new(AtomicU64::new(0)));
        let u = until.clone();
        conn.progress_handler(100_000, Some(move || began.elapsed().as_millis() as u64 > u.load(Relaxed)));
        Ok(Line { conn, patience, began, until })
    }

    fn start(&self) {
        self.until.store((self.began.elapsed() + self.patience).as_millis() as u64, Relaxed);
    }

    /// what went wrong, with the statement
    fn bad(&self, sql: &str, e: impl std::fmt::Display) -> String {
        let sql = sql.split_whitespace().collect::<Vec<_>>().join(" ");
        let cut: String = if sql.chars().count() > 120 { sql.chars().take(119).chain(['…']).collect() } else { sql };
        let why = e.to_string();
        let why = why.strip_prefix("runtime error: ").unwrap_or(&why);
        let why = if why == "interrupted" { format!("it took longer than {} seconds", self.patience.as_secs()) } else { why.to_string() };
        format!("db: {why} (in: {cut})")
    }

    /// `each` gets a row, and says whether more are wanted
    fn query(&self, sql: &str, given: &Filled, each: &mut OnRow<'_>) -> Result<(), String> {
        self.start();
        let mut st = self.conn.prepare_cached(sql).map_err(|e| self.bad(sql, e))?;
        bind(&mut st, given).map_err(|e| self.bad(sql, e))?;
        let names: Vec<String> = st.column_names().iter().map(|n| n.to_string()).collect();
        let mut rows = st.raw_query();
        while let Some(r) = rows.next().map_err(|e| self.bad(sql, e))? {
            if !each(r, &names).map_err(|e| self.bad(sql, e))? {
                break;
            }
        }
        Ok(())
    }

    fn run(&self, sql: &str, given: &Filled) -> Result<(u64, i64), String> {
        self.start();
        // (several statements at once: to make the tables)
        if given.none() {
            self.conn.execute_batch(sql).map_err(|e| self.bad(sql, e))?;
        } else {
            let mut st = self.conn.prepare_cached(sql).map_err(|e| self.bad(sql, e))?;
            bind(&mut st, given).map_err(|e| self.bad(sql, e))?;
            let mut rows = st.raw_query();
            while rows.next().map_err(|e| self.bad(sql, e))?.is_some() {}
        }
        Ok((self.conn.changes(), self.conn.last_insert_rowid()))
    }

    /// a statement whose result goes to another thread
    fn job(&self, j: &Job) -> Result<Got, String> {
        if j.what == What::Run {
            let r = self.run(&j.sql, &j.given);
            // (a "begin" whose "commit" wasn't reached)
            if !self.conn.is_autocommit() {
                let _ = self.conn.execute_batch("rollback");
                return Err(r.err().unwrap_or_else(|| self.bad(&j.sql, "it begins a transaction and doesn't end it")));
            }
            return r.map(|(n, id)| Got::Run(n, id));
        }
        let (mut names, mut rows, mut size) = (vec![], vec![], 0);
        self.query(&j.sql, &j.given, &mut |r, n| {
            if rows.is_empty() {
                names = n.to_vec();
            }
            let row = (0..n.len()).map(|i| r.get_ref(i).map(Sql::from)).collect::<Result<Vec<Sql>, _>>().map_err(|e| e.to_string())?;
            size += row.iter().map(|v| size_of::<Sql>() + match v { Sql::Text(t) => t.len(), Sql::Blob(b) => b.len(), _ => 0 }).sum::<usize>();
            if size > MOST {
                return Err(format!("it gives more than {} MiB", MOST >> 20));
            }
            rows.push(row);
            Ok(j.what == What::Rows)
        })?;
        Ok(Got::Rows { what: j.what, names, rows })
    }
}

impl Behind {
    fn send(&self, what: What, sql: String, given: Filled, f: Function) -> Result<(), String> {
        let mut s = self.st.borrow_mut();
        let jobs = match self.jobs.get() {
            Some(j) => j,
            None => {
                let (tx, rx) = mpsc::channel::<Job>();
                let (path, to_host) = (self.path.clone(), s.to_host.clone());
                std::thread::Builder::new()
                    .name("database".into())
                    .spawn(move || {
                        let line = open(Some(&path), PATIENCE_BEHIND).and_then(|c| Line::new(c, PATIENCE_BEHIND)).map_err(|e| format!("{}: {e}", path.display()));
                        for j in rx {
                            let result = line.as_ref().map_err(String::clone).and_then(|l| l.job(&j));
                            let _ = to_host.send(Msg::DbReply { id: j.id, result });
                        }
                    })
                    .map_err(|e| e.to_string())?;
                self.jobs.get_or_init(|| tx)
            }
        };
        let id = s.id();
        s.answers.insert(id, (self.plugin, f));
        let left = (what == What::Run).then(|| s.workers.also());
        jobs.send(Job { id, what, sql, given, _left: left }).map_err(|_| "the database's thread is gone".into())
    }
}

/// what the function of a statement in the background is called with
pub fn results(lua: &Lua, got: &Result<Got, String>) -> mlua::Result<MultiValue> {
    let v = match got {
        Err(e) => return (Value::Nil, e.as_str()).into_lua_multi(lua),
        Ok(Got::Run(n, id)) => return (*n, *id).into_lua_multi(lua),
        Ok(Got::Rows { what: What::Value, rows, .. }) => match rows.first().and_then(|r| r.first()) {
            Some(v) => to_lua(lua, v.into())?,
            None => Value::Nil,
        },
        Ok(Got::Rows { what, names, rows }) => {
            let table = |r: &Vec<Sql>| {
                let t = lua.create_table_with_capacity(0, names.len())?;
                for (n, v) in names.iter().zip(r) {
                    t.raw_set(n.as_str(), to_lua(lua, v.into())?)?;
                }
                Ok::<_, mlua::Error>(t)
            };
            if *what == What::Row {
                rows.first().map(table).transpose()?.map_or(Value::Nil, Value::Table)
            } else {
                let out = lua.create_table_with_capacity(rows.len(), 0)?;
                for (i, r) in rows.iter().enumerate() {
                    out.raw_set(i + 1, table(r)?)?;
                }
                Value::Table(out)
            }
        }
    };
    v.into_lua_multi(lua)
}

impl Db {
    /// what a call was given to fill in, unless a function gets the result: then it's on its way
    fn here(&self, what: What, sql: &str, mut given: Variadic<Value>) -> mlua::Result<Option<Filled>> {
        let bad = |e: String| mlua::Error::runtime(self.line.bad(sql, e));
        let then = match given.last() {
            Some(Value::Function(f)) => Some(f.clone()),
            _ => None,
        };
        let Some(f) = then else { return Filled::of(&given).map(Some).map_err(bad) };
        given.pop();
        let Some(b) = &self.behind else { return Err(bad("a database in memory can't be used in the background".into())) };
        if self.depth.get() > 0 {
            return Err(bad("it would be done outside this transaction, in the background".into()));
        }
        Filled::of(&given).and_then(|g| b.send(what, sql.to_string(), g, f)).map_err(bad)?;
        Ok(None)
    }

    fn plain(&self, sql: &str) -> mlua::Result<()> {
        self.line.run(sql, &Filled::List(vec![])).map(|_| ()).map_err(mlua::Error::runtime)
    }
}

fn row_of(lua: &Lua, r: &rusqlite::Row<'_>, names: &[String]) -> mlua::Result<Table> {
    let t = lua.create_table_with_capacity(0, names.len())?;
    for (i, n) in names.iter().enumerate() {
        t.raw_set(n.as_str(), to_lua(lua, r.get_ref(i).map_err(mlua::Error::external)?)?)?;
    }
    Ok(t)
}

impl UserData for Db {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        let no = mlua::Error::runtime::<String>;
        let lost = |e: mlua::Error| e.to_string();
        // db:run(sql, ...): how many rows changed, and the last new one's id
        m.add_method("run", move |lua, db, (sql, given): (String, Variadic<Value>)| {
            let Some(g) = db.here(What::Run, &sql, given)? else { return Ok(MultiValue::new()) };
            db.line.run(&sql, &g).map_err(no)?.into_lua_multi(lua)
        });
        // db:rows(sql, ...): a list of tables, by the columns' names
        m.add_method("rows", move |lua, db, (sql, given): (String, Variadic<Value>)| {
            let Some(g) = db.here(What::Rows, &sql, given)? else { return Ok(None) };
            let (out, mut n) = (lua.create_table()?, 0);
            db.line
                .query(&sql, &g, &mut |r, names| {
                    n += 1;
                    out.raw_set(n, row_of(lua, r, names).map_err(lost)?).map_err(lost)?;
                    Ok(true)
                })
                .map_err(no)?;
            Ok(Some(out))
        });
        // db:row(sql, ...): the first one, or nil
        m.add_method("row", move |lua, db, (sql, given): (String, Variadic<Value>)| {
            let Some(g) = db.here(What::Row, &sql, given)? else { return Ok(None) };
            let mut out = None;
            db.line
                .query(&sql, &g, &mut |r, names| {
                    out = Some(row_of(lua, r, names).map_err(lost)?);
                    Ok(false)
                })
                .map_err(no)?;
            Ok(out)
        });
        // db:value(sql, ...): the first column of that
        m.add_method("value", move |lua, db, (sql, given): (String, Variadic<Value>)| {
            let Some(g) = db.here(What::Value, &sql, given)? else { return Ok(Value::Nil) };
            let mut out = Value::Nil;
            db.line
                .query(&sql, &g, &mut |r, _| {
                    out = to_lua(lua, r.get_ref(0).map_err(|e| e.to_string())?).map_err(lost)?;
                    Ok(false)
                })
                .map_err(no)?;
            Ok(out)
        });
        // db:transaction(fn): all of what fn does, or nothing if it fails. Gives what fn gives
        m.add_method("transaction", |_, db, f: Function| {
            let depth = db.depth.get();
            let (begin, commit, back) = match depth {
                0 => ("begin immediate", "commit", "rollback"),
                _ => ("savepoint mps", "release mps", "rollback to mps; release mps"),
            };
            db.plain(begin)?;
            db.depth.set(depth + 1);
            let r = f.call::<MultiValue>(()).and_then(|v| db.plain(commit).map(|_| v));
            db.depth.set(depth);
            if r.is_err() {
                let _ = db.plain(back);
            }
            r
        });
    }
}

/// shell.db.open("library"): <the plugin's data folder>/library.db; without a name: in memory
pub fn install(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    let s = st.clone();
    t.set(
        "open",
        lua.create_function(move |_, (name, o): (Option<String>, Option<Table>)| {
            // { cache = true }: in the cache folder, for what can be had again
            let mut cache = false;
            if let Some(o) = &o {
                for pair in o.pairs::<String, Value>() {
                    match pair? {
                        (k, v) if k == "cache" => cache = matches!(v, Value::Boolean(true)),
                        (k, _) => return err(format!("db.open: there's no option \"{k}\"; there's cache")),
                    }
                }
            }
            let path = match &name {
                None => None,
                Some(n) if !n.is_empty() && n.len() < 100 && n.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)) => {
                    let s: &State = &s.borrow();
                    let folder = if cache { &s.paths.cache } else { &s.paths.data };
                    Some(folder.join(&s.plugins[plugin].name).join(format!("{n}.db")))
                }
                Some(n) => return err(format!("db.open: \"{n}\" isn't a name for a database: letters, digits, _ and - only")),
            };
            // (what's wrong on the disk is a result, not a mistake)
            if let Some(d) = path.as_ref().and_then(|p| p.parent()) {
                if let Err(e) = std::fs::create_dir_all(d) {
                    return Ok((None, Some(format!("{}: {e}", d.display()))));
                }
            }
            match open(path.as_deref(), WAIT).and_then(|c| Line::new(c, PATIENCE)) {
                Ok(line) => {
                    let behind = path.map(|path| Behind { st: s.clone(), plugin, path, jobs: OnceCell::new() });
                    Ok((Some(Db { line, depth: Cell::new(0), behind }), None))
                }
                Err(e) => Ok((None, Some(format!("{}: {e}", path.map_or("a database in memory".into(), |p| p.display().to_string()))))),
            }
        })?,
    )?;
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lua() -> Lua {
        let lua = Lua::new();
        lua.globals().set("db", Db { line: Line::new(open(None, WAIT).unwrap(), PATIENCE).unwrap(), depth: Cell::new(0), behind: None }).unwrap();
        lua
    }
    fn fails(lua: &Lua, code: &str) -> String {
        lua.load(code).exec().err().unwrap_or_else(|| panic!("{code} went through")).to_string()
    }

    #[test]
    fn reading_and_writing() {
        lua()
            .load(
                r#"
                db:run("create table t (id integer primary key, name text, n real); create index i on t(name)")
                local changed, id = db:run("insert into t (name, n) values (?, ?)", "a", 1.5)
                assert(changed == 1 and id == 1)
                db:run("insert into t (name, n) values (:name, :n)", { name = "b" })
                local rows = db:rows("select * from t order by id")
                assert(#rows == 2 and rows[1].name == "a" and rows[1].n == 1.5 and rows[2].n == nil)
                assert(db:row("select * from t where name = ?", "x") == nil)
                assert(db:value("select count(*) from t") == 2)
                assert(db:value("select ?", "\xff\0x") == "\xff\0x")
                db:run("pragma user_version = 3")
                assert(db:value("pragma user_version") == 3)
                local ok = pcall(db.transaction, db, function()
                    db:run("delete from t")
                    error("no")
                end)
                assert(not ok and db:value("select count(*) from t") == 2)
                local v = db:transaction(function()
                    db:run("insert into t (name) values ('c')")
                    pcall(db.transaction, db, function() db:run("delete from t") error("no") end)
                    return 7
                end)
                assert(v == 7 and db:value("select count(*) from t") == 3)
                "#,
            )
            .exec()
            .unwrap();
    }

    #[test]
    fn mistakes() {
        let l = lua();
        l.load("db:run('create table t (a)')").exec().unwrap();
        assert!(fails(&l, "db:run('insert into t values (?)', {1})").contains("a table fills in names"));
        assert!(fails(&l, "db:run('insert into t values (?)', 1, 2)").contains("1 \"?\", and 2 values"));
        assert!(fails(&l, "db:run('insert into t values (:a)', { b = 1 })").contains("no :b"));
        assert!(fails(&l, "db:rows('select nope from t')").contains("no such column: nope"));
        assert!(fails(&l, "db:run('insert into t values (?)', print, 1)").contains("can't be in a database"));
        assert!(fails(&l, "db:rows('select * from t', print)").contains("in memory can't be used in the background"));
    }

    #[test]
    fn no_other_file() {
        let l = lua();
        let dir = std::env::temp_dir().join(format!("mps-db-{}", std::process::id()));
        let file = dir.display();
        for sql in [
            format!("attach '{file}' as x"),
            format!("vacuum into '{file}'"),
            "select load_extension('x')".into(),
            "pragma journal_mode = delete".into(),
            "pragma writable_schema = 1".into(),
            format!("pragma temp_store_directory = '{file}'"),
        ] {
            fails(&l, &format!("db:run([[{sql}]])"));
            fails(&l, &format!("db:rows([[{sql}]])"));
            assert!(!dir.exists(), "{sql}");
        }
    }
}
