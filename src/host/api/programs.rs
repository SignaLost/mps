//! `shell.run`: other programs, each on a thread of its own. Never through a shell: a program and what it's given, as a
//! list. It's stopped with the plugin that started it, and when mps closes.
//!
//! The permission is for one program, whatever it's given, or for any. What a plugin could write itself is no program the
//! user knows, whatever its name: that takes a Yes for any (`permit`).

use crate::host::api::files::Left;
use crate::host::api::St;
use crate::host::trust::paths;
use crate::host::trust::permission::Kind;
use crate::host::trust::scope::Want;
use crate::host::{log, Msg, State};
use mlua::{Function, Lua, Table, Value, Variadic};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// the most that's kept of what a program writes
const MOST: usize = 64 << 20;
/// between being asked to stop and being made to
const GRACE: Duration = Duration::from_secs(2);

/// what a program that ended left
pub struct Ran {
    /// 0 is fine; 128 and the signal's number if one ended it, as in a shell
    status: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// the programs that run
#[derive(Default)]
pub struct Programs(HashMap<u64, (usize, Arc<AtomicBool>)>);
impl Programs {
    pub fn done(&mut self, id: u64) {
        self.0.remove(&id);
    }
    /// all of them, or one plugin's
    pub fn stop(&mut self, of: Option<usize>) {
        for (_, (_, stop)) in self.0.extract_if(|_, p| of.is_none_or(|of| of == p.0)) {
            stop.store(true, Relaxed);
        }
    }
}

/// the folders programs are found in by their names
fn folders() -> Vec<PathBuf> {
    std::env::var_os("PATH").map(|p| std::env::split_paths(&p).filter(|d| d.is_absolute()).collect()).unwrap_or_default()
}

/// its folder without links, and its own name (which may be a link: some programs go by it)
fn placed(path: &Path) -> Option<PathBuf> {
    Some(std::fs::canonicalize(path.parent()?).ok()?.join(path.file_name()?))
}

/// where a program is: by its name, or a full path
pub fn find(given: &[u8]) -> Result<PathBuf, String> {
    let runs = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    let shown = String::from_utf8_lossy(given);
    let path = match given.strip_prefix(b"~/") {
        Some(rest) => paths::home().join(OsStr::from_bytes(rest)),
        None => PathBuf::from(OsStr::from_bytes(given)),
    };
    if path.is_absolute() {
        return if runs(&path) { placed(&path).ok_or(format!("{shown}: no such program")) } else { Err(format!("{shown}: no such program")) };
    }
    if given.is_empty() || given.contains(&b'/') {
        return Err(format!("\"{shown}\": give a program's name, or its full path"));
    }
    folders().iter().map(|d| d.join(&path)).find(|p| runs(p)).and_then(|p| placed(&p)).ok_or(format!("{shown} isn't installed"))
}

/// whether that's what running this name would start
pub fn goes_by(path: &Path, name: &str) -> bool {
    path.file_name().is_some_and(|n| n.as_bytes() == name.as_bytes()) && find(name.as_bytes()).is_ok_and(|p| p == path)
}

/// what running it takes: a Yes for this program, or for any if the plugin could write it
pub fn want(s: &State, plugin: usize, path: &Path) -> Want {
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.into());
    let its = |p: &Path| paths::allowed(s, plugin, p.as_os_str().as_bytes(), true).map_or(true, |a| a == Some(true));
    if its(path) || its(&real) { Want::Anything } else { Want::Program(path.into()) }
}

/// asks, if it must
pub fn permit(s: &mut State, plugin: usize, path: &Path) -> Result<(), String> {
    let want = want(s, plugin, path);
    s.permit(plugin, Kind::Programs, "run any program, now", &path.to_string_lossy(), want)
}

