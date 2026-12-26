//! What an answer covers: a website, a device on the user's network, a folder with everything in it, or one file.
//!
//! A plugin wants one thing (`Want`); the prompt offers the smallest scope that makes sense for it (`Want::scope`),
//! which is kept under a key in trust.toml: a site's name, a device's address, "/a/folder/" (with everything in it),
//! "/a/file" (only that) or "mailto:" (links of a kind).
//!
//! What a Yes for a folder, or for any, never covers is hidden folders in it (`closed`): other programs' settings and data
//! are there, so each is asked about by itself. The system's own folders (`system`) and what holds keys, passwords and
//! browser profiles (`secret`) are for no plugin at all.

use crate::host::trust::paths::home;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// what a plugin wants to use
#[derive(Clone, Debug, PartialEq)]
pub enum Want {
    /// for kinds that have no sites or folders (and "anything" for those that do)
    Anything,
    Site(String),
    /// a device on the user's network, by its address or "localhost" (trust/net.rs)
    Device(String),
    /// a file or folder, where it really is
    Path(PathBuf),
    /// moving or deleting it, with what's in it (a link: the link)
    Itself(PathBuf),
    /// links of a kind for another app ("mailto:")
    Links(String),
    /// a program, where it is
    Program(PathBuf),
}

/// what a Yes for it covers
#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    Anything,
    Site(String),
    Device(String),
    /// this folder and everything in it
    Folder(String),
    /// only this file
    File(String),
    /// only this folder, not what's in it: it holds too much
    Bare(String),
    Links(String),
}

impl Scope {
    /// its key in trust.toml ("*" is anything)
    pub fn key(&self) -> String {
        match self {
            Scope::Anything => "*".into(),
            Scope::Folder(p) => format!("{}/", p.trim_end_matches('/')),
            Scope::Site(k) | Scope::Device(k) | Scope::File(k) | Scope::Bare(k) | Scope::Links(k) => k.clone(),
        }
    }
}

/// a path as text that no other path has: what isn't UTF-8 is written \xNN
pub fn written(p: &Path) -> String {
    let mut s = String::new();
    for c in p.as_os_str().as_bytes().utf8_chunks() {
        s.push_str(&c.valid().replace('\\', "\\\\"));
        for b in c.invalid() {
            s.push_str(&format!("\\x{b:02X}"));
        }
    }
    s
}

impl Want {
    /// what the keys are held against
    pub fn text(&self) -> String {
        match self {
            Want::Anything => String::new(),
            Want::Site(k) | Want::Device(k) | Want::Links(k) => k.clone(),
            Want::Path(p) | Want::Itself(p) | Want::Program(p) => written(p),
        }
    }

    pub fn scope(&self) -> Scope {
        self.scope_in(&Drives::now())
    }

    fn scope_in(&self, drives: &Drives) -> Scope {
        let (path, folder) = match self {
            Want::Anything => return Scope::Anything,
            Want::Site(s) => return Scope::Site(s.clone()),
            Want::Device(s) => return Scope::Device(s.clone()),
            Want::Links(s) => return Scope::Links(s.clone()),
            Want::Program(p) => return Scope::File(written(p)),
            Want::Path(p) => (p, p.is_dir()),
            Want::Itself(p) => (p, std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())),
        };
        let within = if folder { Some(path.as_path()) } else { path.parent() };
        // (a hidden file isn't covered by its folder)
        if !folder && path.file_name().is_some_and(|n| n.as_bytes().starts_with(b".")) {
            return Scope::File(written(path));
        }
        match within {
            Some(d) if !drives.broad(d) => Scope::Folder(written(d)),
            _ if folder => Scope::Bare(written(path)),
            _ => Scope::File(written(path)),
        }
    }
}

/// whether an answer's key covers this (a path, a site, ...: `Want::text`). "/" is only what's listed there: for any
/// file there's "*". "*.example.com" is every site under example.com, not itself
pub fn covers(key: &str, text: &str) -> bool {
    if let Some(end) = key.strip_prefix('*').filter(|e| e.starts_with('.')) {
        return !text.starts_with('/') && text.len() > end.len() && text.ends_with(end);
    }
    match key.strip_suffix('/') {
        Some(folder) if key.starts_with('/') && !folder.is_empty() => text == folder || text.starts_with(key),
        _ => key == text,
    }
}

