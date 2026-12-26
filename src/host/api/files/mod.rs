//! Files: `shell.fs`. Which paths a plugin may read and write without asking is decided in trust/paths.rs:
//!
//! Free are the plugin's own folder (reading only: what the user installed stays as it was
//! installed), its data and cache folders, and what the user picked: files chosen in a dialog
//! the plugin opened (desktop/dialog.rs), or dropped on the window. Anything else asks for
//! "read_files" or "write_files". mps's config folder and the plugins can't be written at
//! all: the trust list and the code it speaks for are in there.
//!
//! Where a path really leads decides (links are followed first), and a plugin isn't told
//! whether something exists before it may look.
//!
//! Every call takes a function as its last argument, too: the work is then done on a thread
//! of the plugin's own, in the order it was asked for, and the function gets the result.

pub mod data;
mod dialogs;
pub mod open;
pub mod watch;

use crate::host::api::St;
use crate::host::trust::paths::{holds_home, home};
use crate::host::Msg;
use mlua::{ffi, Function, Lua, MultiValue, Table, Value, Variadic};
use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{atomic, mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, UNIX_EPOCH};
use crate::host::trust::held;
pub use crate::host::trust::paths::{full, may_read, may_write, real};
pub use data::install_gzip;
pub use dialogs::install_dialogs;
pub use open::install_open;

/// the largest file `read` gives
const MOST: u64 = 256 << 20;

/// something the user picked: it, and what's in it, may be used without asking
pub struct Picked {
    /// None: every plugin (dropped on the window)
    pub plugin: Option<usize>,
    /// where it really is
    pub path: PathBuf,
    /// saved to, not only read
    pub write: bool,
}

/// something in a folder, or a file asked about
pub struct Entry {
    name: Vec<u8>,
    path: Vec<u8>,
    kind: &'static str,
    size: u64,
    time: f64,
    link: bool,
}

/// what a call gives back
pub enum Done {
    /// it was done
    Yes,
    /// it wasn't, because the user changed their mind
    No,
    Bytes(Vec<u8>),
    List(Vec<Entry>),
    /// one file, and where it really is, links followed
    Info(Entry, PathBuf),
    Media(Box<crate::media::Info>),
    Times(Vec<f64>),
    Number(f64),
}

fn entry(shown: &Path, link: bool, m: Option<Metadata>) -> Entry {
    Entry {
        name: shown.file_name().unwrap_or(shown.as_os_str()).as_bytes().to_vec(),
        path: shown.as_os_str().as_bytes().to_vec(),
        kind: match &m {
            Some(m) if m.is_file() => "file",
            Some(m) if m.is_dir() => "folder",
            _ => "other",
        },
        size: m.as_ref().map_or(0, |m| m.len()),
        time: m.and_then(|m| m.modified().ok()).map_or(0.0, |t| match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs_f64(),
            Err(e) => -e.duration().as_secs_f64(),
        }),
        link,
    }
}

/// names as people order them: "Episode 2" before "Episode 10", whatever the case
fn by_name(a: &[u8], b: &[u8]) -> Ordering {
    let (x, y) = (String::from_utf8_lossy(a).to_lowercase(), String::from_utf8_lossy(b).to_lowercase());
    let (mut p, mut q) = (x.as_str(), y.as_str());
    loop {
        let number = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        let (n, m) = (number(p), number(q));
        let o = if n > 0 && m > 0 {
            let (i, j) = (p[..n].trim_start_matches('0'), q[..m].trim_start_matches('0'));
            let o = i.len().cmp(&j.len()).then_with(|| i.cmp(j));
            (p, q) = (&p[n..], &q[m..]);
            o
        } else {
            let (mut i, mut j) = (p.chars(), q.chars());
            let o = match (i.next(), j.next()) {
                (None, None) => return a.cmp(b),
                (c, d) => c.cmp(&d),
            };
            (p, q) = (i.as_str(), j.as_str());
            o
        };
        if o != Ordering::Equal {
            return o;
        }
    }
}

/// what's in a folder, by name; with `deep`, what's in its folders follows each (folders that
/// are links aren't gone into: they could lead round in a circle, or out of it; nor those `skip` says)
fn list(dir: &Path, shown: &Path, deep: bool, skip: &dyn Fn(&Path) -> bool, out: &mut Vec<Entry>) -> std::io::Result<()> {
    let mut here = vec![];
    let held = held::open(dir, libc::O_RDONLY | libc::O_DIRECTORY)?;
    for e in fs::read_dir(held::way(&held))? {
        let e = e?;
        let link = e.file_type()?.is_symlink();
        here.push(entry(&shown.join(e.file_name()), link, fs::metadata(e.path()).ok()));
    }
    here.sort_by(|a, b| by_name(&a.name, &b.name));
    for e in here {
        let inside = (deep && e.kind == "folder" && !e.link).then(|| OsStr::from_bytes(&e.name).to_os_string()).filter(|n| !skip(&dir.join(n)));
        out.push(e);
        if let Some(n) = inside {
            // (a folder in it that can't be read is listed without what's in it)
            let _ = list(&dir.join(&n), &shown.join(&n), true, skip, out);
        }
    }
    Ok(())
}

