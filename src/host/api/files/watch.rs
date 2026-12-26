//! `shell.fs.watch`: tells a plugin what changed in a folder, or that a file did. The kernel says so (inotify) to one
//! thread, for every plugin's; what comes close together is told at once.

use crate::host::api::St;
use crate::host::trust::{held, paths};
use crate::host::Msg;
use mlua::{Function, Lua, Table, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{Error, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// told once nothing more has come for so long, or after this much at most
const QUIET: Duration = Duration::from_millis(300);
const LATEST: Duration = Duration::from_secs(2);
/// (a file counts once whoever wrote it has closed it)
const WHAT: u32 = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_ONLYDIR;

type Skip = Box<dyn Fn(&Path) -> bool + Send>;

enum Order {
    Watch { id: u64, folder: PathBuf, shown: PathBuf, only: Option<Vec<u8>>, deep: bool, skip: Skip },
    Forget(u64),
}

/// the plugins' thread's side
#[derive(Default)]
pub struct Watches {
    all: HashMap<u64, (usize, Function)>,
    thread: Option<(mpsc::Sender<Order>, File)>,
}

impl Watches {
    fn order(&mut self, o: Order, to_host: &mpsc::Sender<Msg>) -> Result<(), String> {
        if self.thread.is_none() {
            // Safety: plain calls; the descriptors are ours
            let (fd, bell) = unsafe { (libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC), libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC)) };
            let e = Error::last_os_error();
            let own = |fd: i32| (fd >= 0).then(|| unsafe { File::from_raw_fd(fd) });
            let (Some(kernel), Some(bell)) = (own(fd), own(bell)) else { return Err(format!("watching isn't possible: {e}")) };
            let (tx, rx) = mpsc::channel();
            let (bell2, to_host) = (bell.try_clone().map_err(|e| e.to_string())?, to_host.clone());
            std::thread::Builder::new().name("watch".into()).spawn(move || Watcher { kernel, bell: bell2, to_host, places: HashMap::new(), watched: HashMap::new() }.run(rx)).map_err(|e| e.to_string())?;
            self.thread = Some((tx, bell));
        }
        let (tx, bell) = self.thread.as_ref().unwrap();
        let _ = tx.send(o);
        let _ = (&*bell).write(&1u64.to_ne_bytes());
        Ok(())
    }
    pub fn of(&self, id: u64) -> Option<(usize, Function)> {
        self.all.get(&id).cloned()
    }
    pub fn stop(&mut self, id: u64) {
        if let (Some(_), Some((tx, bell))) = (self.all.remove(&id), &self.thread) {
            let _ = tx.send(Order::Forget(id));
            let _ = (&*bell).write(&1u64.to_ne_bytes());
        }
    }
    pub fn stop_plugin(&mut self, plugin: usize) {
        for id in self.all.iter().filter(|(_, w)| w.0 == plugin).map(|(id, _)| *id).collect::<Vec<_>>() {
            self.stop(id);
        }
    }
}

struct Watched {
    shown: PathBuf,
    /// a file: only its name counts
    only: Option<Vec<u8>>,
    deep: bool,
    skip: Skip,
    changed: BTreeSet<PathBuf>,
    /// when the first of those came, and the last
    since: Option<(Instant, Instant)>,
}

struct Watcher {
    kernel: File,
    bell: File,
    to_host: mpsc::Sender<Msg>,
    /// folders by the kernel's number: for whom, where they are, and what the plugin calls them
    places: HashMap<i32, Vec<(u64, PathBuf, PathBuf)>>,
    watched: HashMap<u64, Watched>,
}

