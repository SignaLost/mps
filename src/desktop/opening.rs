//! Links, files and folders opened in other apps.
//!
//! With the app that is set for it, through xdg-open: the desktop's portal would ask which app
//! for anything but web pages, mail and folders (its should_use_default_app). Choosing the app,
//! and showing a file in its folder, are the portal's OpenURI. Where one is missing, the other
//! does what it can.
//! https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.OpenURI.html
//!
//! The compositor lets another app come to the front only with a token from the window the user
//! is in (xdg-activation), made with their last key or click: the window's thread gets it first.

use crate::{host::Msg, desktop::portal, App};
use smithay_client_toolkit::activation::{ActivationHandler, ActivationState, RequestData};
use smithay_client_toolkit::shell::WaylandSurface;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use wayland_client::QueueHandle;

const OPEN: &str = "org.freedesktop.portal.OpenURI";

#[derive(Clone, Debug)]
pub enum What {
    Link(String),
    File(PathBuf),
    /// the file, shown in its folder
    InFolder(PathBuf),
}

/// something to open, and who asked
#[derive(Clone, Debug)]
pub struct Opening {
    pub id: u64,
    pub plugin: usize,
    pub what: What,
    /// the user chooses the app
    pub ask: bool,
    /// mps's window, as `Msg::WindowHandle` gave it
    pub parent: Option<String>,
}

impl App {
    /// opens it once there's a token
    pub fn open(&self, o: Opening, qh: &QueueHandle<App>) {
        let Some(a) = &self.activation else { return start(o, None, self.to_host.clone()) };
        let seat_and_serial = self.seat_state.seats().next().map(|s| (s, self.clipboard.serial));
        a.request_token(qh, RequestData { app_id: Some("mps".into()), seat_and_serial, surface: Some(self.window.wl_surface().clone()), udata: o });
    }
}

impl ActivationHandler for App {
    type RequestUdata = Opening;
    fn new_token(&mut self, token: String, data: &RequestData<Opening>) {
        start(data.udata.clone(), Some(token), self.to_host.clone());
    }
}

pub fn bind(globals: &wayland_client::globals::GlobalList, qh: &QueueHandle<App>) -> Option<ActivationState> {
    ActivationState::bind(globals, qh).ok()
}

/// opens it, on a thread of its own; how it went is `Msg::Opened`
pub fn start(o: Opening, token: Option<String>, to_host: Sender<Msg>) {
    let _ = std::thread::Builder::new().name("opening".into()).spawn(move || {
        let (id, plugin) = (o.id, o.plugin);
        let result = run(o, token);
        let _ = to_host.send(Msg::Opened { id, plugin, result });
    });
}

/// Ok(false): the user was asked which app, and cancelled
fn run(o: Opening, token: Option<String>) -> Result<bool, String> {
    if o.ask || matches!(o.what, What::InFolder(_)) {
        return portal(&o, &token).or_else(|e| xdg_open(&o.what, &token).unwrap_or(Err(e)));
    }
    match xdg_open(&o.what, &token) {
        Some(r) => r,
        None => portal(&o, &token).map_err(|e| format!("there's no xdg-open, and {e}")),
    }
}

fn portal(o: &Opening, token: &Option<String>) -> Result<bool, String> {
    let mut options = portal::Options::default();
    if let Some(t) = token {
        options.set("activation_token", t.clone());
    }
    if o.ask {
        options.set("ask", true);
    }
    let parent = portal::parent(o.parent.clone());
    // (a handle that names the file, without reading it)
    let name = |p: &PathBuf| std::fs::OpenOptions::new().read(true).custom_flags(libc::O_PATH).open(p).map_err(|e| format!("{}: {e}", p.display()));
    let never = AtomicBool::new(false);
    let end = match &o.what {
        What::Link(l) => portal::ask(options, &never, |p, options| p.method_call(OPEN, "OpenURI", (parent, l, options))),
        What::File(f) | What::InFolder(f) => {
            let file = name(f)?;
            let call = if matches!(o.what, What::File(_)) { "OpenFile" } else { "OpenDirectory" };
            portal::ask(options, &never, |p, options| p.method_call(OPEN, call, (parent, file, options)))
        }
    };
    match end {
        Ok(portal::End::Done(_)) => Ok(true),
        Ok(portal::End::Cancelled) => Ok(false),
        Ok(portal::End::Other) => Err("the desktop couldn't open it: is there an app for it?".into()),
        Err(e) => Err(format!("the desktop's portal (xdg-desktop-portal) couldn't be asked: {e}")),
    }
}

/// with the app that is set for it. None: there's no xdg-open
fn xdg_open(what: &What, token: &Option<String>) -> Option<Result<bool, String>> {
    let mut c = Command::new("xdg-open");
    match what {
        What::Link(l) => c.arg(l),
        What::File(p) => c.arg(p),
        What::InFolder(p) => c.arg(p.parent().unwrap_or(p)),
    };
    if let Some(t) = token {
        c.env("XDG_ACTIVATION_TOKEN", t);
    }
    let mut child = match c.stdin(Stdio::null()).stdout(Stdio::null()).spawn() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => return Some(Err(format!("xdg-open: {e}"))),
        Ok(c) => c,
    };
    // (it may run for as long as the app does: what fails, fails soon)
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        match child.try_wait() {
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Ok(Some(s)) if s.success() => return Some(Ok(true)),
            Ok(Some(s)) => return Some(Err(format!("the desktop couldn't open it: is there an app for it? (xdg-open, {s})"))),
            Err(e) => return Some(Err(format!("xdg-open: {e}"))),
        }
    }
    std::thread::spawn(move || child.wait());
    Some(Ok(true))
}
