//! What mpv opens for a plugin: the same rules as the plugin's own reading and web requests.
//!
//! A plugin opens media with player.open, player.add_track or by setting `stream-open-filename`: local paths follow
//! the read_files rules (paths.rs), addresses need "streams" (mpv follows
//! links by itself, so one address can lead anywhere), mpv's special sources "mpv" (`check`). What the user
//! gave (the command line, a drop, a dialog, and what their own playlists lead to) is theirs and free, also when a
//! plugin opens it again. Nothing else is: what mps can't tell the origin of is nobody's (`Origin::Nobody`), which
//! may open no address, no file that wasn't checked, and nothing a file refers to.
//!
//! Every name mpv may be given for a file comes to one key (`key`): file://, FILE://, %-escapes, "//", "/./", "..",
//! relative names, "~/" where mpv reads it so, and links all lead to where the file really is. An address is its own
//! key, as written.
//!
//! mpv also opens things a file leads to (mpv 0.42's source):
//! - a playlist or folder becomes playlist entries, each loaded later as a file of its own, with `playlist-path` the
//!   name of the entry that led to them (player/loadfile.c, `playlist_populate_playlist_path`). mps's own `on_load`
//!   hook, after every plugin's, gives such an entry the rights of the file it came from (`parents`), nested playlists
//!   included, and checks it;
//! - FFmpeg's formats that name other sources (HLS and DASH manifests, mov references, concat), EDL, CUE and
//!   Matroska's ordered chapters, all behind mpv's `access-references` (demux/), and FFmpeg's within
//!   `protocol_whitelist` (demux_lavf.c, `nested_io_open`);
//! - `prefetch-playlist` opens the next entry while this one plays, before its `on_load` hook (loadfile.c,
//!   `prefetch_next`): mps keeps it on only while the whole playlist is the user's (`prefetch`).
//!
//! So a file loaded for a plugin gets, for that file only (`limit`): FFmpeg's local protocols only, unless the plugin
//! may open streams; and no references to other files, unless it may read any file. A playlist or folder is let
//! through as one (its demuxer forced, its entries checked one by one), as is Matroska when the plugin may read the
//! folder it's in (ordered chapters look only there).

use crate::host::trust::guard::{self, Target};
use crate::host::trust::paths;
use crate::host::trust::permission::Kind;
use crate::host::trust::scope::Want;
use crate::host::{log, State};
use crate::mpv::PVal;
use std::collections::{HashMap, HashSet};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

/// mps's own hooks (reply ids no plugin's hook gets: those count up from 1)
pub const ON_LOAD: u64 = u64::MAX - 1;
pub const ON_LOAD_FAIL: u64 = u64::MAX - 2;
/// mpv runs lower numbers first: after every plugin's (theirs are kept within ±HOOKS, below this). mpv orders hooks by
/// subtracting one priority from the other (player/command.c, `compare_hook`): with i32::MAX that overflowed for any
/// plugin's below 0, and mps's ran first
pub const PRIORITY: i32 = 1_000_000_000;
pub const HOOKS: i32 = PRIORITY - 1;

/// FFmpeg's protocols that stay on this computer (crypto: encrypted local segments; data: data: addresses)
const LOCAL_PROTOCOLS: &str = "file,crypto,data";

/// at most this many files and addresses opened by plugins are kept (then plugins can open no new ones: forgetting
/// any would give it the rights of something else)
const MOST: usize = 100_000;

/// whose rights something mpv opens has
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Origin {
    User,
    Plugin(usize),
    /// no one's that can be told: a stopped plugin's, or not known
    Nobody,
}

/// two origins for the same thing: never more than either
fn lower(a: Origin, b: Origin) -> Origin {
    match (a, b) {
        (a, b) if a == b => a,
        (Origin::User, b) => b,
        (a, Origin::User) => a,
        _ => Origin::Nobody,
    }
}

