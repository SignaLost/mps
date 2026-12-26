//! Asking the desktop for something through its portal (xdg-desktop-portal, over D-Bus):
//! dialogs for files (dialog.rs), links and files for other apps (opening.rs). libdbus is in mps
//! already, through libmpv.

use dbus::{
    arg::{prop_cast, PropMap, RefArg, Variant},
    blocking::{Connection, Proxy},
    message::MatchRule,
    Path,
};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

pub(super) const NAME: &str = "org.freedesktop.portal.Desktop";
pub(super) const PATH: &str = "/org/freedesktop/portal/desktop";

/// the options of a request
#[derive(Default)]
pub struct Options(PropMap);

impl Options {
    pub fn set(&mut self, key: &str, v: impl RefArg + 'static) {
        self.0.insert(key.into(), Variant(Box::new(v)));
    }
}

/// how a request ended
pub enum End {
    /// with the files that were picked, if it was about that
    Done(Vec<String>),
    /// the user cancelled, or `close` was set
    Cancelled,
    /// some other way (GTK's dialogs say so of Escape)
    Other,
}

/// the window a request is for, as the portal wants it
pub fn parent(handle: Option<String>) -> String {
    handle.map_or(String::new(), |h| format!("wayland:{h}"))
}

/// makes a request (`call` gives the method its arguments) and waits for how it ends; an error
/// is that it couldn't be made
pub fn ask(mut o: Options, close: &AtomicBool, call: impl FnOnce(&Proxy<&Connection>, PropMap) -> Result<(Path<'static>,), dbus::Error>) -> Result<End, String> {
    static N: AtomicU64 = AtomicU64::new(0);
    let said = |e: dbus::Error| e.message().map_or_else(|| e.to_string(), String::from);
    let bus = Connection::new_session().map_err(said)?;
    o.set("handle_token", format!("mps{}_{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));

    // the answer is a signal of the request; which that is comes back from the call, and the
    // signal could be there before it
    type Answer = (Path<'static>, u32, Vec<String>);
    let answers: Arc<Mutex<Vec<Answer>>> = Default::default();
    let sink = answers.clone();
    bus.add_match(MatchRule::new_signal("org.freedesktop.portal.Request", "Response"), move |(code, results): (u32, PropMap), _, m| {
        let uris = prop_cast::<Vec<String>>(&results, "uris").cloned().unwrap_or_default();
        if let Some(p) = m.path() {
            sink.lock().unwrap().push((p.into_static(), code, uris));
        }
        true
    })
    .map_err(said)?;
    let (request,) = call(&bus.with_proxy(NAME, PATH, Duration::from_secs(30)), o.0).map_err(said)?;

    loop {
        bus.process(Duration::from_millis(100)).map_err(said)?;
        if let Some((_, code, uris)) = answers.lock().unwrap().iter().find(|a| a.0 == request) {
            return Ok(match code {
                0 => End::Done(uris.clone()),
                1 => End::Cancelled,
                _ => End::Other,
            });
        }
        if close.load(Ordering::Relaxed) {
            let p = bus.with_proxy(NAME, request, Duration::from_secs(2));
            let _: Result<(), _> = p.method_call("org.freedesktop.portal.Request", "Close", ());
            return Ok(End::Cancelled);
        }
    }
}
