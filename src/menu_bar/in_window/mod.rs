//! The menu bar inside the window, for desktops that don't show one themselves (menu_bar/mod.rs): a real
//! Qt or GTK menu bar, so it looks as the system's style has it. A helper process (helper.rs) runs
//! the toolkit, inside a small compositor of ours (nested.rs).
//!
//! The bar is a sub-surface right above the window's surface, so everything else in mps goes on
//! as if it weren't there: only the window's bounds count it (`App::set_size`).

mod helper;
mod nested;

pub use helper::child_main;

use crate::host::{trust::permission::INPUT_BLOCKED, Cmd, Msg, Out};
use crate::menu_bar::{Ask, Node};
use nested::{Helper, Nested};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_subsurface::WlSubsurface, wl_surface::WlSurface};
use wayland_client::Connection;
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface;

/// a bar taller than this is a mistake
const HEIGHT_MAX: i32 = 200;

// ---------------------------------------------------------------- the bar in the window

/// a picture of the bar, wider than the window
pub struct Strip {
    buffer: WlBuffer,
    free: Arc<AtomicBool>,
    /// in its own pixels
    width: f64,
    rows: f64,
    /// its pixels for one of the window's
    per_unit: f64,
    height: u32,
}

struct Placed {
    surface: WlSurface,
    viewport: WpViewport,
    sub: WlSubsurface,
}

#[derive(Default)]
struct Look {
    placed: Option<Placed>,
    strip: Option<Strip>,
    width: u32,
    shown: bool,
}

/// What the window's thread and the bar's share. The bar's surface follows the window's: what's
/// committed for it counts from the window's next picture on, together with the window's size.
pub struct Bar {
    /// a menu is open
    pub open: AtomicBool,
    look: Mutex<Look>,
    out: Out,
}

impl Bar {
    /// as wide as the window, or away (in fullscreen). For `App::set_size`, which holds back the
    /// window's next picture meanwhile
    pub fn fit(&self, width: u32, shown: bool) {
        let mut l = self.look.lock().unwrap();
        (l.width, l.shown) = (width, shown);
        l.apply();
    }

    fn put(&self, surface: WlSurface, viewport: WpViewport, sub: WlSubsurface) {
        self.look.lock().unwrap().placed = Some(Placed { surface, viewport, sub });
    }

    /// another picture of it, or none
    fn show(&self, strip: Option<Strip>) {
        let mut l = self.look.lock().unwrap();
        let height = strip.as_ref().map_or(0, |s| s.height);
        let before = std::mem::replace(&mut l.strip, strip);
        // (one the compositor still reads goes when it's done: `released`)
        if let Some(b) = before.as_ref().filter(|b| b.free.load(Ordering::SeqCst)) {
            b.buffer.destroy();
        }
        if before.map_or(0, |b| b.height) == height {
            l.apply();
            drop(l);
            crate::render::invalidate();
        } else {
            // (the window's size changes with it: from there)
            self.out.send(Cmd::BarHeight(height));
        }
    }

    fn released(&self, b: &WlBuffer) {
        if self.look.lock().unwrap().strip.as_ref().is_none_or(|s| s.buffer != *b) {
            b.destroy();
        }
    }

    /// its surface is about to go
    fn take_down(&self) {
        let mut l = self.look.lock().unwrap();
        if let Some(p) = l.placed.take() {
            p.sub.destroy();
        }
        if let Some(s) = l.strip.take().filter(|s| s.free.load(Ordering::SeqCst)) {
            s.buffer.destroy();
        }
        self.out.send(Cmd::BarHeight(0));
    }

    /// what else was asked for it (a next frame) counts
    fn commit(&self) {
        if let Some(p) = &self.look.lock().unwrap().placed {
            p.surface.commit();
        }
        crate::render::invalidate();
    }
}

impl Look {
    fn apply(&self) {
        let Some(p) = &self.placed else { return };
        match &self.strip {
            Some(s) if self.shown && self.width > 0 => {
                let wide = (self.width as f64 * s.per_unit).min(s.width);
                p.sub.set_position(0, -(s.height as i32));
                p.surface.set_buffer_scale(1);
                p.viewport.set_source(0.0, 0.0, wide, s.rows);
                p.viewport.set_destination(((wide / s.per_unit).round() as i32).max(1), s.height as i32);
                s.free.store(false, Ordering::SeqCst);
                p.surface.attach(Some(&s.buffer), 0, 0);
                p.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
            }
            _ => p.surface.attach(None, 0, 0),
        }
        p.surface.commit();
    }
}

// ---------------------------------------------------------------- the window's side

pub enum Say {
    Run(bool),
    Width(u32),
    /// the menu says something else now
    News,
    /// a click beside the menus
    Dismiss,
}

