//! Plugins' code, compiled for Luau. While plugins load, each file is compiled once, though several plugins run it (an exported
//! module runs in each that asks for it), and ahead of the plugins, on threads of its own.

use mlua::chunk::{Chunk, ChunkMode, Compiler};
use mlua::Lua;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

/// the most files that are compiled ahead (a plugin's folder can hold anything)
const AHEAD: usize = 1000;

#[derive(Clone)]
enum Code {
    /// a thread is at it
    Soon,
    Ready(Arc<Vec<u8>>),
    /// it can't be read or compiled: whoever asks for it finds out why
    No,
}

#[derive(Default)]
struct Files {
    todo: VecDeque<PathBuf>,
    code: HashMap<PathBuf, Code>,
}

/// what's compiled, for as long as this lives (only while plugins load: files may change after that)
pub struct Ahead(Arc<(Mutex<Files>, Condvar)>);

/// a `.lua` file, always as source: bytecode could be made to break out of Luau
fn compile(file: &Path) -> Code {
    std::fs::read(file).ok().and_then(|src| Compiler::new().compile(src).ok()).map_or(Code::No, |c| Code::Ready(Arc::new(c)))
}

/// the `.lua` files in a plugin's folder, the ones closer to its top first
fn files(dir: &Path, out: &mut VecDeque<PathBuf>) {
    let mut dirs = VecDeque::from([dir.to_path_buf()]);
    let mut looked = 0;
    while let Some(d) = dirs.pop_front() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            looked += 1;
            if looked > 10 * AHEAD || out.len() >= AHEAD {
                return;
            }
            let (path, hidden) = (e.path(), e.file_name().as_encoded_bytes().starts_with(b"."));
            match e.file_type() {
                Ok(t) if t.is_dir() && !hidden => dirs.push_back(path),
                Ok(t) if t.is_file() && path.extension().is_some_and(|x| x == "lua") => out.push_back(path),
                _ => {}
            }
        }
    }
}

impl Ahead {
    /// starts with the code in these folders, in their order
    pub fn of<'a>(dirs: impl Iterator<Item = &'a Path>) -> Ahead {
        let mut todo = VecDeque::new();
        dirs.for_each(|d| files(d, &mut todo));
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get() - 1).clamp(1, 3).min(todo.len());
        let shared = Arc::new((Mutex::new(Files { todo, ..Default::default() }), Condvar::new()));
        for _ in 0..threads {
            let shared = shared.clone();
            let _ = std::thread::Builder::new().name("compile".into()).spawn(move || loop {
                let next = {
                    let mut f = shared.0.lock().unwrap();
                    let Some(p) = f.todo.pop_front() else { return };
                    // (a plugin was quicker)
                    if f.code.contains_key(&p) {
                        continue;
                    }
                    f.code.insert(p.clone(), Code::Soon);
                    p
                };
                let code = compile(&next);
                shared.0.lock().unwrap().code.insert(next, code);
                shared.1.notify_all();
            });
        }
        Ahead(shared)
    }

    fn get(&self, file: &Path) -> Option<Arc<Vec<u8>>> {
        let mut f = self.0 .0.lock().unwrap();
        loop {
            match f.code.get(file) {
                Some(Code::Ready(c)) => return Some(c.clone()),
                Some(Code::No) => return None,
                Some(Code::Soon) => f = self.0 .1.wait(f).unwrap(),
                None => break,
            }
        }
        f.code.insert(file.to_path_buf(), Code::Soon);
        drop(f);
        let code = compile(file);
        self.0 .0.lock().unwrap().code.insert(file.to_path_buf(), code.clone());
        match code {
            Code::Ready(c) => Some(c),
            _ => None,
        }
    }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        self.0 .0.lock().unwrap().todo.clear();
    }
}

/// a file's code, ready to run; `name` is what errors call it
pub fn load<'a>(lua: &'a Lua, ahead: Option<&Ahead>, file: &Path, name: String) -> std::io::Result<Chunk<'a>> {
    if let Some(c) = ahead.and_then(|a| a.get(file)) {
        return Ok(lua.load(c.to_vec()).set_mode(ChunkMode::Binary).set_name(name));
    }
    Ok(lua.load(std::fs::read(file)?).set_mode(ChunkMode::Text).set_name(name))
}
