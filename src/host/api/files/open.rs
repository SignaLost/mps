//! `shell.open`: links and files in other apps, and which of them are allowed.

use crate::host::api::files::{err, results};
use crate::host::api::St;
use crate::host::trust::paths::{full, real};
use crate::host::trust::net::{self, Host};
use crate::host::trust::permission::Kind;
use crate::host::trust::scope::Want;
use crate::host::{Msg, State};
use mlua::{Function, Lua, MultiValue, Value, Variadic};
use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// the scheme of an address ("https", "mailto"): what's no address is a path
pub(super) fn scheme(s: &str) -> Option<String> {
    let (a, _) = s.split_once(':')?;
    let ok = a.starts_with(|c: char| c.is_ascii_alphabetic()) && a.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
    ok.then(|| a.to_ascii_lowercase())
}

/// the site a web link opens, as the browser will read it: one with anything odd before its host isn't opened (a browser
/// takes "\\" for "/", so it could go elsewhere than what was asked about)
pub(in crate::host) fn site(link: &str) -> Result<String, String> {
    let bad = || format!("{link}: that's no web address");
    let rest = link.split_once("://").ok_or_else(bad)?.1;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port) = match host.find(']') {
        Some(end) if host.starts_with('[') => host.split_at(end + 1),
        _ => host.split_at(host.find(':').unwrap_or(host.len())),
    };
    let odd = |c: char| !(c.is_alphanumeric() || "-._".contains(c));
    if host.is_empty() || (!host.starts_with('[') && host.contains(odd)) || !port.trim_start_matches(':').bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    match net::host(host) {
        Host::Site(h) | Host::Device(h) | Host::Here(h) => Ok(h),
    }
}

/// what a target asks for, as shell.open would (a program asks for "programs" besides)
pub fn want(s: &State, plugin: usize, target: &[u8]) -> Result<Want, String> {
    let text = std::str::from_utf8(target).ok().map(str::trim);
    let here = text.and_then(crate::window::drops::file);
    if let Some((scheme, link)) = text.filter(|_| here.is_none()).and_then(|t| scheme(t).map(|s| (s, t))) {
        return Ok(if ["http", "https"].contains(&scheme.as_str()) { Want::Site(site(link)?) } else { Want::Links(format!("{scheme}:")) });
    }
    Ok(Want::Path(real(&full(s, plugin, here.as_ref().map_or(target, |p| p.as_bytes()))?)?))
}

/// whether opening a file could run it: a program, a script, or what stands for one. (Not by
/// its permissions: on a Windows disk every file looks like a program by those)
pub(super) fn is_program(path: &Path) -> bool {
    const NAMES: [&str; 14] = ["desktop", "appimage", "exe", "msi", "bat", "cmd", "com", "lnk", "jar", "run", "sh", "flatpakref", "flatpakrepo", "flatpak"];
    if path.extension().is_some_and(|e| NAMES.contains(&e.to_string_lossy().to_lowercase().as_str())) {
        return true;
    }
    let mut start = [0u8; 4];
    let n = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path).and_then(|mut f| f.read(&mut start)).unwrap_or(0);
    start[..n].starts_with(b"\x7fELF") || start[..n].starts_with(b"MZ") || start[..n].starts_with(b"#!")
}