/// everything that comes, into `to`; false if it's too much
fn drain(mut from: impl Read, to: &Mutex<Vec<u8>>) -> bool {
    let mut buf = vec![0; 64 << 10];
    loop {
        match from.read(&mut buf) {
            Ok(0) => return true,
            Ok(n) => {
                let mut to = to.lock().unwrap();
                if to.len() + n > MOST {
                    return false;
                }
                to.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return true,
        }
    }
}

/// to it and those it started
fn signal(c: &Child, signal: i32) {
    // Safety: it's not been waited for yet, so the number is still its own; it leads its group (`process_group(0)`)
    unsafe { libc::kill(-(c.id() as i32), signal) };
}

fn run(mut c: Command, input: Option<Vec<u8>>, timeout: Option<Duration>, stop: &AtomicBool) -> Result<Ran, String> {
    let start = Instant::now();
    let name = c.get_program().to_string_lossy().into_owned();
    let mut child = c.spawn().map_err(|e| format!("{name}: {e}"))?;
    if let (Some(data), Some(mut to)) = (input, child.stdin.take()) {
        // (it may stop reading: its choice)
        std::thread::spawn(move || to.write_all(&data));
    }
    let (out, err, full) = (Arc::<Mutex<Vec<u8>>>::default(), Arc::<Mutex<Vec<u8>>>::default(), Arc::<AtomicBool>::default());
    let reader = |from: Box<dyn Read + Send>, to: &Arc<Mutex<Vec<u8>>>| {
        let (to, full) = (to.clone(), full.clone());
        std::thread::spawn(move || {
            if !drain(from, &to) {
                full.store(true, Relaxed);
            }
        })
    };
    let readers = [reader(Box::new(child.stdout.take().unwrap()), &out), reader(Box::new(child.stderr.take().unwrap()), &err)];
    let mut why: Option<(String, Instant, bool)> = None;
    let mut nap = Duration::from_millis(1);
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| format!("{name}: {e}"))? {
            break s;
        }
        match &mut why {
            None => {
                let reason = if stop.load(Relaxed) {
                    "stopped".to_string()
                } else if full.load(Relaxed) {
                    format!("{name} wrote more than {} MiB", MOST >> 20)
                } else if timeout.is_some_and(|t| start.elapsed() >= t) {
                    format!("{name} took longer than its timeout")
                } else {
                    std::thread::sleep(nap);
                    nap = (nap * 2).min(Duration::from_millis(30));
                    continue;
                };
                signal(&child, libc::SIGTERM);
                why = Some((reason, Instant::now(), false));
            }
            Some((_, since, killed)) if !*killed && since.elapsed() >= GRACE => {
                signal(&child, libc::SIGKILL);
                *killed = true;
            }
            _ => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    if let Some((why, ..)) = why {
        return Err(why);
    }
    // (one it left behind may hold the pipes open: what's there by then is what it wrote)
    let ended = Instant::now();
    while ended.elapsed() < Duration::from_millis(500) && !readers.iter().all(|r| r.is_finished()) {
        std::thread::sleep(Duration::from_millis(1));
    }
    if full.load(Relaxed) {
        return Err(format!("{name} wrote more than {} MiB", MOST >> 20));
    }
    let take = |b: &Mutex<Vec<u8>>| std::mem::take(&mut *b.lock().unwrap());
    Ok(Ran { status: status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0)), stdout: take(&out), stderr: take(&err) })
}

pub fn table_of(lua: &Lua, r: &Ran) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("status", r.status)?;
    t.set("stdout", lua.create_string(&r.stdout)?)?;
    t.set("stderr", lua.create_string(&r.stderr)?)?;
    Ok(t)
}