fn read(path: &Path) -> std::io::Result<Vec<u8>> {
    // (not waiting: opening a pipe would, until someone writes to it)
    let f = held::open(path, libc::O_RDONLY | libc::O_NONBLOCK)?;
    let m = f.metadata()?;
    if m.is_dir() {
        return Err(std::io::Error::other("that is a folder"));
    }
    if !m.is_file() {
        return Err(std::io::Error::other("that is no ordinary file"));
    }
    let mut data = Vec::with_capacity(m.len().min(MOST) as usize);
    f.take(MOST + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MOST {
        return Err(std::io::Error::other(format!("it's larger than {} MiB", MOST >> 20)));
    }
    Ok(data)
}

/// a name for a file that becomes another once it's whole
fn beside(path: &Path) -> PathBuf {
    static N: atomic::AtomicU64 = atomic::AtomicU64::new(0);
    path.with_file_name(format!(".mps-{}-{}.tmp", std::process::id(), N.fetch_add(1, atomic::Ordering::Relaxed)))
}

/// fills a new file and puts it in the place of `path`: that's never half written. Folders
/// that are missing are made
fn replace(path: &Path, fill: impl FnOnce(&Path) -> std::io::Result<()>) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        held::make_folders(d)?;
    }
    let held = held::hold(path)?;
    let path = &held.path;
    let old = fs::symlink_metadata(path).ok();
    if old.as_ref().is_some_and(|m| !m.is_file()) {
        return Err(std::io::Error::other("there's a folder, or something else that is no file, in its place"));
    }
    let tmp = beside(path);
    let r = fill(&tmp).and_then(|_| {
        if let Some(m) = &old {
            fs::set_permissions(&tmp, m.permissions())?;
        }
        fs::rename(&tmp, path)
    });
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

/// the same, with what `fill` writes into it; gives what that gives
pub fn pour_into<T>(path: &Path, fill: impl FnOnce(&mut fs::File) -> Result<T, String>) -> Result<T, String> {
    let mut out = None;
    let r = replace(path, |tmp| {
        let filled = fill(&mut fs::File::create_new(tmp)?);
        let ok = filled.is_ok();
        out = Some(filled);
        if ok { Ok(()) } else { Err(std::io::Error::other("")) }
    });
    match (r, out) {
        (Err(e), None | Some(Ok(_))) => Err(format!("{}: {e}", path.display())),
        (_, Some(r)) => r,
        (Ok(()), None) => unreachable!(),
    }
}

pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    match replace(path, |tmp| fs::write(tmp, data)) {
        // (a file that may be changed, in a folder that may not)
        Err(e) if e.kind() == ErrorKind::PermissionDenied && path.is_file() => held::open(path, libc::O_WRONLY | libc::O_TRUNC)?.write_all(data),
        r => r,
    }
}

fn append(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        held::make_folders(d)?;
    }
    held::open(path, libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_NONBLOCK)?.write_all(data)
}

fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    let from = held::open(from, libc::O_RDONLY | libc::O_NONBLOCK)?;
    if !from.metadata()?.is_file() {
        return Err(std::io::Error::other("only files can be copied"));
    }
    replace(to, |tmp| fs::copy(held::way(&from), tmp).map(|_| ()))
}

fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(d) = to.parent() {
        held::make_folders(d)?;
    }
    let (from_held, to_held) = (held::hold(from)?, held::hold(to)?);
    match fs::rename(&from_held.path, &to_held.path) {
        // (to another disk)
        Err(e) if e.kind() == ErrorKind::CrossesDevices && fs::symlink_metadata(&from_held.path)?.is_file() => {
            copy(from, to)?;
            fs::remove_file(&from_held.path)
        }
        r => r,
    }
}

fn remove(path: &Path, deep: bool) -> std::io::Result<()> {
    let held = held::hold(path)?;
    if !fs::symlink_metadata(&held.path)?.is_dir() {
        return fs::remove_file(&held.path);
    }
    if !deep {
        return fs::remove_dir(&held.path);
    }
    if holds_home(path, &home()) {
        return Err(std::io::Error::other("the home folder, or one it's in, isn't deleted"));
    }
    fs::remove_dir_all(&held.path)
}

