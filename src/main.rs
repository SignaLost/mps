//! mps, a media player shell: a thin Wayland window around mpv.
//!
//! The app owns the window, gets pictures onto it, and passes input and window state to
//! plugins. It has no interface and no behaviour of its own: with no plugins it plays
//! what it's given and shows the video, nothing else.
//!
//! One surface, the window's own: mpv draws each video frame through OpenGL (EGL) into an
//! image shared with the interface thread (src/video/), which puts it on screen through
//! Vulkan, with the subtitles and the plugins' layers under and over it, once a refresh.
//! While there's nothing but the video, the image itself is shown, on a second surface.
//!
//! Threads: this one (Wayland), the plugin host (all Luau), the player's events, the
//! video, the interface, and a few for subtitles and media files.
//!
//!   mps [--mpv-option=value ...] [file ...]
//!
//! Configuration lives in $XDG_CONFIG_HOME/mps (or MPS_CONFIG_DIR): config.toml for
//! mps's settings and the player's options, plugins/ for plugins.

// everything mps prints goes to its log too (app/log.rs); before the modules, so it's theirs
macro_rules! println {
    ($($t:tt)*) => { $crate::app::log::line(false, format_args!($($t)*)) };
}
macro_rules! eprintln {
    ($($t:tt)*) => { $crate::app::log::line(true, format_args!($($t)*)) };
}

mod app;
mod desktop;
mod host;
mod media;
mod menu_bar;
mod mpv;
mod prompt;
mod render;
mod subs;
mod ui;
mod video;
mod window;

use app::paths::{config_dir, xdg};
use host::{Cmd, Initial, Msg, WinState};
use mpv::events::mpv_events;
use render::scale::SurfaceScale;
use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::output::OutputState;
use smithay_client_toolkit::registry::RegistryState;
use smithay_client_toolkit::seat::keyboard::Modifiers;
use smithay_client_toolkit::seat::pointer::CursorIcon;
use smithay_client_toolkit::seat::SeatState;
use smithay_client_toolkit::shell::xdg::window::WindowDecorations;
use smithay_client_toolkit::shell::xdg::{XdgShell, XdgSurface as _};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::Shm;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use video::sync::AvSync;
use wayland_client::globals::registry_queue_init;
use wayland_client::Connection;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::presentation_time::client::wp_presentation::WpPresentation;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use window::input::input_blocked;
use window::input::scripted::test_input;
use window::{App, ScaleOf};

/// what the drawing threads share
pub struct Shared {
    /// Held while the window takes in a change (its size, the compositor's configure, which
    /// is acknowledged at once), and by the drawing thread from checking the size until its
    /// picture is committed. Otherwise a picture of the old size could be the first one after
    /// the acknowledgement: a window going back to floating would show for a moment as large
    /// as the screen, at its floating place.
    pub commits: std::sync::Mutex<()>,
    /// the player has shut down: drawing stops
    pub player_gone: AtomicBool,
    /// The window may show itself. At the start it waits for the first file and for what the
    /// plugins make of it: a window's place is chosen as it appears, for the size it has then,
    /// and one that's resized after that moves off the middle. (Not for long: `render::PATIENCE`)
    pub may_show: AtomicBool,
    /// the size of the last picture on the window, in logical pixels: width << 32 | height
    pub committed: AtomicU64,
    /// the window's size in logical pixels, and its scale in 120ths (100% = 120)
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub scale120: AtomicU32,
    /// pointer position in logical pixels (-1: not over the window), for shaders
    pub pointer_x: AtomicI32,
    pub pointer_y: AtomicI32,
    /// a shader that's shown reads it: it's drawn again as the pointer moves
    pub pointer_read: AtomicBool,
    /// counts the changes of the window's size and its menu bar's height: a picture is committed
    /// with the count it was drawn after (`render::AskFrame`), so its frame callback says the
    /// compositor has the change (`App::settling`)
    pub placed: AtomicU64,
    /// the window's surface scales with a viewport (fractional scales work)
    pub viewport: AtomicBool,
    /// how far starting up is, for the drawing threads, which begin before the window is there (`wait_for`)
    pub stage: (std::sync::Mutex<Stage>, std::sync::Condvar),
    /// wakes this thread's loop
    pub wake: host::Wake,
}

#[derive(Clone, Copy, PartialEq, PartialOrd)]
pub enum Stage {
    /// plugins are loading
    Loading,
    /// they have set what they want of mpv's options
    Loaded,
    /// the compositor has said how large the window is
    Configured,
}

