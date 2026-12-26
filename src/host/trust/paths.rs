//! Which paths a plugin may read and write without asking: its own folders, and what the user picked. Where a path
//! really leads decides (links are followed first). Every path a plugin gives goes through `may_read` or `may_write`.

use crate::host::trust::permission::Kind;
use crate::host::trust::scope::{self, inside, written, Scope, Want};
use crate::host::State;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

/// where a full path really leads: links are followed as far as it exists, and what doesn't
/// exist yet is kept as it is
pub fn real(path: &Path) -> Result<PathBuf, String> {
    let mut rest: Vec<&OsStr> = vec![];
    let mut at = path;
    loop {
        match fs::canonicalize(at) {
            Ok(mut p) => {
                p.extend(rest.iter().rev());
                return Ok(p);
            }
            // (a link to nowhere: writing "to it" would put a file wherever it points)
            Err(_) if fs::symlink_metadata(at).is_ok_and(|m| m.is_symlink()) => return Err(format!("{}: a link that leads nowhere", path.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
        match (at.components().next_back(), at.parent()) {
            (Some(Component::Normal(n)), Some(up)) => {
                rest.push(n);
                at = up;
            }
            _ => return Err(format!("{}: there's a \"..\" after a folder that doesn't exist", path.display())),
        }
    }
}

/// the same for the thing at the path itself, if that's a link
pub(in crate::host) fn real_itself(path: &Path) -> Result<PathBuf, String> {
    match (path.parent(), path.components().next_back()) {
        (Some(up), Some(Component::Normal(name))) => Ok(real(up)?.join(name)),
        _ => Err(format!("{}: that's no file or folder that can be changed", path.display())),
    }
}

pub(in crate::host) fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// a path as a plugin gives it: a full one, one from "~/", or one in the plugin's own folder
pub fn full(s: &State, plugin: usize, given: &[u8]) -> Result<PathBuf, String> {
    if given.is_empty() || given.contains(&0) {
        return Err("that is not a path".into());
    }
    let p = Path::new(OsStr::from_bytes(given));
    Ok(match p.strip_prefix("~") {
        Ok(rest) => home().join(rest),
        Err(_) if p.is_absolute() => p.to_path_buf(),
        Err(_) => s.plugins[plugin].dir.join(p),
    })
}

/// the plugin's data and cache folders
pub(in crate::host) fn own(s: &State, plugin: usize) -> Vec<PathBuf> {
    let name = &s.plugins[plugin].name;
    [&s.paths.data, &s.paths.cache].iter().filter_map(|d| real(&d.join(name)).ok()).collect()
}

/// whether a folder the plugin has anyway (or a file) gives it this too: not what's hidden in it
fn holds(folder: &Path, path: &Path) -> bool {
    path.starts_with(folder) && !scope::closed(&format!("{}/", written(folder).trim_end_matches('/')), &written(path))
}

pub(in crate::host) fn picked(s: &State, plugin: usize, path: &Path, write: bool) -> bool {
    s.picked.iter().any(|p| p.plugin.is_none_or(|q| q == plugin) && (p.write || !write) && holds(&p.path, path))
}

/// the places the rules name, where they really are (made from the State, or made up in tests)
pub(in crate::host) struct Places {
    home: PathBuf,
    /// $XDG_CONFIG_HOME, $XDG_DATA_HOME and $XDG_STATE_HOME, when they're set
    xdg: Vec<PathBuf>,
    /// where all plugins' data and caches are (shell.paths.data and .cache are folders in these)
    data: PathBuf,
    cache: PathBuf,
    /// mps's config folder, trust.toml, config.toml, and every plugin's folder
    kept: Vec<PathBuf>,
    trust: PathBuf,
    /// the plugin's own data and cache folders
    own: Vec<PathBuf>,
}

impl Places {
    pub(in crate::host) fn of(s: &State, plugin: usize) -> Places {
        let real_or = |p: &Path| real(p).unwrap_or_else(|_| p.to_path_buf());
        let config = &s.paths.config;
        let mut kept: Vec<PathBuf> = [config.clone(), config.join("trust.toml"), config.join(crate::app::config::FILE)].iter().map(|p| real_or(p)).collect();
        kept.extend(s.plugins.iter().map(|p| real_or(&p.dir)));
        Places {
            home: real_or(&home()),
            xdg: ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"].iter().filter_map(std::env::var_os).map(PathBuf::from).filter(|p| p.is_absolute()).map(|p| real_or(&p)).collect(),
            data: real_or(&s.paths.data),
            cache: real_or(&s.paths.cache),
            trust: real_or(&config.join("trust.toml")),
            kept,
            own: own(s, plugin),
        }
    }

    fn own(&self, path: &Path) -> bool {
        self.own.iter().any(|d| path.starts_with(d))
    }

    /// never read, with read_files too: other plugins' data and caches (their settings hold secrets, caches logins), trust.toml
    pub(in crate::host) fn never_read(&self, path: &Path) -> bool {
        !self.own(path) && (path.starts_with(&self.data) || path.starts_with(&self.cache) || path == self.trust)
    }

    /// no plugin's business, unless it's its own or the user picked just that: the system's folders, and what holds keys,
    /// passwords and logins
    pub(in crate::host) fn barred(&self, path: &Path) -> bool {
        scope::system(path, &self.home) || scope::secret(path)
    }

    /// where links among the startup files lead (they're kept as the files are): the hidden ones in the home
    /// folder and what's in them, and what's in the XDG folders, two deep. Never the home folder or what holds it
    fn startup_links(&self) -> Vec<PathBuf> {
        const MOST: usize = 20_000;
        let mut seen = 0;
        let mut out = vec![];
        let mut look = |dir: &Path, depth: u8, only_hidden: bool, out: &mut Vec<PathBuf>| {
            let mut stack = vec![(dir.to_path_buf(), depth, only_hidden)];
            while let Some((d, left, hidden)) = stack.pop() {
                let Ok(rd) = fs::read_dir(&d) else { continue };
                for e in rd.flatten() {
                    seen += 1;
                    if seen > MOST {
                        return;
                    }
                    if hidden && !e.file_name().as_bytes().starts_with(b".") {
                        continue;
                    }
                    let p = e.path();
                    let link = e.file_type().is_ok_and(|t| t.is_symlink());
                    if link {
                        if let Ok(t) = fs::canonicalize(&p) {
                            if !self.home.starts_with(&t) {
                                out.push(t);
                            }
                        }
                    }
                    if left > 0 && fs::metadata(&p).is_ok_and(|m| m.is_dir()) {
                        stack.push((p, left - 1, false));
                    }
                }
            }
        };
        look(&self.home, 2, true, &mut out);
        for x in &self.xdg {
            look(x, 1, false, &mut out);
        }
        out
    }

    /// writing a path that really is `path` (`itself`: moving or deleting it, with what's in it). `picked`: the user
    /// picked it to save to. `links`: where startup files that are links lead (asked only when it counts)
    fn writing(&self, path: &Path, itself: bool, picked: bool, links: impl FnOnce() -> Vec<PathBuf>) -> Writing {
        // (deleting or moving a folder takes what's in it along)
        let inside = |root: &Path| path.starts_with(root) || (itself && root.starts_with(path));
        if self.kept.iter().any(|k| inside(k)) {
            return Writing::Never;
        }
        if self.own(path) {
            return Writing::Free;
        }
        let hidden_in_home = path.strip_prefix(&self.home).ok().and_then(|r| r.components().next()).is_some_and(|c| c.as_os_str().as_bytes().starts_with(b"."));
        if self.barred(path)
            || inside(&self.data)
            || inside(&self.cache)
            || hidden_in_home
            || (itself && self.home.starts_with(path))
            || inside(&self.home.join("bin"))
            || self.xdg.iter().any(|x| inside(x))
            || links().iter().any(|l| inside(l))
        {
            return Writing::Never;
        }
        if picked { Writing::Free } else { Writing::Asks }
    }
}

/// a file a plugin may read without asking (where it really is): in its own folders, and those of the plugins it
/// depends on (their code and what comes with it, not their data), and any plugin's picture, as shell.plugins.list
/// gives it. A link out of there asks like any other
fn reads_freely(s: &State, plugin: usize, path: &Path) -> bool {
    free_folders(s, plugin).iter().any(|d| path.starts_with(d)) || picked(s, plugin, path, false) || s.icons.contains(path)
}

/// the folders a plugin may read without asking, with what's in them
fn free_folders(s: &State, plugin: usize) -> Vec<PathBuf> {
    let mut free = own(s, plugin);
    let deps = &s.plugins[plugin].deps;
    free.extend(s.plugins.iter().enumerate().filter(|(i, p)| *i == plugin || deps.contains(&p.name)).filter_map(|(_, p)| real(&p.dir).ok()));
    free
}


/// which folders in one a plugin may look into it may not, unless asked about: a Yes for a folder that holds too much is
/// only for what's listed in it, there can be a No for one inside, and other plugins' data are closed
pub(in crate::host) fn kept_from(s: &State, plugin: usize) -> impl Fn(&Path) -> bool + Send + 'static {
    let (places, free, allowed) = (Places::of(s, plugin), free_folders(s, plugin), s.answers_for(plugin, Kind::ReadFiles));
    let picks: Vec<PathBuf> = s.picked.iter().filter(|p| p.plugin.is_none_or(|q| q == plugin)).map(|p| p.path.clone()).collect();
    move |p| {
        let free = free.iter().any(|f| p.starts_with(f)) || picks.iter().any(|f| holds(f, p));
        places.never_read(p) || !(free || !places.barred(p) && allowed(&Want::Path(p.to_path_buf())) == Some(true))
    }
}

/// a file a plugin wants to read ("{what} <path>" in the prompt): where it really is
pub fn may_read(s: &mut State, plugin: usize, given: &[u8], what: &str) -> Result<PathBuf, String> {
    let path = real(&full(s, plugin, given)?)?;
    let places = Places::of(s, plugin);
    if places.never_read(&path) {
        return Err(format!("{}: plugins can't read other plugins' data, or mps's permissions", path.display()));
    }
    if !reads_freely(s, plugin, &path) {
        if places.barred(&path) {
            return Err(format!("{}: plugins can't read the system's folders, nor where keys, passwords and logins are", path.display()));
        }
        s.permit(plugin, Kind::ReadFiles, what, &path.to_string_lossy(), Want::Path(path.clone()))?;
    }
    Ok(path)
}

/// writing a path: free (the plugin's own folders, or picked by the user), asked about, or never (see `Places::writing`)
#[derive(PartialEq, Debug)]
enum Writing {
    Free,
    Asks,
    Never,
}

/// where a file a plugin wants to write really is, and whether it may
fn to_write(s: &State, plugin: usize, given: &[u8], itself: bool) -> Result<(PathBuf, Writing), String> {
    let given_path = Path::new(OsStr::from_bytes(given));
    if !given_path.is_absolute() && !given_path.starts_with("~") {
        return Err(format!("{}: to write, give the full path, such as one in shell.paths.data", given_path.display()));
    }
    let path = full(s, plugin, given)?;
    let path = if itself { real_itself(&path)? } else { real(&path)? };
    let places = Places::of(s, plugin);
    let how = places.writing(&path, itself, picked(s, plugin, &path, true), || places.startup_links());
    Ok((path, how))
}

/// a file a plugin wants to write, or (`itself`: the link, not what it leads to) move or delete
pub fn may_write(s: &mut State, plugin: usize, given: &[u8], itself: bool, what: &str) -> Result<PathBuf, String> {
    let (path, how) = to_write(s, plugin, given, itself)?;
    match how {
        Writing::Never => {
            return Err(format!(
                "{}: plugins can't change mps's settings, plugins or other plugins' data, the system's folders, nor what starts programs (hidden files in the home folder, ~/bin, the XDG folders)",
                path.display()
            ))
        }
        Writing::Asks => {
            let want = if itself { Want::Itself(path.clone()) } else { Want::Path(path.clone()) };
            // (the top of a drive, say: everything on it would go)
            if itself && path.is_dir() && scope::stays(&path) {
                return Err(format!("{}: that folder holds too much to be moved or deleted", path.display()));
            }
            s.permit(plugin, Kind::WriteFiles, what, &path.to_string_lossy(), want)?;
            // (it takes what's in it along)
            if itself {
                if let Some(no) = inside(&written(&path), &s.denied(plugin, Kind::WriteFiles)) {
                    return Err(format!("not allowed: you refused permission to change {no}, which is in it"));
                }
            }
        }
        Writing::Free => {}
    }
    Ok(path)
}

/// a folder the user picked to give a plugin whole (what's hidden in it stays closed): as it's kept
pub fn to_give(s: &State, plugin: usize, folder: &str, write: bool) -> Result<Scope, String> {
    let path = real(Path::new(folder))?;
    let mut places = Places::of(s, plugin);
    places.own.clear();
    let never = if write { places.writing(&path, false, false, || places.startup_links()) == Writing::Never } else { places.never_read(&path) || places.barred(&path) };
    match Want::Path(path.clone()).scope() {
        _ if never => Err("no plugin can have this folder".into()),
        f @ Scope::Folder(_) if path.is_dir() => Ok(f),
        _ => Err("this folder holds too much: pick one in it".into()),
    }
}

/// whether reading or writing a path is allowed or refused, whatever the user answers (free, or never), or else where it
/// really is, to look up what's decided. A path that isn't one is an error
pub fn undecided(s: &State, plugin: usize, given: &[u8], write: bool) -> Result<Result<bool, PathBuf>, String> {
    if write {
        let (path, how) = to_write(s, plugin, given, false)?;
        return Ok(match how {
            Writing::Free => Ok(true),
            Writing::Never => Ok(false),
            Writing::Asks => Err(path),
        });
    }
    let path = real(&full(s, plugin, given)?)?;
    let places = Places::of(s, plugin);
    Ok(if places.never_read(&path) {
        Ok(false)
    } else if reads_freely(s, plugin, &path) {
        Ok(true)
    } else if places.barred(&path) {
        Ok(false)
    } else {
        Err(path)
    })
}

/// whether reading or writing a path would be allowed, without asking: true, false (refused, or never allowed), or
/// None (it would ask)
pub fn allowed(s: &State, plugin: usize, given: &[u8], write: bool) -> Result<Option<bool>, String> {
    Ok(match undecided(s, plugin, given, write)? {
        Ok(known) => Some(known),
        Err(path) => s.decided(plugin, if write { Kind::WriteFiles } else { Kind::ReadFiles }, &Want::Path(path)),
    })
}

/// whether deleting a folder with everything in it would take the home folder along: nobody
/// means that (only decides, so it can be tried without deleting anything). If it can't be
/// told where home is, it would
pub(in crate::host) fn holds_home(path: &Path, home: &Path) -> bool {
    real(home).map_or(true, |h| h.starts_with(path)) || home.starts_with(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a made-up home: /h/someone, mps's folders in it, XDG_DATA_HOME elsewhere, plugin "me"
    fn places() -> Places {
        let h = PathBuf::from("/h/someone");
        Places {
            xdg: vec![PathBuf::from("/x/data")],
            data: h.join(".local/share/mps"),
            cache: h.join(".cache/mps"),
            kept: vec![h.join(".config/mps"), h.join(".config/mps/trust.toml"), h.join(".config/mps/config.toml"), h.join(".config/mps/plugins/me")],
            trust: h.join(".config/mps/trust.toml"),
            own: vec![h.join(".local/share/mps/me"), h.join(".cache/mps/me")],
            home: h,
        }
    }

    #[test]
    fn writing() {
        let p = places();
        let links = || vec![PathBuf::from("/dots/bashrc"), PathBuf::from("/dots/fish")];
        let w = |path: &str, itself: bool, picked: bool| p.writing(Path::new(path), itself, picked, links);
        // own folders are free, also to delete
        assert_eq!(w("/h/someone/.local/share/mps/me/a.json", false, false), Writing::Free);
        assert_eq!(w("/h/someone/.cache/mps/me", true, false), Writing::Free);
        // mps's config, plugins, other plugins' data and caches, and their roots: never
        for path in [
            "/h/someone/.config/mps/trust.toml",
            "/h/someone/.config/mps/plugins/me/main.lua",
            "/h/someone/.local/share/mps/other/settings.json",
            "/h/someone/.cache/mps/other/online.db",
            "/h/someone/.local/share/mps/x",
        ] {
            assert_eq!(w(path, false, true), Writing::Never, "{path}");
        }
        assert_eq!(w("/h/someone/.local/share/mps", true, false), Writing::Never);
        // startup files: hidden in home, ~/bin, XDG folders elsewhere, and where their links lead; picked or not
        for path in ["/h/someone/.bashrc", "/h/someone/.ssh/authorized_keys", "/h/someone/.config/autostart/x.desktop", "/h/someone/.local/bin/x",
            "/h/someone/bin/ls", "/x/data/applications/x.desktop", "/dots/bashrc", "/dots/fish/config.fish"] {
            assert_eq!(w(path, false, true), Writing::Never, "{path}");
        }
        // deleting what holds any of these
        for path in ["/h/someone", "/h", "/", "/x", "/dots"] {
            assert_eq!(w(path, true, true), Writing::Never, "{path}");
        }
        // the rest asks, or is free when picked
        assert_eq!(w("/h/someone/Videos/a.png", false, false), Writing::Asks);
        assert_eq!(w("/h/someone/Videos/a.png", false, true), Writing::Free);
        assert_eq!(w("/h/someone/Videos", true, false), Writing::Asks);
        assert_eq!(w("/h/someone/binder/x", false, false), Writing::Asks);
        assert_eq!(w("/dotsy/x", false, false), Writing::Asks);
        // the system's folders, and keys in a copy of a home folder: never
        for path in ["/etc/fstab", "/usr/bin/x", "/mnt/D/backup/.ssh/id"] {
            assert_eq!(w(path, false, true), Writing::Never, "{path}");
        }
        assert_eq!(w("/mnt/D/x/.git/config", false, false), Writing::Asks);
    }

    #[test]
    fn reading() {
        let p = places();
        for path in ["/h/someone/.local/share/mps/other/settings.json", "/h/someone/.cache/mps/binge/online.db", "/h/someone/.local/share/mps", "/h/someone/.config/mps/trust.toml"] {
            assert!(p.never_read(Path::new(path)), "{path}");
        }
        for path in ["/h/someone/.local/share/mps/me/settings.json", "/h/someone/.cache/mps/me", "/h/someone/.config/mps/config.toml", "/h/someone/.bashrc", "/h/someone/Videos/a.mkv"] {
            assert!(!p.never_read(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn links_found() {
        // (a made-up home of its own in the temporary folder; left there)
        let base = std::env::temp_dir().join(format!("mps-links-test-{}", std::process::id()));
        let (home, dots) = (base.join("home"), base.join("dots"));
        fs::create_dir_all(home.join(".config/fish")).unwrap();
        fs::create_dir_all(home.join(".wine/dosdevices")).unwrap();
        fs::create_dir_all(dots.join("vim")).unwrap();
        fs::write(dots.join("bashrc"), "").unwrap();
        fs::write(dots.join("config.fish"), "").unwrap();
        let link = |to: &Path, at: PathBuf| {
            let _ = std::os::unix::fs::symlink(to, at);
        };
        link(&dots.join("bashrc"), home.join(".bashrc"));
        link(&dots.join("vim"), home.join(".vim"));
        link(&dots.join("config.fish"), home.join(".config/fish/config.fish"));
        link(Path::new("/"), home.join(".wine/dosdevices/z:"));
        link(&dots.join("bashrc"), home.join("visible"));
        let p = Places { home: home.clone(), xdg: vec![], data: home.join("d"), cache: home.join("c"), kept: vec![], trust: home.join("t"), own: vec![] };
        let mut found = p.startup_links();
        found.sort();
        let dots = fs::canonicalize(&dots).unwrap();
        assert_eq!(found, vec![dots.join("bashrc"), dots.join("config.fish"), dots.join("vim")]);
    }

    #[test]
    fn home_is_kept() {
        let home = Path::new("/home/someone");
        for p in ["/", "/home", "/home/someone"] {
            assert!(holds_home(Path::new(p), home), "{p}");
        }
        for p in ["/home/someone/.cache/mps/x", "/home/someone-else", "/mnt"] {
            assert!(!holds_home(Path::new(p), home), "{p}");
        }
    }
}