type Job = Box<dyn FnOnce() + Send>;

/// a thread for each plugin that works in the background
#[derive(Default)]
pub struct Workers {
    threads: std::collections::HashMap<usize, mpsc::Sender<Job>>,
    /// how many jobs aren't done yet
    left: Arc<(Mutex<usize>, Condvar)>,
}

/// one job that isn't done yet
pub struct Left(Arc<(Mutex<usize>, Condvar)>);
impl Drop for Left {
    fn drop(&mut self) {
        *self.0 .0.lock().unwrap() -= 1;
        self.0 .1.notify_all();
    }
}

impl Workers {
    fn add(&mut self, plugin: usize, job: Job) -> Result<(), String> {
        if let std::collections::hash_map::Entry::Vacant(v) = self.threads.entry(plugin) {
            let (tx, rx) = mpsc::channel::<Job>();
            let left = self.left.clone();
            std::thread::Builder::new()
                .name("files".into())
                .spawn(move || {
                    for job in rx {
                        job();
                        *left.0.lock().unwrap() -= 1;
                        left.1.notify_all();
                    }
                })
                .map_err(|e| e.to_string())?;
            v.insert(tx);
        }
        *self.left.0.lock().unwrap() += 1;
        self.threads[&plugin].send(job).map_err(|e| e.to_string())
    }

    /// a job on another thread that mps waits for as well, until this is dropped
    pub fn also(&self) -> Left {
        *self.left.0.lock().unwrap() += 1;
        Left(self.left.clone())
    }

    /// before mps closes: what was asked for is still written. Gives the lock's other half, so
    /// the plugins' state isn't held meanwhile
    pub fn rest(&self) -> impl FnOnce() -> bool {
        let left = self.left.clone();
        move || {
            let l = left.0.lock().unwrap();
            let (l, _) = left.1.wait_timeout_while(l, Duration::from_secs(5), |n| *n > 0).unwrap();
            *l == 0
        }
    }
}

fn err<T>(m: impl Into<String>) -> mlua::Result<T> {
    Err(mlua::Error::runtime(m.into()))
}

/// puts an entry's table on Lua's stack.
/// SAFETY: in a protected call, as `exec_raw` makes; nothing here has to be dropped
unsafe fn push(l: *mut ffi::lua_State, e: &Entry) {
    unsafe {
        let text = |t: &[u8]| ffi::lua_pushlstring_(l, t.as_ptr().cast(), t.len());
        ffi::lua_createtable(l, 0, 6);
        text(&e.name);
        ffi::lua_rawsetfield(l, -2, c"name".as_ptr());
        text(&e.path);
        ffi::lua_rawsetfield(l, -2, c"path".as_ptr());
        text(e.kind.as_bytes());
        ffi::lua_rawsetfield(l, -2, c"type".as_ptr());
        ffi::lua_pushnumber(l, e.size as f64);
        ffi::lua_rawsetfield(l, -2, c"size".as_ptr());
        ffi::lua_pushnumber(l, e.time);
        ffi::lua_rawsetfield(l, -2, c"time".as_ptr());
        ffi::lua_pushboolean(l, e.link as _);
        ffi::lua_rawsetfield(l, -2, c"link".as_ptr());
    }
}

fn table_of(lua: &Lua, e: &Entry) -> mlua::Result<Table> {
    // SAFETY: see `push`
    unsafe { lua.exec_raw((), |l| push(l, e)) }
}

/// (all in one call into Lua: a library's folder has thousands, and one call for each value took
/// four times as long)
fn tables_of(lua: &Lua, all: &[Entry]) -> mlua::Result<Table> {
    // SAFETY: see `push`
    unsafe {
        lua.exec_raw((), |l| {
            ffi::lua_createtable(l, all.len() as _, 0);
            for (i, e) in all.iter().enumerate() {
                push(l, e);
                ffi::lua_rawseti_(l, -2, i as i32 + 1);
            }
        })
    }
}