#[derive(Default)]
pub struct Loads {
    /// keys the user gave, or their playlists led to
    users: HashSet<String>,
    /// what plugins opened (checked then), by key
    opened: HashMap<String, Origin>,
    /// files that were loaded, and whose rights their playlist entries have, by key
    parents: HashMap<String, Origin>,
    /// prefetch-playlist as the user set it (config.toml, the command line), and as it's set now
    prefetch_wish: bool,
    prefetching: bool,
}

impl Loads {
    /// a plugin is stopped: what it opened is nobody's (never anyone else's, nor the user's)
    pub fn forget(&mut self, plugin: usize) {
        for o in self.opened.values_mut().chain(self.parents.values_mut()) {
            if *o == Origin::Plugin(plugin) {
                *o = Origin::Nobody;
            }
        }
    }
}

fn unescape(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// how a name reaches mpv: `Tilde` for loadfile and the track commands (options/path.c, `mp_get_user_path`: "~/" is
/// $HOME), `AsIs` for properties (`stream-open-filename`, `path`, `playlist-path`) and the command line
#[derive(Clone, Copy, PartialEq)]
pub enum Given {
    Tilde,
    AsIs,
}

/// the file mpv opens for a local name, as mpv makes it (common/playlist.c, `playlist_entry_new`: file:// unescaped,
/// then misc/path_utils.c, `mp_normalize_path`: from the current folder, "//" and "/./" dropped, "..": the real path)
pub fn local_path(target: &str, given: Given) -> Option<PathBuf> {
    use std::ffi::OsStr;
    if !matches!(guard::target(target), Target::Local) {
        return None;
    }
    let p = match guard::scheme(target) {
        Some(_) => PathBuf::from(OsStr::from_bytes(&unescape(&target[7..]))),
        None => match target.strip_prefix("~/").filter(|_| given == Given::Tilde) {
            Some(rest) => paths::home().join(rest),
            None => PathBuf::from(target),
        },
    };
    let p = if p.is_absolute() { p } else { std::env::current_dir().ok()?.join(p) };
    if p.components().any(|c| c == Component::ParentDir) {
        return Some(std::fs::canonicalize(&p).unwrap_or(p));
    }
    Some(p.components().collect())
}

/// the one key for whatever mpv is given: a local file where it really is (links followed), an address as written
pub fn key(target: &str, given: Given) -> String {
    match local_path(target, given) {
        Some(p) => format!("file:{}", paths::real(&p).unwrap_or(p).to_string_lossy()),
        None => format!("url:{target}"),
    }
}

/// the user gave it: on the command line, by dropping it, by picking it to open, or it came from what they gave. Only
/// that itself: a file a plugin writes into a folder the user picked is the plugin's (what a picked folder holds
/// when it's opened comes from it, `parents`), and so is one picked to save to (the plugin writes it)
fn user_key(s: &State, k: &str) -> bool {
    s.loads.users.contains(k) || k.strip_prefix("file:").is_some_and(|p| s.picked.iter().any(|x| !x.write && Path::new(p) == x.path))
}

pub fn user_given(s: &State, target: &str, given: Given) -> bool {
    user_key(s, &key(target, given))
}

/// what the user gave: on the command line (at the start), dropped
pub fn users(s: &mut State, names: &[String]) {
    for n in names {
        let k = key(n, Given::AsIs);
        s.loads.users.insert(k);
    }
}

/// whether a plugin may have mpv open something. `playing`: the file that plays now (free)
pub fn check(s: &mut State, plugin: usize, target: &str, given: Given, playing: Option<&str>) -> Result<(), String> {
    let k = key(target, given);
    if user_key(s, &k) {
        return Ok(());
    }
    match guard::target(target) {
        Target::Local => {
            let Some(path) = local_path(target, given) else { return Err(format!("\"{target}\" is no file")) };
            if playing.is_none_or(|p| key(p, Given::AsIs) != k) {
                paths::may_read(s, plugin, path.as_os_str().as_bytes(), "open the file")?;
            }
            Ok(())
        }
        Target::Network(host) => s.permit(plugin, Kind::Streams, "open media from", &host, Want::Anything),
        Target::Unsafe(what) => s.permit(plugin, Kind::Mpv, "open the mpv source", &what, Want::Anything),
    }
}

/// a plugin has mpv open this (it was allowed): what it leads to has the plugin's rights
pub fn opened(s: &mut State, plugin: usize, target: &str, given: Given) -> Result<(), String> {
    let k = key(target, given);
    if user_key(s, &k) {
        return Ok(());
    }
    let o = match s.loads.opened.get(&k) {
        Some(was) => lower(*was, Origin::Plugin(plugin)),
        None if s.loads.opened.len() >= MOST => return Err(format!("a plugin can open at most {MOST} different files and addresses")),
        None => Origin::Plugin(plugin),
    };
    s.loads.opened.insert(k, o);
    Ok(())
}

fn text(s: &State, name: &str) -> Option<String> {
    match s.mpv.get(name) {
        Ok(PVal::Str(t)) if !t.is_empty() => Some(t),
        _ => None,
    }
}

/// whose rights a playlist entry has. `checked`: allowed when it was opened (direct, or a hook's), not yet when it
/// came from a playlist
fn origin_of(s: &State, file: &str, came_from: Option<&str>) -> (Origin, bool) {
    let k = key(file, Given::AsIs);
    if user_key(s, &k) {
        return (Origin::User, true);
    }
    match came_from {
        // (what the file it came from had, as loaded: also when that's the user's, if a plugin's hook made it load
        // something else)
        Some(from) => {
            let fk = key(from, Given::AsIs);
            let o = s.loads.parents.get(&fk).copied().unwrap_or(if user_key(s, &fk) { Origin::User } else { Origin::Nobody });
            (o, o == Origin::User)
        }
        None => (s.loads.opened.get(&k).copied().unwrap_or(Origin::Nobody), true),
    }
}

/// a file mpv is about to open (its `on_load` and `on_load_fail` hooks, after every plugin's): whose it is, whether
/// that one may, and how far it may lead
pub fn on_load(s: &mut State) {
    let Some(path) = text(s, "path") else { return };
    let opening = text(s, "stream-open-filename").unwrap_or_else(|| path.clone());
    let came_from = text(s, "playlist-path");
    let (pk, ok) = (key(&path, Given::AsIs), key(&opening, Given::AsIs));
    let (origin, checked) = if ok == pk {
        origin_of(s, &path, came_from.as_deref())
    } else if user_key(s, &ok) {
        // (a plugin's hook gave another target: it's that plugin's, checked when it was set)
        (Origin::User, true)
    } else {
        (s.loads.opened.get(&ok).copied().unwrap_or(Origin::Nobody), true)
    };
    // (what this entry leads to: entries of a playlist have its name as playlist-path, also when a hook had
    // something else loaded in its place)
    let was = s.loads.parents.get(&pk).copied();
    s.loads.parents.insert(pk.clone(), was.map_or(origin, |w| lower(w, origin)));
    let refused = match origin {
        Origin::User => {
            s.loads.users.insert(ok);
            None
        }
        Origin::Plugin(p) if !checked => check(s, p, &path, Given::AsIs, None).err().map(|e| (s.plugins[p].name.clone(), e)),
        Origin::Plugin(_) => None,
        Origin::Nobody if !checked => Some(("mps".into(), "it came from a playlist of a plugin that's stopped, or of no one known".into())),
        Origin::Nobody if !matches!(guard::target(&opening), Target::Local) => Some(("mps".into(), "a plugin that's stopped opened it".into())),
        Origin::Nobody => None,
    };
    if let Some((who, e)) = refused {
        let from = came_from.map(|f| format!(" (from the playlist \"{f}\")")).unwrap_or_default();
        log(&who, "warn", &format!("\"{opening}\"{from} isn't opened: {e}"));
        skip(s);
    } else if origin != Origin::User {
        if let Some(file) = local_path(&opening, Given::AsIs) {
            limit(s, origin, &file);
        }
    }
    prefetch(s);
}

/// the entry that's loading isn't opened: it leaves the playlist (it would be refused again, round and round with
/// loop-playlist), and the one after it plays
fn skip(s: &mut State) {
    let pos = |name: &str| match s.mpv.get(name) {
        Ok(PVal::Int(i)) => i,
        _ => -1,
    };
    let (current, playing) = (pos("playlist-current-pos"), pos("playlist-playing-pos"));
    // (removing the current entry stops loading it: command.c, `cmd_playlist_remove`)
    let _ = s.mpv.command(&["playlist-remove", &playing.to_string()]);
    if current != playing {
        // (a plugin chose another entry meanwhile: that one plays, this one doesn't)
        let _ = s.mpv.command(&["playlist-play-index", "current"]);
    }
}

/// the sorts of file a plugin's file may lead on from
#[derive(PartialEq, Debug)]
enum Sort {
    Folder,
    Playlist,
    Matroska,
    Other,
}

/// what a file is, by its first bytes (and a playlist by its name too, as mpv's m3u reader takes it:
/// demux_playlist.c, `parse_m3u`)
fn sort(file: &Path) -> Sort {
    use std::io::Read;
    if file.is_dir() {
        return Sort::Folder;
    }
    let mut head = [0u8; 16];
    let n = std::fs::File::open(file).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    let head = head[..n].strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&head[..n]);
    let ext = file.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if head.starts_with(b"\x1A\x45\xDF\xA3") {
        Sort::Matroska
    } else if head.starts_with(b"#EXTM3U") || head.to_ascii_lowercase().starts_with(b"[playlist]") || ["m3u", "m3u8", "pls", "strm"].contains(&ext.as_str()) {
        Sort::Playlist
    } else {
        Sort::Other
    }
}

