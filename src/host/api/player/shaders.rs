//! `player.shaders`: mpv's GLSL user shaders, loaded from plugins' folders.
//!
//! mpv names a shader for its parameters (`glsl-shader-opts`, `name/PARAM=value`) by its
//! file name without the extension, so two plugins' `sharpen.glsl` would share settings.
//! mps copies each shader to a file of its own in the session's runtime folder
//! (`$XDG_RUNTIME_DIR/mps-<pid>/<n>-<plugin>-<file>`), and a changed file gets a new name,
//! since mpv keeps what it read by path. The list mpv runs is: shaders that aren't mps's
//! (the user's mpv config, or a plugin's trusted raw `player.set`), then each plugin's, in
//! load order.

use crate::mpv::{Handle, PVal};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// the largest shader file (mpv's own shaders with built-in tables run to a few MiB)
const MAX_BYTES: u64 = 16 << 20;

pub struct Loaded {
    /// as the plugin gave it
    pub source: String,
    /// the file it was read from
    pub path: PathBuf,
    /// mps's copy, which mpv reads
    pub copy: PathBuf,
    /// the copy's name without the extension (mpv's name for it)
    pub stem: String,
    content: Vec<u8>,
    pub params: BTreeMap<String, String>,
}

#[derive(Default)]
pub struct VideoShaders {
    dir: Option<PathBuf>,
    counter: u64,
    /// by plugin index
    pub by_plugin: BTreeMap<usize, Vec<Loaded>>,
    /// every name mps gave a copy this session (to find its keys in glsl-shader-opts)
    stems: Vec<String>,
}

/// a parameter's value as mpv reads it
pub fn param_text(v: &mlua::Value) -> Result<String, String> {
    match v {
        mlua::Value::Integer(i) => Ok(i.to_string()),
        mlua::Value::Number(n) if n.fract() == 0.0 && n.abs() < 1e15 => Ok((*n as i64).to_string()),
        mlua::Value::Number(n) => Ok(n.to_string()),
        mlua::Value::String(s) => Ok(s.to_str().map_err(|e| e.to_string())?.to_string()),
        mlua::Value::Boolean(b) => Ok(if *b { "1" } else { "0" }.to_string()),
        _ => Err("a shader parameter is a number, true or false, or a name (for an ENUM parameter)".into()),
    }
}

/// deletes the shader copies of mps sessions that ended without cleaning up (killed, or
/// crashed): `mps-<pid>` folders whose process is gone. Only mps's own files go (named
/// `<n>-<plugin>-<file>.glsl`), and a folder only once it's empty.
fn sweep(base: &Path) {
    let Ok(dirs) = std::fs::read_dir(base) else { return };
    for d in dirs.flatten() {
        let name = d.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix("mps-").and_then(|p| p.parse::<u32>().ok()) else { continue };
        if pid == std::process::id() || Path::new(&format!("/proc/{pid}")).exists() || !d.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(d.path()) else { continue };
        for f in files.flatten() {
            let n = f.file_name().to_string_lossy().into_owned();
            let ours = n.ends_with(".glsl") && n.split_once('-').is_some_and(|(k, _)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()));
            if ours && f.file_type().is_ok_and(|t| t.is_file()) {
                let _ = std::fs::remove_file(f.path());
            }
        }
        let _ = std::fs::remove_dir(d.path());
    }
}

impl VideoShaders {
    fn dir(&mut self) -> Result<PathBuf, String> {
        if let Some(d) = &self.dir {
            return Ok(d.clone());
        }
        let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        sweep(&base);
        let d = base.join(format!("mps-{}", std::process::id()));
        std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700));
        }
        self.dir = Some(d.clone());
        Ok(d)
    }

    /// reads a shader for a plugin, reusing the copy it already has when nothing changed
    pub fn prepare(&mut self, plugin: usize, plugin_name: &str, source: &str, path: &Path, params: BTreeMap<String, String>) -> Result<Loaded, String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.len() > MAX_BYTES {
            return Err(format!("{}: a shader can be at most 16 MiB", path.display()));
        }
        let content = crate::host::trust::held::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if std::str::from_utf8(&content).is_err() {
            return Err(format!("{}: not a text file", path.display()));
        }
        if let Some(old) = self.by_plugin.get(&plugin).and_then(|l| l.iter().find(|o| o.path == path && o.content == content)) {
            return Ok(Loaded { source: source.to_string(), path: path.to_path_buf(), copy: old.copy.clone(), stem: old.stem.clone(), content, params });
        }
        let dir = self.dir()?;
        self.counter += 1;
        let file = path.file_stem().map(|s| s.to_string_lossy().replace(['.', '/', ','], "_")).unwrap_or_default();
        let stem = format!("{}-{}-{}", self.counter, plugin_name.replace(['.', '/', ','], "_"), file);
        let copy = dir.join(format!("{stem}.glsl"));
        std::fs::write(&copy, &content).map_err(|e| format!("{}: {e}", copy.display()))?;
        self.stems.push(stem.clone());
        Ok(Loaded { source: source.to_string(), path: path.to_path_buf(), copy, stem, content, params })
    }

    /// a plugin's shaders become `list`; copies no longer used are deleted
    pub fn replace(&mut self, plugin: usize, list: Vec<Loaded>) {
        let old = self.by_plugin.insert(plugin, list).unwrap_or_default();
        let kept: Vec<PathBuf> = self.by_plugin.values().flatten().map(|l| l.copy.clone()).collect();
        for o in old {
            if !kept.contains(&o.copy) {
                let _ = std::fs::remove_file(&o.copy);
            }
        }
    }

    /// tells mpv: its shader list and parameters, with mps's part rebuilt
    pub fn apply(&self, mpv: Handle) -> Result<(), String> {
        let dir = self.dir.clone();
        let ours = |p: &str| dir.as_ref().is_some_and(|d| Path::new(p).starts_with(d));
        // parameters first, so the shaders load with them
        let mut opts: Vec<(String, PVal)> = match mpv.get("glsl-shader-opts")? {
            PVal::Map(m) => m.into_iter().filter(|(k, _)| !k.split_once('/').is_some_and(|(s, _)| self.stems.iter().any(|x| x == s))).collect(),
            _ => vec![],
        };
        for l in self.by_plugin.values().flatten() {
            for (k, v) in &l.params {
                opts.push((format!("{}/{k}", l.stem), PVal::Str(v.clone())));
            }
        }
        mpv.set("glsl-shader-opts", &PVal::Map(opts))?;
        let mut list: Vec<PVal> = match mpv.get("glsl-shaders")? {
            PVal::List(l) => l.into_iter().filter(|v| !matches!(v, PVal::Str(p) if ours(p))).collect(),
            _ => vec![],
        };
        for l in self.by_plugin.values().flatten() {
            list.push(PVal::Str(l.copy.to_string_lossy().into_owned()));
        }
        mpv.set("glsl-shaders", &PVal::List(list))
    }

    /// at exit: deletes mps's copies and their folder
    pub fn clean_up(&mut self) {
        for l in std::mem::take(&mut self.by_plugin).into_values().flatten() {
            let _ = std::fs::remove_file(&l.copy);
        }
        if let Some(d) = self.dir.take() {
            // (only when empty: never more than mps put there)
            let _ = std::fs::remove_dir(d);
        }
    }
}