/// a result as Lua gets it: what was asked for, or nil (false, if something was to be done)
/// and why not
pub fn results(lua: &Lua, gives: bool, r: &Result<Done, String>) -> mlua::Result<MultiValue> {
    let v = match r {
        Ok(Done::Yes) => Value::Boolean(true),
        Ok(Done::No) => Value::Boolean(false),
        Ok(Done::Bytes(b)) => Value::String(lua.create_string(b)?),
        Ok(Done::Info(e, real)) => {
            let t = table_of(lua, e)?;
            t.raw_set("real", lua.create_string(real.as_os_str().as_bytes())?)?;
            Value::Table(t)
        }
        Ok(Done::Media(i)) => Value::Table(crate::host::api::media::table_of(lua, i)?),
        Ok(Done::Number(n)) => Value::Number(*n),
        Ok(Done::Times(t)) => Value::Table(lua.create_sequence_from(t.iter().copied())?),
        Ok(Done::List(l)) => Value::Table(tables_of(lua, l)?),
        Err(e) => {
            let no = if gives { Value::Nil } else { Value::Boolean(false) };
            return Ok(MultiValue::from_vec(vec![no, Value::String(lua.create_string(e)?)]));
        }
    };
    Ok(MultiValue::from_vec(vec![v]))
}

/// what a call was given: its texts, its options, and the function that gets the result
struct Given {
    texts: Vec<mlua::LuaString>,
    flag: bool,
    then: Option<Function>,
}

/// `texts`: what each is; `option`: the one switch it has
fn given(name: &str, texts: &[&str], option: Option<&str>, args: Variadic<Value>) -> mlua::Result<Given> {
    let how = || {
        let mut l: Vec<String> = texts.iter().map(|t| t.to_string()).collect();
        l.extend(option.map(|o| format!("{{ {o} = true }}?")));
        format!("fs.{name} takes ({}, function?)", l.join(", "))
    };
    let mut g = Given { texts: vec![], flag: false, then: None };
    let mut args = args.into_iter();
    for t in texts {
        match args.next() {
            Some(Value::String(s)) => g.texts.push(s),
            Some(Value::Table(_)) if *t == "data" => return err(format!("{}: data is a text (shell.json.encode makes one of a table)", how())),
            _ => return err(how()),
        }
    }
    let mut options = true;
    for a in args {
        match a {
            Value::Table(t) if options && option.is_some() => {
                options = false;
                for pair in t.pairs::<String, Value>() {
                    match pair? {
                        (k, Value::Boolean(b)) if Some(k.as_str()) == option => g.flag = b,
                        _ => return err(how()),
                    }
                }
            }
            Value::Function(f) if g.then.is_none() => {
                options = false;
                g.then = Some(f);
            }
            Value::Nil => {}
            _ => return err(how()),
        }
    }
    Ok(g)
}

/// does it now, or in the background if a function is to get the result. `gives`: it's asked
/// for something, so nil stands for nothing
pub fn run(lua: &Lua, st: &St, plugin: usize, then: Option<Function>, gives: bool, job: Result<impl FnOnce() -> Result<Done, String> + Send + 'static, String>) -> mlua::Result<MultiValue> {
    let Some(f) = then else { return results(lua, gives, &job.and_then(|j| crate::host::plugins::watchdog::waiting(j))) };
    let mut s = st.borrow_mut();
    let id = s.id();
    s.answers.insert(id, (plugin, f));
    let tx = s.to_host.clone();
    let tell = move |result| {
        let _ = tx.send(Msg::FileReply { id, gives, result });
    };
    match job {
        Ok(j) => s.workers.add(plugin, Box::new(move || tell(j()))).map_err(mlua::Error::runtime)?,
        Err(e) => tell(Err(e)),
    }
    Ok(MultiValue::new())
}