/// for the file that's loading (not the user's): FFmpeg opens no addresses from it unless its plugin may open
/// streams, and nothing leads on from it but a playlist's or folder's entries (each checked), and Matroska's in a folder
/// the plugin may read
fn limit(s: &mut State, origin: Origin, file: &Path) {
    let may = |kind| matches!(origin, Origin::Plugin(p) if s.everywhere(p, kind));
    if !may(Kind::Streams) {
        let mut opts = match s.mpv.get("demuxer-lavf-o") {
            Ok(PVal::Map(m)) => m,
            _ => vec![],
        };
        opts.retain(|(k, _)| k != "protocol_whitelist");
        opts.push(("protocol_whitelist".into(), PVal::Str(LOCAL_PROTOCOLS.into())));
        if let Err(e) = s.mpv.set("file-local-options/demuxer-lavf-o", &PVal::Map(opts)) {
            log("mps", "error", &format!("couldn't keep FFmpeg to local files for {}: {e}", file.display()));
        }
    }
    let folder_free = |s: &State| match (origin, file.parent()) {
        (Origin::Plugin(p), Some(dir)) => paths::allowed(s, p, dir.as_os_str().as_bytes(), false) == Ok(Some(true)),
        _ => false,
    };
    let demuxer = match sort(file) {
        Sort::Folder => Some("+directory"),
        Sort::Playlist => Some("+playlist"),
        Sort::Matroska if folder_free(s) => Some("+mkv"),
        _ => None,
    };
    let r = match demuxer {
        // (forced: what mpv reads it as is what was let through)
        Some(d) => s.mpv.set("file-local-options/demuxer", &PVal::Str(d.into())),
        None => s.mpv.set("file-local-options/access-references", &PVal::Bool(false)),
    };
    if let Err(e) = r {
        log("mps", "error", &format!("couldn't keep {} from leading to other files: {e}", file.display()));
    }
}

