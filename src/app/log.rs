//! mps's log: what it prints goes to the terminal and to mps.log in the config folder (beside
//! config.toml, where it's looked for), with mpv's warnings and errors (`player`), so a plugin
//! that failed can be looked up after the fact. One file, written over by each run. The helpers
//! mps starts (`--mps-prompt`, `--mps-menu-bar`) never open it: they print to the terminal only.
//!
//! `println!` and `eprintln!` are this module's (main.rs), so everything mps prints goes through it.

use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static FILE: OnceLock<(Mutex<std::fs::File>, Instant)> = OnceLock::new();

/// opens the log for this run, in `dir` (what the run before wrote is gone)
pub fn open(dir: &std::path::Path) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let path = dir.join("mps.log");
    let Ok(mut f) = std::fs::File::create(&path) else { return };
    let args: Vec<String> = std::env::args().collect();
    let _ = writeln!(f, "mps {}, started {}\n{}\n", env!("CARGO_PKG_VERSION"), wall_clock(), args.join(" "));
    let _ = FILE.set((Mutex::new(f), Instant::now()));
}

/// a line for the terminal (`err`: on stderr) and the log
pub fn line(err: bool, args: std::fmt::Arguments) {
    let text = std::fmt::format(args);
    if err {
        let _ = writeln!(std::io::stderr(), "{text}");
    } else {
        let _ = writeln!(std::io::stdout(), "{text}");
    }
    to_file(&text);
}

/// a line for the log only (mpv prints its own to the terminal)
pub fn to_file(text: &str) {
    let Some((f, start)) = FILE.get() else { return };
    let at = start.elapsed().as_secs_f64();
    if let Ok(mut f) = f.lock() {
        for l in text.lines() {
            let _ = writeln!(f, "{at:9.3}  {l}");
        }
    }
}

/// the local date and time, as the C library has it
fn wall_clock() -> String {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        let mut buf = [0u8; 64];
        let n = libc::strftime(buf.as_mut_ptr() as *mut libc::c_char, buf.len(), c"%Y-%m-%d %H:%M:%S".as_ptr(), &tm);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}
