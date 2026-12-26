//! Pictures from media files that are kept on disk (`keep = true`), so a list of episodes doesn't
//! have the disk find its place in every one of them again: one database in mps's cache folder,
//! which can be deleted at any time.
//!
//! A picture belongs to a file's size and time of change, so it's made anew when the file is
//! another, and stays when it's only moved or renamed. It's kept once, in the largest size that
//! was asked for; smaller ones are made from that.

use crate::media::{At, View, What};
use rusqlite::{params, Connection, ErrorCode, OptionalExtension};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// the longest side a picture is kept with, unless a larger one is wanted
pub const SIDE: u32 = 480;
/// of its quality, 0 to 100
pub const QUALITY: i32 = 80;
/// how large the file may get; the pictures that weren't shown for the longest time go first
const MOST: i64 = 256 << 20;
const DAY: i64 = 86400;

static FILE: OnceLock<PathBuf> = OnceLock::new();

/// where it is
pub fn at(cache: &Path) {
    let _ = FILE.set(cache.join("pictures.db"));
}

/// which picture of which file, and how it's taken
pub fn key(file: &std::fs::Metadata, what: What, view: &View) -> String {
    use std::os::unix::fs::MetadataExt;
    let mut what = match what {
        What::Cover => "cover".to_string(),
        What::Frame { at, exact } => {
            let at = match at {
                At::Seconds(s) => format!("{s:.3}"),
                At::Percent(p) => format!("{p}%"),
            };
            format!("{at}{}", if exact { " exact" } else { "" })
        }
    };
    if let Some([x, y, w, h]) = view.crop {
        what += &format!(" crop {w}x{h}+{x}+{y}");
    }
    if let Some(a) = view.aspect {
        what += &format!(" aspect {a:.4}");
    }
    if let Some(r) = view.rotate {
        what += &format!(" rotate {r}");
    }
    format!("{} {}.{:09} {what}", file.size(), file.mtime(), file.mtime_nsec())
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub struct Store(Connection);

impl Store {
    /// None: pictures aren't kept then, and nothing else changes
    pub fn open() -> Option<Store> {
        // (one at a time: making it, and making it anew, are no business for two threads)
        static OPENING: Mutex<()> = Mutex::new(());
        let _one = OPENING.lock().unwrap_or_else(|e| e.into_inner());
        let path = FILE.get()?;
        std::fs::create_dir_all(path.parent()?).ok()?;
        let mut tries = 0;
        loop {
            let e = match Store::open_at(path, MOST) {
                Ok(s) => return Some(s),
                Err(e) => e,
            };
            tries += 1;
            match e.sqlite_error_code() {
                // another mps is making it (SQLite doesn't wait for a change to `wal`)
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) if tries < 20 => std::thread::sleep(Duration::from_millis(50)),
                // (it's only a cache)
                Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt) if tries < 3 => {
                    for end in ["", "-wal", "-shm"] {
                        let _ = std::fs::remove_file(path.with_file_name(format!("pictures.db{end}")));
                    }
                }
                _ => {
                    crate::host::log("mps", "warn", &format!("pictures can't be kept: {}: {e}", path.display()));
                    return None;
                }
            }
        }
    }

    fn open_at(path: &Path, most: i64) -> rusqlite::Result<Store> {
        let mut c = Connection::open(path)?;
        c.busy_timeout(Duration::from_secs(2))?;
        // (with the log beside it, readers and a writer don't wait for each other, also of two MPSs)
        c.pragma_update(None, "journal_mode", "wal")?;
        c.pragma_update(None, "synchronous", "normal")?;
        c.pragma_update(None, "trusted_schema", false)?;
        let t = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        t.execute_batch("create table if not exists pictures (key text primary key, side int not null, whole int not null, used int not null, data blob not null);")?;
        let bytes: i64 = t.query_row("select coalesce(sum(length(data)), 0) from pictures", [], |r| r.get(0))?;
        if bytes > most {
            // down to three quarters, so it isn't done at every start
            t.execute(
                "delete from pictures where rowid in (select rowid from (select rowid, sum(length(data)) over (order by used desc, rowid desc) as before from pictures) where before > ?1)",
                [most / 4 * 3],
            )?;
        }
        t.commit()?;
        Ok(Store(c))
    }

    /// the picture, if it's there and large enough: `side` is the longest one wanted
    pub fn get(&self, key: &str, side: u32) -> Option<Vec<u8>> {
        let (data, used): (Vec<u8>, i64) = self
            .0
            .prepare_cached("select data, used from pictures where key = ?1 and (whole or side >= ?2)")
            .ok()?
            .query_row(params![key, side], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()??;
        // (once a day is enough to know which ones are in use)
        if now() - used > DAY {
            let _ = self.0.execute("update pictures set used = ?2 where key = ?1", params![key, now()]);
        }
        Some(data)
    }

    /// `whole`: the picture in the file is no larger than this
    pub fn put(&self, key: &str, side: u32, whole: bool, data: &[u8]) {
        let r = self
            .0
            .prepare_cached("insert or replace into pictures (key, side, whole, used, data) values (?1, ?2, ?3, ?4, ?5)")
            .and_then(|mut s| s.execute(params![key, side, whole, now(), data]));
        if let Err(e) = r {
            crate::host::log("mps", "warn", &format!("a picture couldn't be kept: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept() {
        let dir = std::env::temp_dir().join(format!("mps-kept-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pictures.db");
        let s = Store::open_at(&path, 1000).unwrap();
        s.put("a", 480, false, &[1; 400]);
        s.put("b", 200, true, &[2; 400]);
        assert_eq!(s.get("a", 300).unwrap(), [1; 400]);
        assert!(s.get("a", 481).is_none() && s.get("c", 1).is_none());
        // (there is no larger one)
        assert!(s.get("b", 2000).is_some());
        // a second one at the same time
        Store::open_at(&path, 1000).unwrap().put("c", 480, false, &[3; 400]);
        assert!(s.get("c", 480).is_some());
        drop(s);
        // too many: the ones used last stay
        let s = Store::open_at(&path, 1000).unwrap();
        assert_eq!(["a", "b", "c"].map(|k| s.get(k, 1).is_some()), [false, false, true]);
        drop(s);
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(dir.join(format!("pictures.db{end}")));
        }
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn keys() {
        let m = std::fs::metadata(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
        let taken = |view: View| key(&m, What::Frame { at: At::Seconds(27.0), exact: false }, &view);
        let k = |at, exact| key(&m, What::Frame { at, exact }, &View::default());
        assert_ne!(k(At::Seconds(27.0), false), k(At::Percent(27.0), false));
        assert_ne!(k(At::Seconds(27.0), false), k(At::Seconds(27.0), true));
        assert_eq!(k(At::Percent(27.0), false), k(At::Percent(27.0), false));
        let views = [
            View::default(),
            View { crop: Some([0, 60, 640, 240]), ..View::default() },
            View { crop: Some([0, 60, 640, 241]), ..View::default() },
            View { aspect: Some(1.5), ..View::default() },
            View { rotate: Some(0), ..View::default() },
            View { rotate: Some(90), ..View::default() },
        ];
        for (i, a) in views.iter().enumerate() {
            for (j, b) in views.iter().enumerate() {
                assert_eq!(taken(*a) == taken(*b), i == j);
            }
        }
    }
}