/// runs `run` with the current file's references kept to local ones, then puts them back (a track a plugin without
/// "streams" adds: mpv opens it during the command)
pub fn limited<T>(s: &mut State, plugin: usize, target: &str, run: impl FnOnce(&mut State) -> T) -> T {
    let Some(file) = local_path(target, Given::Tilde) else { return run(s) };
    if user_given(s, target, Given::Tilde) {
        return run(s);
    }
    let names = ["demuxer-lavf-o", "access-references", "demuxer"];
    let keep: Vec<(&str, Option<PVal>)> = names.iter().map(|n| (*n, s.mpv.get(&format!("file-local-options/{n}")).ok())).collect();
    limit(s, Origin::Plugin(plugin), &file);
    // (a track is never a playlist)
    let _ = s.mpv.set("file-local-options/demuxer", &keep[2].1.clone().unwrap_or(PVal::Str(String::new())));
    let _ = s.mpv.set("file-local-options/access-references", &PVal::Bool(false));
    let r = run(s);
    for (n, v) in keep {
        if let Some(v) = v {
            let _ = s.mpv.set(&format!("file-local-options/{n}"), &v);
        }
    }
    r
}

/// at the start: what the user set prefetch-playlist to
pub fn setup(s: &mut State) {
    s.loads.prefetch_wish = matches!(s.mpv.get("prefetch-playlist"), Ok(PVal::Bool(true)));
    s.loads.prefetching = s.loads.prefetch_wish;
    prefetch(s);
}