/// the XDG folders where they're set: every program's own are in them, hidden or not
fn app_folders() -> &'static [String] {
    static ALL: OnceLock<Vec<String>> = OnceLock::new();
    ALL.get_or_init(|| {
        let set = ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"].iter().filter_map(std::env::var_os).map(PathBuf::from).filter(|p| p.is_absolute());
        set.map(|p| written(&std::fs::canonicalize(&p).unwrap_or(p))).collect()
    })
}

/// whether a Yes under this key ("*", or a folder's) leaves this path out: something hidden is on the way from there to
/// it, or a folder of every program's own
pub fn closed(key: &str, text: &str) -> bool {
    closed_in(key, text, app_folders())
}

fn closed_in(key: &str, text: &str, apps: &[String]) -> bool {
    if !text.starts_with('/') || (key != "*" && !key.ends_with('/')) {
        return false;
    }
    let base = if key == "*" { "" } else { key };
    let within = |folder: &str, p: &str| p.strip_prefix(folder).is_some_and(|r| r.is_empty() || r.starts_with('/'));
    text.strip_prefix(base).is_some_and(|rest| rest.split('/').any(|c| c.starts_with('.'))) || apps.iter().any(|a| within(a, text) && !within(a, base))
}

/// the system's own folders: no plugin has anything to do there. Not the home folder and drives, wherever they are
pub fn system(path: &Path, home: &Path) -> bool {
    const ALL: [&str; 18] = ["bin", "boot", "dev", "efi", "etc", "lib", "lib32", "lib64", "nix", "opt", "proc", "root", "run", "sbin", "snap", "sys", "usr", "var"];
    const BUT: [&str; 4] = ["/run/media", "/var/home", "/var/mnt", "/var/media"];
    let home = home.parent().is_some() && path.starts_with(home);
    !home && !BUT.iter().any(|b| path.starts_with(b)) && ALL.iter().any(|d| path.starts_with(Path::new("/").join(d)))
}

/// what holds keys, passwords, logins and browser profiles, in a home folder or a copy of one: no plugin has anything to
/// do there either. By how the names begin ("google-chrome-beta",
/// ".ssh-old"), or "=" the whole name
pub fn secret(path: &Path) -> bool {
    const ALL: [&[&str]; 35] = [
        &[".ssh"], &[".gnupg"], &[".pki"], &[".aws"], &[".azure"], &[".kube"], &[".docker"], &[".netrc"], &[".npmrc"], &[".pypirc"], &[".git-credentials"], &[".password-store"],
        &[".bash_history"], &[".zsh_history"], &[".claude"], &[".cargo", "credentials"], &[".mozilla"], &[".thunderbird"],
        &[".local", "share", "keyrings"], &[".local", "share", "kwalletd"], &[".config", "=gh"], &[".config", "rclone"], &[".config", "1password"], &[".config", "bitwarden"], &[".config", "keepassxc"],
        &[".config", "chromium"], &[".config", "google-chrome"], &[".config", "bravesoftware"], &[".config", "vivaldi"], &[".config", "opera"], &[".config", "microsoft-edge"],
        &[".var", "app", "org.mozilla"], &[".var", "app", "org.chromium"], &[".var", "app", "com.google.chrome"], &[".var", "app", "com.brave"],
    ];
    let parts: Vec<String> = path.components().map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase()).collect();
    ALL.iter().any(|s| {
        let (last, first) = s.split_last().unwrap();
        parts.windows(s.len()).any(|w| w[..first.len()] == *first && last.strip_prefix('=').map_or_else(|| w[first.len()].starts_with(last), |whole| w[first.len()] == whole))
    })
}