/// whether there's a bar in the window, and how high it is
pub struct WindowBar {
    pub bar: Arc<Bar>,
    /// as high as it is, when it's there; 0: none
    pub height: u32,
    /// plugins have put something in the menu bar
    menu: bool,
    /// the desktop shows the menu bar itself (None: not known yet)
    global: Option<bool>,
    /// a plugin doesn't want it in the window
    allowed: bool,
    failed: bool,
    running: bool,
    width: u32,
    thread: Option<(Sender<Say>, RawFd)>,
    /// the window waits with its first picture until the bar is there
    pub show_after: bool,
    to_host: Sender<Msg>,
    conn: Connection,
    window: (WlSurface, XdgSurface),
}

impl WindowBar {
    pub fn new(to_host: &Sender<Msg>, out: &Out, conn: &Connection, window: (WlSurface, XdgSurface)) -> WindowBar {
        let bar = Arc::new(Bar { open: AtomicBool::new(false), look: Default::default(), out: out.clone() });
        WindowBar { bar, height: 0, menu: false, global: None, allowed: true, failed: std::env::var("MPS_MENU_BAR").is_ok_and(|v| v == "off"), running: false, width: 0, thread: None, show_after: false, to_host: to_host.clone(), conn: conn.clone(), window }
    }

    /// it will be there, but isn't yet
    pub fn coming(&self) -> bool {
        self.allowed && !self.failed && self.menu && self.global != Some(true) && self.height == 0
    }

    pub fn menu(&mut self, there: bool, screen: Option<(u32, u32)>) {
        self.menu = there;
        self.update(screen);
        self.say(Say::News);
    }
    pub fn global(&mut self, shown: bool, screen: Option<(u32, u32)>) {
        self.global = Some(shown);
        self.update(screen);
    }
    pub fn allow(&mut self, on: bool, screen: Option<(u32, u32)>) {
        self.allowed = on;
        self.update(screen);
    }
    pub fn failed(&mut self) {
        self.failed = true;
    }
    pub fn width(&mut self, width: u32) {
        if width != self.width {
            self.width = width;
            self.say(Say::Width(width));
        }
    }
    pub fn dismiss(&self) {
        self.say(Say::Dismiss);
    }

    fn update(&mut self, screen: Option<(u32, u32)>) {
        let run = self.menu && self.allowed && !self.failed && self.global == Some(false);
        if run == self.running {
            return;
        }
        self.running = run;
        if self.thread.is_none() {
            let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
            let (tx, rx) = channel();
            self.thread = Some((tx, fd));
            self.say(Say::Width(self.width));
            let (conn, window, bar, to_host) = (self.conn.clone(), self.window.clone(), self.bar.clone(), self.to_host.clone());
            let screen = screen.map_or((1920, 1080), |s| (s.0 as i32, s.1 as i32));
            let _ = std::thread::Builder::new().name("menu bar".into()).spawn(move || {
                let out = bar.out.clone();
                if let Err(e) = run_thread(&conn, window, bar, rx, fd, &to_host, screen) {
                    eprintln!("[mps] no menu bar in the window: {e}");
                    out.send(Cmd::BarFailed);
                }
            });
        }
        self.say(Say::Run(run));
    }

    fn say(&self, s: Say) {
        if let Some((tx, fd)) = &self.thread {
            let _ = tx.send(s);
            unsafe { libc::eventfd_write(*fd, 1) };
        }
    }
}

// ---------------------------------------------------------------- the bar's thread

struct Running {
    child: Child,
    said: Vec<u8>,
    toolkit: &'static str,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// the toolkits to try: the desktop's own first. MPS_MENU_BAR=qt or gtk forces one, for testing (off: none)
fn toolkits() -> Vec<&'static str> {
    match std::env::var("MPS_MENU_BAR").as_deref() {
        Ok("qt") => return vec!["qt"],
        Ok("gtk") => return vec!["gtk"],
        _ => {}
    }
    const GTK: [&str; 8] = ["GNOME", "XFCE", "X-Cinnamon", "MATE", "Budgie", "Unity", "Pantheon", "COSMIC"];
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if desktop.split(':').any(|d| GTK.contains(&d)) { vec!["gtk", "qt"] } else { vec!["qt", "gtk"] }
}