/// shell.run({ "program", "what", "it's", "given" }, { input = text, folder = path, timeout = seconds }?, function(result, err)?)
pub fn install(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Function> {
    let st = st.clone();
    lua.create_function(move |lua, args: Variadic<Value>| {
        let err = |m: &str| mlua::Error::runtime(format!("run: {m}"));
        let how = || err("it takes ({ \"program\", \"argument\", ... }, { input, folder, timeout }?, function?)");
        let mut args = args.into_iter();
        let Some(Value::Table(list)) = args.next() else { return Err(how()) };
        let (mut line, mut n): (Vec<OsString>, _) = (vec![], 0);
        for pair in list.pairs::<Value, Value>() {
            let v = match pair? {
                (Value::Integer(_) | Value::Number(_), Value::String(s)) => s.as_bytes().to_vec(),
                (Value::Integer(_) | Value::Number(_), v @ (Value::Integer(_) | Value::Number(_))) => v.to_string()?.into_bytes(),
                _ => return Err(err("the first list holds only texts and numbers: the program, and what it's given")),
            };
            if v.contains(&0) {
                return Err(err("there can be no \\0 in what a program is given"));
            }
            line.push(OsString::from_vec(v));
            n += 1;
        }
        if n == 0 || list.raw_len() != n {
            return Err(err("the first list has a gap in it, or nothing"));
        }
        let (mut input, mut folder, mut timeout, mut then, mut options) = (None, None, None, None, false);
        for a in args {
            match a {
                Value::Table(t) if !options && then.is_none() => {
                    options = true;
                    for pair in t.pairs::<String, Value>() {
                        match pair? {
                            (k, Value::String(s)) if k == "input" => input = Some(s.as_bytes().to_vec()),
                            (k, Value::String(s)) if k == "folder" => folder = Some(s.as_bytes().to_vec()),
                            (k, Value::Integer(n)) if k == "timeout" && n > 0 => timeout = Some(Duration::from_secs(n as u64)),
                            (k, Value::Number(n)) if k == "timeout" && n > 0.0 && n < 1e9 => timeout = Some(Duration::from_secs_f64(n)),
                            (k, _) if ["input", "folder", "timeout"].contains(&k.as_str()) => return Err(err("input and folder are texts, timeout a number of seconds above 0")),
                            (k, _) => return Err(err(&format!("unknown option \"{k}\" (it takes input, folder and timeout)"))),
                        }
                    }
                }
                Value::Function(f) if then.is_none() => then = Some(f),
                Value::Nil => {}
                _ => return Err(how()),
            }
        }
        let mut s = st.borrow_mut();
        let s = &mut *s;
        let ready = (|| {
            let path = find(line[0].as_bytes())?;
            permit(s, plugin, &path)?;
            // (without one, it's in the plugin's data: what it writes without saying where lands there)
            let folder = match folder {
                Some(f) => paths::real(&paths::full(s, plugin, &f)?)?,
                None => {
                    let d = s.paths.data.join(&s.plugins[plugin].name);
                    std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
                    d
                }
            };
            let mut c = Command::new(path);
            c.arg0(&line[0]).args(&line[1..]).current_dir(folder).process_group(0);
            c.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
            Ok::<_, String>(c)
        })();
        let (id, tx) = (s.id(), s.to_host.clone());
        match then {
            Some(f) => {
                s.answers.insert(id, (plugin, f));
            }
            None => {
                if let Err(e) = &ready {
                    log(&s.plugins[plugin].name, "error", &format!("run: {e}"));
                }
            }
        }
        let stop = Arc::<AtomicBool>::default();
        match ready {
            Err(e) => {
                let _ = tx.send(Msg::ProgramDone { id, result: Err(e) });
            }
            Ok(c) => {
                s.programs.0.insert(id, (plugin, stop.clone()));
                // (mps closes once it's gone)
                let left: Left = s.workers.also();
                let stop = stop.clone();
                std::thread::Builder::new()
                    .name("program".into())
                    .spawn(move || {
                        let result = run(c, input, timeout, &stop);
                        let _ = tx.send(Msg::ProgramDone { id, result });
                        drop(left);
                    })
                    .map_err(mlua::Error::external)?;
            }
        }
        let st = st.clone();
        crate::host::api::handle(lua, "cancel", move || {
            st.borrow_mut().answers.remove(&id);
            stop.store(true, Relaxed);
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str, input: Option<&str>, timeout: Option<f64>, stop: bool) -> (Result<Ran, String>, Duration) {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script]).process_group(0).stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
        let t = Instant::now();
        (run(c, input.map(|i| i.as_bytes().to_vec()), timeout.map(Duration::from_secs_f64), &AtomicBool::new(stop)), t.elapsed())
    }

    #[test]
    fn programs_run() {
        let r = sh("cat; echo oops >&2; exit 3", Some("hello"), None, false).0.unwrap();
        assert_eq!((r.status, &r.stdout[..], &r.stderr[..]), (3, &b"hello"[..], &b"oops\n"[..]));
        // (nothing to read: it isn't left waiting)
        assert_eq!(sh("cat", None, None, false).0.unwrap().status, 0);
        assert_eq!(sh("kill -9 $$", None, None, false).0.unwrap().status, 137);
        // more than a pipe holds, both ways
        let long = "x".repeat(300_000);
        assert_eq!(sh("cat", Some(&long), None, false).0.unwrap().stdout.len(), long.len());
        // one it leaves behind holds nothing up
        let (r, t) = sh("sleep 3 & echo done", None, None, false);
        assert!(r.unwrap().stdout == b"done\n" && t < Duration::from_secs(1));
    }

    #[test]
    fn programs_are_stopped() {
        let (r, t) = sh("sleep 9; echo no", None, Some(0.1), false);
        assert!(r.is_err_and(|e| e.contains("timeout")) && t < Duration::from_secs(1));
        assert!(sh("sleep 9", None, None, true).1 < Duration::from_secs(1));
        // one that doesn't listen
        let (r, t) = sh("trap '' TERM; while :; do sleep 0.1; done", None, Some(0.1), false);
        assert!(r.is_err() && t < Duration::from_secs(4));
        assert!(sh("yes", None, None, false).0.is_err_and(|e| e.contains("more than 64 MiB")));
    }

    #[test]
    fn programs_are_found() {
        let sh = find(b"sh").unwrap();
        assert!(sh.is_absolute() && goes_by(&sh, "sh") && !goes_by(Path::new("/tmp/sh"), "sh") && !goes_by(&sh, "bash"));
        assert_eq!(find(sh.as_os_str().as_bytes()), Ok(sh));
        for bad in ["", "./sh", "bin/sh", "mps-no-such-program", "/etc/hostname", "/usr/bin"] {
            assert!(find(bad.as_bytes()).is_err(), "{bad}");
        }
    }
}