impl Watcher {
    fn run(mut self, orders: mpsc::Receiver<Order>) {
        loop {
            let now = Instant::now();
            let due = self.watched.values().filter_map(|w| w.since).map(|(first, last)| (last + QUIET).min(first + LATEST)).min();
            let wait = due.map_or(-1, |d| d.saturating_duration_since(now).as_millis() as i32 + 1);
            let mut fds = [&self.kernel, &self.bell].map(|f| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            // Safety: two descriptors, both open
            unsafe { libc::poll(fds.as_mut_ptr(), 2, wait) };
            let _ = (&self.bell).read(&mut [0; 8]);
            loop {
                match orders.try_recv() {
                    Ok(Order::Watch { id, folder, shown, only, deep, skip }) => {
                        self.watched.insert(id, Watched { shown: shown.clone(), only, deep, skip, changed: BTreeSet::new(), since: None });
                        if let Err(e) = self.add(id, &folder, &shown, false) {
                            let _ = self.to_host.send(Msg::Changed { id, paths: Err(format!("{}: {e}", shown.display())) });
                        }
                    }
                    Ok(Order::Forget(id)) => {
                        self.watched.remove(&id);
                        self.leave(id, None);
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    // (mps closes)
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
            }
            self.events();
            let now = Instant::now();
            for (id, w) in &mut self.watched {
                if w.since.take_if(|(first, last)| now >= (*last + QUIET).min(*first + LATEST)).is_some() {
                    let paths = std::mem::take(&mut w.changed).into_iter().map(|p| p.into_os_string().into_vec()).collect();
                    let _ = self.to_host.send(Msg::Changed { id: *id, paths: Ok(paths) });
                }
            }
        }
    }

    /// watches a folder, and with `deep` those in it (not where links lead). `tell`: what's in it is news
    fn add(&mut self, id: u64, folder: &Path, shown: &Path, tell: bool) -> std::io::Result<()> {
        let f = held::open(folder, libc::O_RDONLY | libc::O_DIRECTORY)?;
        let way = held::way(&f);
        let name = std::ffi::CString::new(way.as_os_str().as_bytes())?;
        // Safety: `name` outlasts the call
        let n = unsafe { libc::inotify_add_watch(self.kernel.as_raw_fd(), name.as_ptr(), WHAT) };
        if n < 0 {
            let e = Error::last_os_error();
            return Err(if e.raw_os_error() == Some(libc::ENOSPC) { Error::other("there are more folders than the system lets a user watch (fs.inotify.max_user_watches)") } else { e });
        }
        let here = self.places.entry(n).or_default();
        here.retain(|(i, p, _)| *i != id || p != folder);
        here.push((id, folder.into(), shown.into()));
        if !self.watched[&id].deep && !tell {
            return Ok(());
        }
        for e in std::fs::read_dir(&way)?.flatten() {
            let (name, is_folder) = (e.file_name(), e.file_type().is_ok_and(|t| t.is_dir()));
            let (at, shown) = (folder.join(&name), shown.join(&name));
            if tell {
                self.note(id, shown.clone());
            }
            if is_folder && self.watched[&id].deep && !(self.watched[&id].skip)(&at) {
                match self.add(id, &at, &shown, tell) {
                    Err(e) if e.kind() == std::io::ErrorKind::Other => return Err(e),
                    // (one that can't be read, or is gone again)
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// stops watching for one: everything, or a folder with those in it
    fn leave(&mut self, id: u64, folder: Option<&Path>) {
        let kernel = self.kernel.as_raw_fd();
        self.places.retain(|n, l| {
            l.retain(|(i, p, _)| *i != id || folder.is_some_and(|f| !p.starts_with(f)));
            if l.is_empty() {
                // Safety: a plain call
                unsafe { libc::inotify_rm_watch(kernel, *n) };
            }
            !l.is_empty()
        });
    }

    fn note(&mut self, id: u64, path: PathBuf) {
        let Some(w) = self.watched.get_mut(&id) else { return };
        w.changed.insert(path);
        let now = Instant::now();
        w.since = Some((w.since.map_or(now, |s| s.0), now));
    }

    fn events(&mut self) {
        const HEAD: usize = size_of::<libc::inotify_event>();
        let mut buf = vec![0u8; 64 << 10];
        while let Ok(n) = (&self.kernel).read(&mut buf) {
            let mut at = 0;
            while at + HEAD <= n {
                // Safety: the kernel wrote one there; it may not be aligned in our bytes
                let e: libc::inotify_event = unsafe { std::ptr::read_unaligned(buf[at..].as_ptr().cast()) };
                let name = &buf[at + HEAD..at + HEAD + e.len as usize];
                let name = &name[..name.iter().position(|b| *b == 0).unwrap_or(name.len())];
                at += HEAD + e.len as usize;
                self.event(&e, name);
            }
            if n == 0 {
                break;
            }
        }
    }

    fn event(&mut self, e: &libc::inotify_event, name: &[u8]) {
        if e.mask & libc::IN_Q_OVERFLOW != 0 {
            // (more than the kernel keeps: the folder itself stands for all of it)
            for (id, shown) in self.watched.iter().map(|(id, w)| (*id, w.shown.clone())).collect::<Vec<_>>() {
                self.note(id, shown);
            }
            return;
        }
        let Some(places) = self.places.get(&e.wd).cloned() else { return };
        if e.mask & libc::IN_IGNORED != 0 {
            self.places.remove(&e.wd);
            return;
        }
        for (id, folder, shown) in places {
            let Some(w) = self.watched.get(&id) else { continue };
            if name.is_empty() {
                // (it went itself: for one inside another, the other tells)
                if shown == w.shown || w.only.is_some() {
                    self.note(id, w.shown.clone());
                }
                continue;
            }
            if w.only.as_ref().is_some_and(|o| o != name) {
                continue;
            }
            let name = std::ffi::OsStr::from_bytes(name);
            let (at, shown, deep) = (folder.join(name), if w.only.is_some() { w.shown.clone() } else { shown.join(name) }, w.deep && !(w.skip)(&folder.join(name)));
            self.note(id, shown.clone());
            if e.mask & libc::IN_ISDIR != 0 && deep {
                if e.mask & (libc::IN_MOVED_FROM | libc::IN_DELETE) != 0 {
                    self.leave(id, Some(&at));
                } else if e.mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0 {
                    if let Err(e) = self.add(id, &at, &shown, true) {
                        if e.kind() == std::io::ErrorKind::Other {
                            eprintln!("[mps] watching {}: {e}", shown.display());
                        }
                    }
                }
            }
        }
    }
}

/// shell.fs.watch(path, { deep = true }?, function(paths, err))
pub fn install(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Function> {
    let st = st.clone();
    lua.create_function(move |lua, (path, a, b): (mlua::LuaString, Value, Option<Function>)| {
        let how = || mlua::Error::runtime("fs.watch takes (path, { deep = true }?, function)");
        let (deep, f) = match (a, b) {
            (Value::Function(f), None) => (false, f),
            (Value::Table(t), Some(f)) => {
                let mut deep = false;
                for pair in t.pairs::<String, Value>() {
                    match pair? {
                        (k, Value::Boolean(b)) if k == "deep" => deep = b,
                        _ => return Err(how()),
                    }
                }
                (deep, f)
            }
            _ => return Err(how()),
        };
        let mut s = st.borrow_mut();
        let s = &mut *s;
        let (id, tx) = (s.id(), s.to_host.clone());
        s.watches.all.insert(id, (plugin, f));
        let given = path.as_bytes();
        let done = (|| {
            let shown = paths::full(s, plugin, &given)?;
            let at = paths::may_read(s, plugin, &given, "see what changes in")?;
            let m = held::open(&at, libc::O_PATH).and_then(|f| f.metadata()).map_err(|e| format!("{}: {e}", shown.display()))?;
            let skip: Skip = Box::new(paths::kept_from(s, plugin));
            let (folder, only) = match (m.is_dir(), at.parent(), at.file_name()) {
                (false, Some(up), Some(name)) => (up.to_path_buf(), Some(name.as_bytes().to_vec())),
                _ => (at, None),
            };
            let deep = deep && only.is_none();
            s.watches.order(Order::Watch { id, folder, shown, only, deep, skip }, &tx)
        })();
        if let Err(e) = done {
            let _ = tx.send(Msg::Changed { id, paths: Err(e) });
        }
        let st = st.clone();
        crate::host::api::handle(lua, "cancel", move || st.borrow_mut().watches.stop(id))
    })
}

/// a list of paths, or what went wrong (then it's over)
pub fn results(lua: &Lua, r: &Result<Vec<Vec<u8>>, String>) -> mlua::Result<mlua::MultiValue> {
    use mlua::IntoLuaMulti;
    match r {
        Ok(l) => {
            let t: Table = lua.create_table()?;
            for p in l {
                t.raw_push(lua.create_string(p)?)?;
            }
            t.into_lua_multi(lua)
        }
        Err(e) => (Value::Nil, e.as_str()).into_lua_multi(lua),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn changes_are_told() {
        let d = fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("mps-watch-test-{}", std::process::id()));
        fs::create_dir_all(d.join("a/b")).unwrap();
        fs::create_dir_all(d.join("closed")).unwrap();
        let (tx, rx) = mpsc::channel();
        let mut w = Watches::default();
        let lua = Lua::new();
        for (id, folder, only, deep) in [(1, d.clone(), None, true), (2, d.clone(), None, false), (3, d.join("a"), Some(b"f".to_vec()), false)] {
            w.all.insert(id, (0, lua.create_function(|_, ()| Ok(())).unwrap()));
            let shown = if only.is_some() { folder.join("f") } else { folder.clone() };
            w.order(Order::Watch { id, folder, shown, only, deep, skip: Box::new(|p| p.ends_with("closed")) }, &tx).unwrap();
        }
        let told = |most: Duration| {
            let (end, mut out) = (Instant::now() + most, HashMap::<u64, Vec<String>>::new());
            while let Ok(Msg::Changed { id, paths }) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
                out.entry(id).or_default().extend(paths.unwrap().into_iter().map(|p| Path::new(std::ffi::OsStr::from_bytes(&p)).strip_prefix(&d).unwrap().to_string_lossy().into_owned()));
            }
            out
        };
        std::thread::sleep(Duration::from_millis(100));
        // folders made with things in them are gone into, too
        fs::create_dir_all(d.join("new/x")).unwrap();
        fs::write(d.join("new/x/1"), "1").unwrap();
        fs::write(d.join("a/f"), "f").unwrap();
        fs::write(d.join("a/g"), "g").unwrap();
        fs::write(d.join("closed/secret"), "s").unwrap();
        let t = told(Duration::from_millis(700));
        assert_eq!(t[&1], ["a/f", "a/g", "new", "new/x", "new/x/1"]);
        assert_eq!(t[&2], ["new"]);
        assert_eq!(t[&3], ["a/f"]);
        // one that was moved goes by its new name
        fs::rename(d.join("new"), d.join("old")).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        fs::write(d.join("old/x/2"), "2").unwrap();
        let t = told(Duration::from_millis(700));
        assert_eq!(t[&1], ["new", "old", "old/x", "old/x/1", "old/x/2"]);
        w.stop(1);
        fs::remove_file(d.join("old/x/1")).unwrap();
        fs::remove_file(d.join("a/f")).unwrap();
        let t = told(Duration::from_millis(700));
        assert!(!t.contains_key(&1) && !t.contains_key(&2) && t[&3] == ["a/f"]);
        for f in ["old/x/2", "a/g", "closed/secret"] {
            fs::remove_file(d.join(f)).unwrap();
        }
        for f in ["old/x", "old", "a/b", "a", "closed", ""] {
            fs::remove_dir(d.join(f)).unwrap();
        }
    }
}