impl Shared {
    /// where the pointer is, in logical pixels (None: not over the window)
    pub fn pointer_at(&self, at: Option<(f64, f64)>) {
        let (x, y) = at.map_or((-1, -1), |(x, y)| (x as i32, y as i32));
        self.pointer_x.store(x, Ordering::Relaxed);
        self.pointer_y.store(y, Ordering::Relaxed);
        if self.pointer_read.load(Ordering::Relaxed) {
            render::invalidate();
        }
    }
    fn reached(&self, s: Stage) {
        *self.stage.0.lock().unwrap() = s;
        self.stage.1.notify_all();
    }
    pub fn wait_for(&self, s: Stage) {
        let _at = self.stage.1.wait_while(self.stage.0.lock().unwrap(), |at| *at < s).unwrap();
    }
}

/// a raw pointer that's handed to another thread (libwayland is thread-safe; the
/// objects outlive the threads, which are joined before they're dropped)
#[derive(Clone, Copy)]
pub struct Ptr(pub *mut std::ffi::c_void);
unsafe impl Send for Ptr {}

/// user data for the protocol objects the app binds itself
struct Own;

fn main() {
    video::share::configure();
    // a permission prompt (a short-lived copy of mps: see prompt/mod.rs)
    {
        let a: Vec<String> = std::env::args().take(3).collect();
        if a.len() == 3 && a[1] == "--mps-prompt" {
            prompt::child_main(&a[2]);
        }
        if let Some(w) = std::env::args().nth(3).filter(|_| a.len() == 3 && a[1] == "--mps-menu-bar") {
            menu_bar::in_window::child_main(&a[2], &w);
        }
    }
    // (mpv needs LC_NUMERIC "C" (client.h); Rust doesn't change the locale, so it holds)
    let mut options: Vec<(String, String)> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut only_files = false;
    for a in std::env::args().skip(1) {
        if only_files || !a.starts_with("--") {
            // (file managers may give file:// addresses)
            files.push(window::drops::file(&a).unwrap_or(a));
        } else if a == "--" {
            only_files = true;
        } else {
            let a = &a[2..];
            match a.split_once('=') {
                Some((k, v)) => options.push((k.into(), v.into())),
                None => match a.strip_prefix("no-") {
                    Some(k) => options.push((k.into(), "no".into())),
                    None => options.push((a.into(), "yes".into())),
                },
            }
        }
    }
    let paths = host::Paths { config: config_dir(), data: xdg("XDG_DATA_HOME", ".local/share"), cache: xdg("XDG_CACHE_HOME", ".cache") };
    app::log::open(&paths.config);
    media::kept::at(&paths.cache);
    let config = app::config::read(&paths.config);
    // (libmpv is loaded at start, whichever is installed: older than mpv 0.42 isn't enough, docs/DEVELOPMENT.md)
    let api = unsafe { mpv::mpv_client_api_version() };
    if api < ((2 << 16) | 6) {
        eprintln!("[mps] needs mpv 0.42 or newer: this libmpv's client API is {}.{}, mpv 0.42's is 2.6", api >> 16, api & 0xffff);
        std::process::exit(1);
    }

    // ---- the player (client.h: created, configured, then initialized)
    let handle = unsafe { mpv::mpv_create() };
    assert!(!handle.is_null(), "mpv_create failed");
    let mpv = mpv::Handle(handle);
    // mpv's own config folder, scripts and key bindings are never loaded: mps passes on
    // its config.toml's, then sets what it must own (later settings win).
    mpv.set_option("config", "no");
    // mps's name towards the audio system (PipeWire's node, application name and id,
    // icon name: mpv uses this one value for all of them). Before config.toml's, which
    // may change it.
    mpv.set_option("audio-client-name", "mps");
    for (k, v) in &config.mpv {
        mpv.set_option_to(k, v);
    }
    for (k, v) in [
        ("terminal", "yes"),
        ("input-terminal", "no"),
        ("input-default-bindings", "no"),
        ("input-builtin-bindings", "no"),
        // (mpv's own scripts, built in or not: their jobs belong to plugins)
        ("load-scripts", "no"),
        ("osc", "no"),
        ("ytdl", "no"),
        ("load-stats-overlay", "no"),
        ("load-console", "no"),
        ("load-osd-console", "no"),
        ("load-auto-profiles", "no"),
        ("load-select", "no"),
        ("load-positioning", "no"),
        ("load-commands", "no"),
        ("load-context-menu", "no"),
        ("idle", "yes"),
        ("vo", "libmpv"),
    ] {
        if config.mpv.iter().any(|(o, to)| o == k && !matches!(to, mpv::PVal::Str(s) if s == v)) {
            eprintln!("[mps] config.toml: mpv.{k} does nothing: mps always sets it to {v}");
        }
        mpv.set_option(k, v);
    }
    for (k, v) in &options {
        if k != "vo" {
            mpv.set_option(k, v);
        }
    }
    // (no window is "forced" until there is a render context to draw it with)
    let force_window = mpv.property("force-window").unwrap_or_default();
    mpv.set_option("force-window", "no");
    let r = unsafe { mpv::mpv_initialize(handle) };
    assert!(r >= 0, "mpv_initialize: {}", mpv::err(r));
    // (mpv prints them to the terminal itself; for the log, its warnings and errors come as events)
    unsafe { mpv::mpv_request_log_messages(handle, c"warn".as_ptr()) };

    // ---- the plugin host. Plugins load before the window exists: they decide how it's
    // created (size, maximized, fullscreen).
    let (to_host, host_rx) = mpsc::channel::<Msg>();
    let (to_main, main_rx) = mpsc::channel::<Cmd>();
    {
        let to_host = to_host.clone();
        desktop::scheme::follow(move || {
            let _ = to_host.send(Msg::ColorScheme);
        });
    }
    let mut wake = [0i32; 2];
    unsafe {
        libc::pipe2(wake.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let out = host::Out { tx: to_main, wake: host::Wake(wake[1]) };
    let to_self = out.clone();
    // (before the graphics card is opened: loading its libraries holds up new threads)
    let host_thread = {
        let args = files.clone();
        std::thread::Builder::new().name("plugins".into()).spawn({
            let to_host = to_host.clone();
            move || host::run(mpv, host_rx, to_host, out, paths, args)
        }).unwrap()
    };
    // where mpv puts the video (see video::place), and what it plays
    for (id, name) in [(video::place::OBSERVE_OSD, "osd-dimensions"), (video::place::OBSERVE_KEEPASPECT, "keepaspect"), (host::api::media::OBSERVE_PATH, "path")].into_iter().chain(host::api::sounds::OBSERVED) {
        if let Err(e) = mpv.observe(id, name) {
            eprintln!("[mps] observing {name}: {e}");
        }
    }
    let subs_thread = subs::start(mpv);
    let event_thread = {
        let to_host = to_host.clone();
        std::thread::Builder::new().name("mpv-events".into()).spawn(move || mpv_events(mpv, to_host)).unwrap()
    };

    // ---- the window's one surface, which the interface thread draws, video included
    let conn = Connection::connect_to_env().expect("no Wayland display (is WAYLAND_DISPLAY set?)");
    let (globals, mut event_queue) = registry_queue_init::<App>(&conn).unwrap();
    let qh = event_queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor not available");
    let surface = compositor.create_surface(&qh);
    let viewporter: Option<WpViewporter> = globals.bind(&qh, 1..=1, Own).ok();
    let window_scale = SurfaceScale { surface: surface.clone(), viewport: viewporter.as_ref().map(|v| v.get_viewport(&surface, &qh, Own)) };
    // when frames really reach the screen (presentation-time), for keeping the audio with them
    let presentation: Option<WpPresentation> = globals.bind(&qh, 1..=1, ()).ok();

    let direct = video::direct::Direct::new(&conn, &globals, &qh, compositor.wl_compositor(), &surface, viewporter.as_ref(), presentation.clone());

    let shared = Arc::new(Shared {
        commits: Default::default(),
        player_gone: AtomicBool::new(false),
        may_show: AtomicBool::new(files.is_empty()),
        committed: AtomicU64::new(0),
        width: AtomicU32::new(0),
        height: AtomicU32::new(0),
        scale120: AtomicU32::new(120),
        pointer_x: AtomicI32::new(-1),
        pointer_read: AtomicBool::new(false),
        pointer_y: AtomicI32::new(-1),
        placed: AtomicU64::new(0),
        viewport: AtomicBool::new(window_scale.viewport.is_some()),
        stage: (std::sync::Mutex::new(Stage::Loading), std::sync::Condvar::new()),
        wake: to_self.wake,
    });
    PLAYER_GONE.set(shared.clone()).ok();

    // ---- the two drawing threads: opening the graphics card takes about as long as loading plugins, so both go on at once
    let display = Ptr(conn.backend().display_ptr() as *mut _);
    let video_thread = {
        let shared = shared.clone();
        std::thread::Builder::new().name("video".into()).spawn(move || video::run(mpv, display, shared)).unwrap()
    };
    let ui_thread = {
        let shared = shared.clone();
        let (s, q) = (surface.clone(), qh.clone());
        let ask_frame: render::AskFrame = Box::new(move |placed| {
            s.frame(&q, window::Picture { placed });
        });
        let ask_presented: render::AskPresented = match &presentation {
            Some(p) => {
                let (p, s, q) = (p.clone(), surface.clone(), qh.clone());
                Box::new(move |target| {
                    p.feedback(&s, &q, target);
                })
            }
            None => Box::new(|_| {}),
        };
        let ask_sizes: render::AskSizes = {
            let tx = to_host.clone();
            Box::new(move |at, period, shown| {
                let _ = tx.send(Msg::Step { at, period, shown });
            })
        };
        let report: render::ReportStop = {
            let tx = to_host.clone();
            Box::new(move |elem, why| {
                let _ = tx.send(Msg::ShaderStopped { elem: elem as ui::Id, why });
            })
        };
        std::thread::Builder::new().name("interface".into()).spawn(move || render::run(display, window_scale, direct, shared, ask_frame, ask_presented, ask_sizes, report)).unwrap()
    };

    // (said while plugins load: there's no window yet)
    let mut menu_in_window = true;
    let initial: Initial = loop {
        match main_rx.recv() {
            Ok(Cmd::MenuInWindow(on)) => menu_in_window = on,
            Ok(Cmd::Initial(i)) => break i,
            Ok(_) => continue,
            Err(_) => panic!("the plugin host stopped"),
        }
    };

    shared.width.store(initial.width, Ordering::Relaxed);
    shared.height.store(initial.height, Ordering::Relaxed);
    shared.reached(Stage::Loaded);

    // ---- the window
    let xdg_shell = XdgShell::bind(&globals, &qh).expect("xdg shell not available");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm not available");
    let scale_manager: Option<WpFractionalScaleManagerV1> = globals.bind(&qh, 1..=1, Own).ok();

    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(host::trust::guard::title(&initial.title));
    window.set_app_id("mps");
    window.set_min_size(Some(initial.min.unwrap_or((160, 90))));
    // (set before the first commit, so the window opens in that state where the
    // compositor allows it)
    if initial.maximized {
        window.set_maximized();
    }
    if initial.fullscreen {
        window.set_fullscreen(None);
    }
    window.commit();
    desktop::dialog::name_window(&globals, &qh, window.wl_surface());

    let fractional = viewporter.is_some() && scale_manager.is_some();
    if let (true, Some(m)) = (fractional, &scale_manager) {
        m.get_fractional_scale(window.wl_surface(), &qh, ScaleOf);
    }
    let mut app = App {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        shm,
        compositor,
        window: window.clone(),
        mpv,
        clock_id: 1,
        av: AvSync::default(),
        fractional,
        keyboard: None,
        pointer: None,
        mods: Modifiers::default(),
        configured: false,
        shared: shared.clone(),
        to_host: to_host.clone(),
        state: WinState {
            width: initial.width,
            height: initial.height,
            scale: 1.0,
            normal_width: initial.width,
            normal_height: initial.height,
            ..Default::default()
        },
        cursor_visible: true,
        cursor_shape: CursorIcon::Default,
        clipboard: window::clipboard::Clipboard::new(&globals, &qh),
        composing: window::input::ime::Composing::new(&globals, &qh),
        awake: window::awake::Awake::new(&globals, &qh),
        on_top: Default::default(),
        menu_bar: menu_bar::MenuBar::new(&globals, &qh),
        window_bar: menu_bar::in_window::WindowBar::new(&to_host, &to_self, &conn, (window.wl_surface().clone(), window.xdg_surface().clone())),
        area: None,
        min_size: initial.min.unwrap_or((160, 90)),
        has_keys: true,
        swallowed: None,
        to_self,
        activation: desktop::opening::bind(&globals, &qh),
        drops: Default::default(),
        pointer_inside: false,
        placed_as: (0, 0, 0),
        settling: None,
        awaited: None,
        next_size: None,
        outputs: Vec::new(),
        floating_size: initial.floating,
        left_sizes: Vec::new(),
        to_middle: None,
        close_requested: false,
    };

    app.window_bar.allow(menu_in_window, None);
    if initial.on_top {
        app.on_top.want(true, &app.to_self);
    }
    // the compositor says how big the window is before anything may be drawn
    while !app.configured {
        event_queue.blocking_dispatch(&mut app).unwrap();
    }

    shared.reached(Stage::Configured);

    // (the render context has to exist before a file is loaded: render.h)
    if video::wait_ready() {
        // force-window comes back once the first file has loaded: mpv's idle picture
        // (960x540) would otherwise show for a moment before it (see mpv_events)
        let restore = if force_window == "no" { "yes".to_string() } else { force_window.clone() };
        if files.is_empty() {
            mpv.set_property("force-window", &restore);
        } else {
            *FORCE_WINDOW.lock().unwrap() = Some(restore);
        }
        for (i, f) in files.iter().enumerate() {
            let r = mpv.command(&["loadfile", f, if i == 0 { "replace" } else { "append-play" }]);
            if r < 0 {
                eprintln!("[mps] loadfile {f}: {}", mpv::err(r));
            }
        }
    } else {
        mpv.command_async(&["quit"]);
    }
    app.state.shown = true;
    app.send_state();
    let _ = to_host.send(Msg::Ready);
    if let Some(script) = std::env::var_os("MPS_TEST_INPUT") {
        let (to_host, shared) = (to_host.clone(), shared.clone());
        std::thread::spawn(move || test_input(&script.to_string_lossy(), &shared, to_host));
    }

    // ---- the window's event loop: Wayland events, and what plugins ask of the window
    let mut quit_ready = false;
    let mut player_quit_sent = false;
    let mut buf = [0u8; 64];
    loop {
        let dispatched = {
            let _held = shared.commits.lock().unwrap();
            event_queue.dispatch_pending(&mut app)
        };
        if let Err(e) = dispatched {
            eprintln!("[mps] Wayland: {e}");
            break;
        }
        let _ = event_queue.flush();
        if let Some(guard) = event_queue.prepare_read() {
            use std::os::fd::AsRawFd;
            let mut fds = [
                libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: wake[0], events: libc::POLLIN, revents: 0 },
            ];
            let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if n > 0 && fds[0].revents & libc::POLLIN != 0 {
                if let Err(e) = guard.read() {
                    if !matches!(&e, wayland_client::backend::WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock) {
                        eprintln!("[mps] Wayland: {e}");
                        break;
                    }
                }
            } else {
                drop(guard);
                if fds[0].revents & (libc::POLLERR | libc::POLLHUP) != 0 {
                    eprintln!("[mps] the Wayland connection closed");
                    break;
                }
            }
            while unsafe { libc::read(wake[0], buf.as_mut_ptr() as *mut _, buf.len()) } > 0 {}
        }
        while let Ok(cmd) = main_rx.try_recv() {
            match cmd {
                Cmd::QuitReady => quit_ready = true,
                c => {
                    let _held = shared.commits.lock().unwrap();
                    app.apply(c, &conn, &qh)
                }
            }
        }
        let _ = event_queue.flush();
        if quit_ready && !player_quit_sent {
            player_quit_sent = true;
            mpv.command_async(&["quit"]);
        }
        if quit_ready && shared.player_gone.load(Ordering::Relaxed) {
            break;
        }
    }

    // ---- shutdown. Plugins have had their "quit" (unless the window vanished); the
    // player is asked to quit, the video thread serves it until it has, then frees the
    // render context, which has to go before the player (render.h).
    if !player_quit_sent {
        mpv.command_async(&["quit"]);
    }
    let _ = event_thread.join();
    subs::quit();
    let _ = subs_thread.join();
    video::wake();
    render::invalidate();
    let _ = video_thread.join();
    let _ = ui_thread.join();
    let _ = to_host.send(Msg::Exit);
    let _ = host_thread.join();
    unsafe { mpv::mpv_terminate_destroy(handle) };
}

/// force-window's value, to be set again after the first file has loaded (or failed to)
static FORCE_WINDOW: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// (lets the player's event thread mark the player gone for the drawing threads)
static PLAYER_GONE: std::sync::OnceLock<Arc<Shared>> = std::sync::OnceLock::new();

#[allow(dead_code)]
fn _unused(_: Receiver<Msg>) {}