/// whether a folder is one that nobody means to move or delete: a drive, what holds drives, what's right under "/"
pub fn stays(path: &Path) -> bool {
    let d = Drives::now();
    d.broad(path) || path.components().count() <= 2 || d.mounts.iter().any(|m| m.starts_with(path))
}

/// the first of these keys that's for something inside this folder
pub fn inside<'a>(folder: &str, keys: &'a [String]) -> Option<&'a String> {
    let folder = format!("{}/", folder.trim_end_matches('/'));
    keys.iter().find(|k| k.starts_with(&folder) && k.len() > folder.len())
}

/// what tells which folders hold too much for one Yes
struct Drives {
    home: PathBuf,
    mounts: Vec<PathBuf>,
}

impl Drives {
    fn now() -> Drives {
        // (field 5 is where it's mounted, with \040 for a space)
        let text = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
        let mounts = text.split(|b| *b == b'\n').filter_map(|l| l.split(|b| *b == b' ').nth(4)).map(|f| PathBuf::from(std::ffi::OsStr::from_bytes(&octal(f)))).collect();
        let home = home();
        Drives { home: std::fs::canonicalize(&home).unwrap_or(home), mounts }
    }

    /// "/", the home folder or what holds it, the folders in it that hold every program's own, and /tmp
    fn broad(&self, d: &Path) -> bool {
        const APPS: [&str; 6] = [".config", ".cache", ".local", ".local/share", ".local/state", ".var/app"];
        d == Path::new("/tmp")
            || self.home.starts_with(d)
            || d.parent().is_none()
            || app_folders().contains(&written(d))
            || d.strip_prefix(&self.home).is_ok_and(|r| APPS.iter().any(|a| r == Path::new(a)))
    }
}