/// a plugin with the "mpv" permission sets prefetch-playlist: it's what's wished for from now on
pub fn wish_prefetch(s: &mut State, on: bool) {
    s.loads.prefetch_wish = on;
    prefetch(s);
}

/// before a plugin adds to the playlist: nothing is prefetched until it's known whose it all is
pub fn hold_prefetch(s: &mut State) {
    if s.loads.prefetching {
        set_prefetch(s, false);
    }
}

fn set_prefetch(s: &mut State, on: bool) {
    if let Err(e) = s.mpv.set("prefetch-playlist", &PVal::Bool(on)) {
        log("mps", "error", &format!("couldn't change prefetch-playlist: {e}"));
    }
    s.loads.prefetching = on;
}

/// prefetch-playlist as wished, while every entry of the playlist is the user's: mpv prefetches the next entry
/// without its on_load hook. Called in each on_load (prefetching starts only while a file plays, after it) and after
/// plugins add entries (before they do: `hold_prefetch`)
pub fn prefetch(s: &mut State) {
    if !s.loads.prefetch_wish {
        if s.loads.prefetching {
            set_prefetch(s, false);
        }
        return;
    }
    let all_users = match s.mpv.get("playlist") {
        Ok(PVal::List(l)) => l.iter().all(|e| {
            let PVal::Map(m) = e else { return false };
            let field = |name: &str| m.iter().find(|(k, _)| k == name).and_then(|(_, v)| if let PVal::Str(t) = v { Some(t.as_str()) } else { None });
            field("filename").is_some_and(|f| origin_of(s, f, field("playlist-path")).0 == Origin::User)
        }),
        _ => false,
    };
    if all_users != s.loads.prefetching {
        set_prefetch(s, all_users);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_targets() {
        let p = |t: &str| local_path(t, Given::Tilde);
        assert_eq!(p("file:///tmp/a%20b.mkv"), Some(PathBuf::from("/tmp/a b.mkv")));
        assert_eq!(p("FILE:///tmp/x%2"), Some(PathBuf::from("/tmp/x%2")));
        assert_eq!(p("/tmp/x.m3u"), Some(PathBuf::from("/tmp/x.m3u")));
        assert_eq!(p("//tmp//./x.m3u"), Some(PathBuf::from("/tmp/x.m3u")));
        assert_eq!(p("file:///tmp/%2E/x"), Some(PathBuf::from("/tmp/x")));
        assert!(p("~/x").unwrap().starts_with(paths::home()));
        // (mpv reads "~/" only where it's given to loadfile and the track commands)
        assert!(!local_path("~/x", Given::AsIs).unwrap().starts_with(paths::home()) || paths::home() == std::env::current_dir().unwrap());
        assert!(p("rel/x").unwrap().is_absolute());
        // (a space first is a name in the current folder, as mpv takes it)
        assert_eq!(p(" /x"), Some(std::env::current_dir().unwrap().join(" /x").components().collect()));
        assert_eq!(p("http://example.org/x"), None);
        assert_eq!(p("~~/x"), None);
        assert_eq!(p("edl://x"), None);
    }

    #[test]
    fn one_key() {
        let dir = std::env::temp_dir().join(format!("mps-keys-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.m3u"), "x").unwrap();
        std::os::unix::fs::symlink(dir.join("a.m3u"), dir.join("link.m3u")).unwrap();
        let d = dir.to_string_lossy().to_string();
        let k = key(&format!("{d}/a.m3u"), Given::Tilde);
        let pct: String = format!("{d}/a.m3u").chars().map(|c| if c.is_ascii_lowercase() { format!("%{:02X}", c as u8) } else { c.to_string() }).collect();
        for name in [
            format!("file://{d}/a.m3u"),
            format!("FILE://{d}/a.m3u"),
            format!("file://{pct}"),
            format!("{}/a.m3u", d.replace('/', "//")),
            format!("{d}/./a.m3u"),
            format!("{d}/sub/../a.m3u"),
            format!("{d}/link.m3u"),
        ] {
            assert_eq!(key(&name, Given::Tilde), k, "{name}");
            assert_eq!(key(&name, Given::AsIs), k, "{name}");
        }
        assert_ne!(key(&format!(" {d}/a.m3u"), Given::Tilde), k);
        assert_eq!(key("http://x.example/a", Given::Tilde), "url:http://x.example/a");
        let _ = std::fs::remove_file(dir.join("link.m3u"));
        let _ = std::fs::remove_file(dir.join("a.m3u"));
        let _ = std::fs::remove_dir(dir.join("sub"));
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn never_more() {
        use Origin::*;
        assert_eq!(lower(User, Plugin(1)), Plugin(1));
        assert_eq!(lower(Plugin(1), User), Plugin(1));
        assert_eq!(lower(Plugin(1), Plugin(2)), Nobody);
        assert_eq!(lower(Nobody, User), Nobody);
        let mut l = Loads::default();
        l.opened.insert("k".into(), Plugin(3));
        l.parents.insert("p".into(), Plugin(3));
        l.forget(3);
        assert_eq!(l.opened["k"], Nobody);
        assert_eq!(l.parents["p"], Nobody);
    }

    #[test]
    fn sorts() {
        let dir = std::env::temp_dir().join(format!("mps-sorts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = |name: &str, data: &[u8]| {
            std::fs::write(dir.join(name), data).unwrap();
            sort(&dir.join(name))
        };
        assert_eq!(sort(&dir), Sort::Folder);
        assert_eq!(f("a.txt", b"#EXTM3U\nx\n"), Sort::Playlist);
        assert_eq!(f("b", b"\xEF\xBB\xBF[Playlist]\n"), Sort::Playlist);
        assert_eq!(f("c.m3u8", b"#EXT-X-whatever"), Sort::Playlist);
        assert_eq!(f("d.mkv", b"\x1A\x45\xDF\xA3rest"), Sort::Matroska);
        assert_eq!(f("e.cue", b"FILE \"x\" WAVE"), Sort::Other);
        for n in ["a.txt", "b", "c.m3u8", "d.mkv", "e.cue"] {
            let _ = std::fs::remove_file(dir.join(n));
        }
        let _ = std::fs::remove_dir(&dir);
    }
}