/// shell.open(link or path, { ask = true, reveal = true }?, function?)
pub fn install_open(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Function> {
    use crate::desktop::opening::{self, Opening, What};
    let st = st.clone();
    lua.create_function(move |lua, args: Variadic<Value>| {
        let how = "open takes (a link or a path, { ask = true, reveal = true }?, function?)";
        let mut args = args.into_iter();
        let Some(Value::String(target)) = args.next() else { return err(how) };
        let (mut ask, mut reveal, mut then) = (false, false, None);
        for a in args {
            match a {
                Value::Table(t) if then.is_none() => {
                    for pair in t.pairs::<String, bool>() {
                        match pair.or_else(|_| err(how))? {
                            (k, b) if k == "ask" => ask = b,
                            (k, b) if k == "reveal" => reveal = b,
                            _ => return err(how),
                        }
                    }
                }
                Value::Function(f) if then.is_none() => then = Some(f),
                Value::Nil => {}
                _ => return err(how),
            }
        }
        if ask && reveal {
            return err("open: ask is for choosing an app, reveal for the file manager: give one of them");
        }
        let mut s = st.borrow_mut();
        let s = &mut *s;
        let allowed = (|| {
            let text = target.to_str().ok().map(|t| t.trim().to_string());
            // (a file's address is its path)
            let here = text.as_deref().and_then(crate::window::drops::file);
            let link = text.filter(|_| here.is_none()).and_then(|t| scheme(&t).map(|s| (s, t)));
            if let Some((scheme, link)) = link {
                if scheme == "file" {
                    return Err(format!("{link}: no file on this computer"));
                }
                if reveal {
                    return Err("reveal is for files, not links".into());
                }
                if link.contains(|c: char| c.is_whitespace() || c.is_control()) {
                    return Err("a link has no spaces in it (%20 stands for one)".into());
                }
                // (for a web page only the host is shown, as everywhere; for other links what
                // kind it is, which decides the app)
                let (what, shown, want) = match scheme.as_str() {
                    "http" | "https" => {
                        let host = site(&link)?;
                        ("open a web page at", host.clone(), Want::Site(host))
                    }
                    _ => ("open another app with a link of the kind", format!("{scheme}:"), Want::Links(format!("{scheme}:"))),
                };
                s.permit(plugin, Kind::OpenApps, what, &shown, want)?;
                return Ok(What::Link(link));
            }
            let path = real(&full(s, plugin, here.as_ref().map_or(&target.as_bytes()[..], |p| p.as_bytes()))?)?;
            if !reveal && is_program(&path) {
                crate::host::api::programs::permit(s, plugin, &path)?;
            } else {
                s.permit(plugin, Kind::OpenApps, if reveal { "show in the file manager" } else { "open in another app" }, &path.to_string_lossy(), Want::Path(path.clone()))?;
            }
            fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(if reveal { What::InFolder(path) } else { What::File(path) })
        })();
        match (allowed, then) {
            (Ok(what), then) => {
                let id = s.id();
                let waits = then.is_some();
                if let Some(f) = then {
                    s.answers.insert(id, (plugin, f));
                }
                let o = Opening { id, plugin, what, ask, parent: s.window_handle.clone() };
                if s.loading {
                    // (no window yet to take the focus from)
                    opening::start(o, None, s.to_host.clone());
                } else {
                    s.out.send(crate::host::Cmd::Open(o));
                }
                Ok(if waits { MultiValue::new() } else { MultiValue::from_vec(vec![Value::Boolean(true)]) })
            }
            (Err(e), None) => results(lua, false, &Err(e)),
            (Err(e), Some(f)) => {
                let id = s.id();
                s.answers.insert(id, (plugin, f));
                let _ = s.to_host.send(Msg::FileReply { id, gives: false, result: Err(e) });
                Ok(MultiValue::new())
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_programs() {
        assert_eq!(scheme("https://thetvdb.com/x").as_deref(), Some("https"));
        assert_eq!(scheme("MAILTO:a@b").as_deref(), Some("mailto"));
        for p in ["/a/b: c.mkv", "~/x:y", "theme.toml", "./a:b", "a b:c", ":x"] {
            assert_eq!(scheme(p), None, "{p}");
        }
        assert_eq!(site("https://TheTVDB.com/subscribe#x").as_deref(), Ok("thetvdb.com"));
        assert_eq!(site("http://127.1:8080/ä?x=@y").as_deref(), Ok("localhost"));
        assert_eq!(site("http://[::1]:80").as_deref(), Ok("localhost"));
        for l in ["https:\\\\evil.org", "https://good.org\\@evil.org/", "https://good.org@evil.org", "https:///x", "http:evil.org"] {
            assert!(site(l).is_err(), "{l}");
        }
        assert!(is_program(Path::new("/proc/self/exe")));
        assert!(is_program(Path::new("/nowhere/x.Desktop")));
        assert!(!is_program(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))));
        assert!(!is_program(Path::new("/")));
    }
}
