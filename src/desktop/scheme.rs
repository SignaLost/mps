//! Whether the desktop is light or dark: the portal's setting `color-scheme`
//! (org.freedesktop.portal.Settings), read at the start and followed from then on, on a thread of
//! its own.

use dbus::arg::{prop_cast, PropMap, RefArg, Variant};
use dbus::blocking::Connection;
use dbus::message::MatchRule;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

const NAMESPACE: &str = "org.freedesktop.appearance";
const KEY: &str = "color-scheme";
const SETTINGS: &str = "org.freedesktop.portal.Settings";

/// the portal's number, as it was told last (0: no preference, or nobody to ask)
static NOW: AtomicU32 = AtomicU32::new(0);

/// "dark" or "light"; None: the desktop doesn't say
pub fn now() -> Option<&'static str> {
    named(NOW.load(Ordering::Relaxed))
}

/// (the portal's documentation: 1 prefers dark, 2 light, and any other number counts as 0)
fn named(n: u32) -> Option<&'static str> {
    match n {
        1 => Some("dark"),
        2 => Some("light"),
        _ => None,
    }
}

/// follows it from now on: `changed` runs (on that thread) whenever `now` gives something else
pub fn follow(changed: impl Fn() + Send + 'static) {
    let run = move || {
        // (no session bus, or no portal: it stays None)
        if let Err(e) = watch(&changed) {
            println!("[mps] the desktop doesn't say whether it's light or dark: {}", e.message().unwrap_or("no answer"));
        }
    };
    if let Err(e) = std::thread::Builder::new().name("scheme".into()).spawn(run) {
        eprintln!("[mps] can't follow whether the desktop is light or dark: {e}");
    }
}

fn watch(changed: &(impl Fn() + Send + 'static)) -> Result<(), dbus::Error> {
    let bus = Connection::new_session()?;
    // (followed before it's asked for, so no change falls between the two)
    let rule = MatchRule::new_signal(SETTINGS, "SettingChanged").with_sender(super::portal::NAME).with_path(super::portal::PATH);
    let (tx, news) = std::sync::mpsc::channel();
    bus.add_match(rule, move |(namespace, key, v): (String, String, Variant<Box<dyn RefArg>>), _, _| {
        if namespace == NAMESPACE && key == KEY {
            let _ = tx.send(v.0.as_u64());
        }
        true
    })?;
    let tell = |n: Option<u64>| {
        let n = n.map_or(0, |n| n.min(u32::MAX as u64) as u32);
        if named(NOW.swap(n, Ordering::Relaxed)) != named(n) {
            changed();
        }
    };
    // (the first call starts the portal if it isn't running, which can take a while)
    let portal = bus.with_proxy(super::portal::NAME, super::portal::PATH, Duration::from_secs(30));
    let (all,): (HashMap<String, PropMap>,) = portal.method_call(SETTINGS, "ReadAll", (vec![NAMESPACE],))?;
    tell(all.get(NAMESPACE).and_then(|p| prop_cast::<u32>(p, KEY)).map(|n| *n as u64));
    loop {
        for n in news.try_iter() {
            tell(n);
        }
        bus.process(Duration::from_secs(3600))?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_portals_numbers() {
        assert_eq!([0, 1, 2, 3].map(named), [None, Some("dark"), Some("light"), None]);
    }
}