fn start(toolkit: &'static str, width: u32, socket: &UnixStream) -> std::io::Result<Running> {
    let fd = socket.as_raw_fd();
    let mut c = Command::new(crate::app::paths::ITSELF);
    c.arg0("mps").args(["--mps-menu-bar", toolkit, &width.to_string()])
        .env("WAYLAND_SOCKET", fd.to_string())
        .env("QT_QPA_PLATFORM", "wayland")
        .env("GDK_BACKEND", "wayland")
        // (pictures in plain memory: what nested.rs takes)
        .env("GSK_RENDERER", "cairo")
        .env("QT_WAYLAND_DISABLE_WINDOWDECORATION", "1")
        .env("KDE_NO_GLOBAL_MENU", "1")
        .env_remove("DISPLAY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    unsafe {
        c.pre_exec(move || if libc::fcntl(fd, libc::F_SETFD, 0) < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    let child = c.spawn()?;
    if let Some(o) = &child.stdout {
        unsafe { libc::fcntl(o.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    }
    Ok(Running { child, said: vec![], toolkit })
}

impl Running {
    /// what it says: "click 12"
    fn clicks(&mut self) -> Vec<i32> {
        let mut buf = [0u8; 512];
        while let Some(Ok(n @ 1..)) = self.child.stdout.as_mut().map(|o| o.read(&mut buf)) {
            self.said.extend(&buf[..n]);
        }
        let Some(end) = self.said.iter().rposition(|b| *b == b'\n') else { return vec![] };
        let lines: Vec<u8> = self.said.drain(..=end).collect();
        String::from_utf8_lossy(&lines).lines().filter_map(|l| l.strip_prefix("click ")?.parse().ok()).collect()
    }
    fn tell(&mut self, menu: &Node) {
        let mut line = helper::to_json(menu).to_string();
        line.push('\n');
        if let Some(i) = &mut self.child.stdin {
            let _ = i.write_all(line.as_bytes());
        }
    }
}

fn run_thread(conn: &Connection, window: (WlSurface, XdgSurface), bar: Arc<Bar>, rx: Receiver<Say>, wake: RawFd, to_host: &Sender<Msg>, screen: (i32, i32)) -> Result<(), String> {
    let (globals, mut real) = wayland_client::globals::registry_queue_init::<Nested>(conn).map_err(|e| e.to_string())?;
    let mut display = wayland_server::Display::<Nested>::new().map_err(|e| e.to_string())?;
    let mut dh = display.handle();
    let mut n = Nested::new(&globals, &real.handle(), window, bar, &dh).ok_or("the compositor lacks what it needs (wp_viewporter, wl_subcompositor)")?;
    n.screen = screen;
    let mut helper: Option<Running> = None;
    let mut left_to_try = toolkits();
    let (mut run, mut width, mut news) = (false, 0, false);
    loop {
        real.dispatch_pending(&mut n).map_err(|e| e.to_string())?;
        display.dispatch_clients(&mut n).map_err(|e| e.to_string())?;
        for s in rx.try_iter() {
            match s {
                Say::Run(on) => run = on,
                Say::Width(w) => {
                    width = w;
                    n.set_width(w);
                }
                Say::News => news = true,
                Say::Dismiss => n.dismiss(),
            }
        }
        // ---- the helper's life
        if let Some(h) = helper.as_mut() {
            for id in h.clicks() {
                if !INPUT_BLOCKED.load(Ordering::SeqCst) {
                    let _ = to_host.send(Msg::Menu(Ask::Clicked(id)));
                }
            }
            let gone = n.left.load(Ordering::SeqCst) || matches!(h.child.try_wait(), Ok(Some(_)));
            if gone || !run {
                if gone {
                    eprintln!("[mps] the menu bar drawn by {} stopped", if h.toolkit == "qt" { "Qt" } else { "GTK" });
                    left_to_try.retain(|t| *t != h.toolkit);
                }
                helper = None;
                n.clear();
            }
        }
        if run && helper.is_none() {
            let Some(toolkit) = left_to_try.first() else { return Err("neither Qt nor GTK could draw it".into()) };
            let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
            dh.insert_client(ours, Arc::new(Helper(n.left.clone()))).map_err(|e| e.to_string())?;
            helper = Some(start(toolkit, width.max(1), &theirs).map_err(|e| format!("starting the helper: {e}"))?);
            news = true;
        }
        if let (true, Some(h)) = (news, &mut helper) {
            news = false;
            let (tx, answer) = channel();
            let _ = to_host.send(Msg::Menu(Ask::Layout { id: 0, depth: -1, reply: tx }));
            // (plugins can be busy, or wait for a permission prompt: then later)
            match answer.recv_timeout(Duration::from_secs(1)) {
                Ok(Some(menu)) => h.tell(&menu),
                Ok(None) => {}
                Err(_) => news = true,
            }
        }
        // ---- wait for more
        display.flush_clients().map_err(|e| e.to_string())?;
        let _ = real.flush();
        let Some(guard) = real.prepare_read() else { continue };
        let pollin = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let out = helper.as_ref().and_then(|h| h.child.stdout.as_ref()).map_or(-1, |o| o.as_raw_fd());
        let mut fds = [pollin(guard.connection_fd().as_raw_fd()), pollin(display.backend().poll_fd().as_raw_fd()), pollin(wake), pollin(out)];
        unsafe { libc::poll(fds.as_mut_ptr(), 4, if news { 200 } else { -1 }) };
        if fds[0].revents & libc::POLLIN != 0 {
            let _ = guard.read();
        } else {
            drop(guard);
        }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP) != 0 {
            return Ok(());                                    // (the window is closing)
        }
        let mut v = 0;
        unsafe { libc::eventfd_read(wake, &mut v) };
    }
}