fn octal(s: &[u8]) -> Vec<u8> {
    let mut out = vec![];
    let mut i = 0;
    while i < s.len() {
        let n = (s[i] == b'\\').then(|| s.get(i + 1..i + 4)).flatten().and_then(|d| u8::from_str_radix(std::str::from_utf8(d).ok()?, 8).ok());
        out.push(n.unwrap_or(s[i]));
        i += if n.is_some() { 4 } else { 1 };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_cover() {
        assert!(covers("/a/b/", "/a/b") && covers("/a/b/", "/a/b/c/d.mkv") && covers("/a/b", "/a/b"));
        assert!(!covers("/a/b/", "/a/bc") && !covers("/a/b/", "/a") && !covers("/a/b", "/a/b/c"));
        assert!(covers("/", "/") && !covers("/", "/etc") && !covers("/", "/home/me/x"));
        assert!(covers("*.b.org", "a.b.org") && covers("*.b.org", "x.a.b.org") && covers("*.b.org", "*.b.org") && covers("*.b.org", "*.a.b.org"));
        assert!(!covers("*.b.org", "b.org") && !covers("*.b.org", "ab.org") && !covers("*.b.org", "a.b.org.evil.net") && !covers("*.a.b.org", "*.b.org") && !covers("*.b.org", "/x/a.b.org"));
        assert!(covers("example.com", "example.com") && !covers("example.com", "x.example.com") && !covers("example.com", "example.com.evil.org"));
        assert_eq!(Scope::Folder("/a/b".into()).key(), "/a/b/");
        let keys = ["/a/b/".to_string(), "/a/c".to_string()];
        assert_eq!(inside("/a", &keys), Some(&keys[0]));
        assert!(inside("/a/b", &keys).is_none() && inside("/a/", &keys[1..]).is_some() && inside("/", &keys).is_some() && inside("/a/c", &keys).is_none());
    }

    #[test]
    fn odd_names_stay_apart() {
        use std::ffi::OsStr;
        let p = |b: &[u8]| written(Path::new(OsStr::from_bytes(b)));
        assert_eq!(p("/ä/x".as_bytes()), "/ä/x");
        assert_eq!(p(b"/\xff"), "/\\xFF");
        assert_ne!(p(b"/\xff"), p(b"/\\xFF"));
        assert_ne!(p(b"/\xff"), p(b"/\xfe"));
        assert_eq!(octal(b"/a\\040b\\"), b"/a b\\");
    }

    #[test]
    fn hidden_folders_are_closed() {
        let apps = ["/x/data".to_string()];
        let c = |key: &str, text: &str| closed_in(key, text, &apps);
        for (key, text) in [("*", "/home/me/.config/a/b"), ("*", "/mnt/D/x/.env"), ("/home/me/", "/home/me/.bashrc"), ("/mnt/D/", "/mnt/D/x/.git/config"), ("/p/.git/", "/p/.git/a/.b"), ("*", "/x/data/app/f"), ("/x/", "/x/data")] {
            assert!(c(key, text), "{key} {text}");
        }
        for (key, text) in [("*", "/home/me/Videos/a..b/c.mkv"), ("/home/me/.config/a/", "/home/me/.config/a/b/c"), ("/home/me/.config/a/", "/home/me/.config/a"), ("/p/.env", "/p/.env"), ("/x/data/app/", "/x/data/app/f"), ("*", "/x/database"), ("*", ".example.com")] {
            assert!(!c(key, text), "{key} {text}");
        }
    }

    #[test]
    fn off_limits() {
        let home = Path::new("/home/me");
        for p in ["/etc/passwd", "/usr", "/var/lib/x", "/run/user/1000/bus", "/root/.x", "/proc/self/environ"] {
            assert!(system(Path::new(p), home), "{p}");
        }
        for p in ["/", "/home/me/x", "/mnt/Data/etc", "/run/media/me/USB/x", "/var/home/me/x", "/srv/shows", "/etcetera", "/tmp/x"] {
            assert!(!system(Path::new(p), home), "{p}");
        }
        assert!(!system(Path::new("/root/Videos"), Path::new("/root")) && system(Path::new("/etc"), Path::new("/")));
        for p in ["/home/me/.ssh", "/home/me/.ssh/id_rsa", "/mnt/D/backup/me/.ssh-old/x", "/home/me/.config/google-chrome-backup/Default/Cookies", "/home/me/.config/BraveSoftware/x", "/h/.local/share/keyrings/login", "/h/.config/gh/hosts.yml"] {
            assert!(secret(Path::new(p)), "{p}");
        }
        for p in ["/home/me/.config/mpv/mpv.conf", "/home/me/.config/ghostty/config", "/home/me/ssh/x", "/home/me/.config", "/h/chromium/x", "/h/.local/share/x"] {
            assert!(!secret(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn broad_folders() {
        let d = Drives { home: "/home/me".into(), mounts: ["/", "/home", "/mnt/Data", "/run/media/me/USB", "/home/me/Videos/nas"].map(PathBuf::from).to_vec() };
        for p in ["/", "/tmp", "/home", "/home/me", "/home/me/.config", "/home/me/.local/share"] {
            assert!(d.broad(Path::new(p)), "{p}");
        }
        for p in ["/mnt/Data", "/run/media/me/USB", "/home/me/Videos/nas", "/mnt/Data/shows", "/home/me/Videos", "/home/me/.config/mpv", "/run/media/me/USB/x", "/home/me/Videos/nas/shows"] {
            assert!(!d.broad(Path::new(p)), "{p}");
        }
        // (none of these exists, so each is taken for a file)
        assert_eq!(Want::Path("/mnt/Data/shows/A/1.mkv".into()).scope_in(&d), Scope::Folder("/mnt/Data/shows/A".into()));
        assert_eq!(Want::Path("/mnt/Data/1.mkv".into()).scope_in(&d), Scope::Folder("/mnt/Data".into()));
        assert_eq!(Want::Path("/mnt/Data/x/.env".into()).scope_in(&d), Scope::File("/mnt/Data/x/.env".into()));
        assert_eq!(Want::Path("/mnt/Data/x/.git/config".into()).scope_in(&d), Scope::Folder("/mnt/Data/x/.git".into()));
        assert_eq!(Want::Path("/home/me/1.mkv".into()).scope_in(&d), Scope::File("/home/me/1.mkv".into()));
        assert_eq!(Want::Path("/home".into()).scope_in(&d), Scope::Bare("/home".into()));
    }
}