pub fn install(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    let fs_t = lua.create_table()?;
    let said = |p: &Path, r: std::io::Result<Done>| r.map_err(|e| format!("{}: {e}", p.display()));
    macro_rules! call {
        ($name:literal, $gives:literal, $texts:expr, $option:expr, |$s:ident, $g:ident| $job:expr) => {
            let st = st.clone();
            fs_t.set(
                $name,
                lua.create_function(move |lua, args: Variadic<Value>| {
                    let $g = given($name, $texts, $option, args)?;
                    let job = (|| {
                        let $s = &mut *st.borrow_mut();
                        $job
                    })();
                    run(lua, &st, plugin, $g.then.clone(), $gives, job)
                })?,
            )?;
        };
    }
    call!("read", true, &["path"], None, |s, g| {
        let p = may_read(s, plugin, &g.texts[0].as_bytes(), "read the file")?;
        Ok(move || said(&p, read(&p).map(Done::Bytes)))
    });
    call!("write", false, &["path", "data"], Some("append"), |s, g| {
        let p = may_write(s, plugin, &g.texts[0].as_bytes(), false, "write the file")?;
        let (data, more) = (g.texts[1].as_bytes().to_vec(), g.flag);
        Ok(move || said(&p, if more { append(&p, &data) } else { write_atomic(&p, &data) }.map(|_| Done::Yes)))
    });
    call!("list", true, &["folder"], Some("deep"), |s, g| {
        let shown = full(s, plugin, &g.texts[0].as_bytes())?;
        let p = may_read(s, plugin, &g.texts[0].as_bytes(), "see what's in the folder")?;
        let deep = g.flag;
        // (what it may never read isn't gone into)
        let kept = crate::host::trust::paths::kept_from(s, plugin);
        Ok(move || {
            let mut l = vec![];
            said(&p, list(&p, &shown, deep, &kept, &mut l).map(|_| Done::List(l)))
        })
    });
    call!("info", true, &["path"], None, |s, g| {
        let shown = full(s, plugin, &g.texts[0].as_bytes())?;
        let p = may_read(s, plugin, &g.texts[0].as_bytes(), "look up the file")?;
        Ok(move || {
            let link = fs::symlink_metadata(&shown).is_ok_and(|m| m.is_symlink());
            said(&p, held::open(&p, libc::O_PATH).and_then(|f| f.metadata()).map(|m| Done::Info(entry(&shown, link, Some(m)), p.clone())))
        })
    });
    call!("mkdir", false, &["path"], None, |s, g| {
        let p = may_write(s, plugin, &g.texts[0].as_bytes(), false, "make the folder")?;
        Ok(move || said(&p, held::make_folders(&p).map(|_| Done::Yes)))
    });
    call!("remove", false, &["path"], Some("deep"), |s, g| {
        let deep = g.flag;
        let p = may_write(s, plugin, &g.texts[0].as_bytes(), true, if deep { "delete, with everything in it," } else { "delete" })?;
        Ok(move || said(&p, remove(&p, deep).map(|_| Done::Yes)))
    });
    call!("rename", false, &["from", "to"], None, |s, g| {
        let from = may_write(s, plugin, &g.texts[0].as_bytes(), true, "move")?;
        let to = may_write(s, plugin, &g.texts[1].as_bytes(), true, "move a file to")?;
        Ok(move || said(&from, rename(&from, &to).map(|_| Done::Yes)))
    });
    call!("copy", false, &["from", "to"], None, |s, g| {
        let from = may_read(s, plugin, &g.texts[0].as_bytes(), "copy the file")?;
        let to = may_write(s, plugin, &g.texts[1].as_bytes(), false, "copy a file to")?;
        Ok(move || said(&from, copy(&from, &to).map(|_| Done::Yes)))
    });
    fs_t.set("watch", watch::install(lua, plugin, st)?)?;
    Ok(fs_t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::trust::paths::{real, real_itself};

    #[test]
    fn names_in_order() {
        let mut l: Vec<&[u8]> = vec![b"Episode 10.mkv", b"b", b"episode 2.mkv", b"Episode 02.mkv", b"a", b"Episode 1.mkv", b"B2", b""];
        l.sort_by(|a, b| by_name(a, b));
        assert_eq!(l, [&b""[..], b"a", b"b", b"B2", b"Episode 1.mkv", b"Episode 02.mkv", b"episode 2.mkv", b"Episode 10.mkv"]);
    }

    #[test]
    fn real_paths() {
        let dir = std::env::temp_dir().join(format!("mps-test-real-{}", std::process::id()));
        fs::create_dir_all(dir.join("a")).unwrap();
        let dir = fs::canonicalize(&dir).unwrap();
        std::os::unix::fs::symlink(dir.join("a"), dir.join("link")).unwrap();
        std::os::unix::fs::symlink(dir.join("gone"), dir.join("nowhere")).unwrap();
        assert_eq!(real(&dir.join("link/new/file")).unwrap(), dir.join("a/new/file"));
        assert_eq!(real(&dir.join("a/../b")).unwrap(), dir.join("b"));
        assert!(real(&dir.join("new/../../x")).is_err());
        assert!(real(&dir.join("nowhere")).is_err());
        assert!(real(&dir.join("nowhere/x")).is_err());
        assert_eq!(real_itself(&dir.join("link")).unwrap(), dir.join("link"));
        assert!(real_itself(Path::new("/")).is_err());
        // written whole, over an old one too, with its folders
        let f = dir.join("x/y/z");
        write_atomic(&f, b"one").unwrap();
        write_atomic(&f, b"two").unwrap();
        append(&f, b"!").unwrap();
        assert_eq!(read(&f).unwrap(), b"two!");
        assert_eq!(fs::read_dir(dir.join("x/y")).unwrap().count(), 1);
        for p in ["x/y/z", "link", "nowhere"] {
            fs::remove_file(dir.join(p)).unwrap();
        }
        for p in ["x/y", "x", "a", ""] {
            fs::remove_dir(dir.join(p)).unwrap();
        }
    }
}
