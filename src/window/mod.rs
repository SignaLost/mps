//! The Wayland window and what comes in through it: the clipboard, dropped files, keeping the screen on,
//! keeping the window above others, keys and the pointer.

pub mod awake;
pub mod clipboard;
pub mod drops;
pub mod input;
pub mod on_top;
pub mod presentation;

use crate::host::{self, Cmd, Msg, WinState};
use crate::video::sync::AvSync;
use crate::{menu_bar, mpv, render, video, Own, Shared};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::csd_frame::WindowState;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::Modifiers;
use smithay_client_toolkit::seat::pointer::{CursorIcon, ThemedPointer};
use smithay_client_toolkit::seat::SeatState;
use smithay_client_toolkit::shell::xdg::window::{Window, WindowConfigure, WindowHandler};
use smithay_client_toolkit::shell::xdg::XdgSurface as _;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;
use wayland_client::protocol::{wl_callback, wl_keyboard, wl_output, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1;
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;

/// how long a size the window just had can still come back from the compositor
pub(crate) const STALE_SIZE: Duration = Duration::from_millis(500);

/// marks the fractional-scale object of the window
pub(crate) struct ScaleOf;

/// a frame callback, with the count of size changes (`Shared::placed`) its picture was committed after
pub(crate) struct Picture {
    pub(crate) placed: u64,
}

pub(crate) struct App {
    pub(crate) registry_state: RegistryState,
    pub(crate) seat_state: SeatState,
    pub(crate) output_state: OutputState,
    pub(crate) shm: Shm,
    pub(crate) compositor: CompositorState,
    pub(crate) window: Window,
    pub(crate) mpv: mpv::Handle,
    /// the clock presentation times are in (wp_presentation.clock_id; CLOCK_MONOTONIC until told)
    pub(crate) clock_id: u32,
    pub(crate) av: AvSync,
    pub(crate) fractional: bool,
    pub(crate) keyboard: Option<wl_keyboard::WlKeyboard>,
    pub(crate) pointer: Option<ThemedPointer>,
    pub(crate) mods: Modifiers,
    pub(crate) configured: bool,
    pub(crate) shared: Arc<Shared>,
    pub(crate) to_host: Sender<Msg>,
    /// the window as last told to plugins
    pub(crate) state: WinState,
    pub(crate) cursor_visible: bool,
    pub(crate) cursor_shape: CursorIcon,
    pub(crate) clipboard: crate::window::clipboard::Clipboard,
    pub(crate) composing: crate::window::input::ime::Composing,
    pub(crate) awake: crate::window::awake::Awake,
    pub(crate) on_top: crate::window::on_top::OnTop,
    pub(crate) menu_bar: menu_bar::MenuBar,
    /// the same menu in the window, where the desktop doesn't show it
    pub(crate) window_bar: menu_bar::in_window::WindowBar,
    /// the free area for the window, the bar included
    pub(crate) area: Option<(u32, u32)>,
    pub(crate) min_size: (u32, u32),
    /// the keyboard is the window's, not an open menu's
    pub(crate) has_keys: bool,
    /// this button's press closed a menu
    pub(crate) swallowed: Option<u32>,
    /// the window's own inbox
    pub(crate) to_self: host::Out,
    /// for handing the focus to another app
    pub(crate) activation: Option<smithay_client_toolkit::activation::ActivationState>,
    pub(crate) drops: crate::window::drops::Drops,
    pub(crate) pointer_inside: bool,
    /// the screens the window is on, the one it entered last at the end: that's its screen
    pub(crate) outputs: Vec<wl_output::WlOutput>,
    /// the size a plugin wants the window to have whenever it floats
    pub(crate) floating_size: Option<(u32, u32)>,
    /// sizes a plugin just changed the window from, and when (see configure)
    pub(crate) left_sizes: Vec<((u32, u32), std::time::Instant)>,
    /// The size the window takes once it has shown itself as large as the screen's free area
    /// (see `configure`)
    pub(crate) to_middle: Option<(u32, u32)>,
    pub(crate) close_requested: bool,
    /// the size and the menu bar's height the window was last given
    pub(crate) placed_as: (u32, u32, u32),
    /// The count (`Shared::placed`) of a change the window made by itself, until the compositor has it:
    /// its frame callback comes after it has (wayland/surface.cpp: callbacks become current with
    /// the rest of a commit, `frameRendered` sends those), and so does any pointer event after that
    pub(crate) settling: Option<u64>,
    /// While the user drags the window's edge, KWin sends a size for every move of the mouse, up to 1000 a second. Only
    /// one is taken in per picture: the count (`Shared::placed`) of the last one, until its picture is shown, and the
    /// newest since. (Each used to be laid out and drawn, and most pictures were out of date before they were done)
    pub(crate) awaited: Option<u64>,
    pub(crate) next_size: Option<(u32, u32)>,
}

impl App {
    /// tells plugins how the window is now
    pub(crate) fn send_state(&mut self) {
        let _ = self.to_host.send(Msg::Window(self.state.clone()));
    }

    pub(crate) fn set_size(&mut self, w: u32, h: u32) {
        // KWin moves a window that resizes itself (round its middle, or to the place a configure
        // gives) but sends no new pointer position until the pointer moves (KWin 6.8.4, measured):
        // the host forgets where it is (`Msg::PointerLost`). Not while the user drags the edge.
        let placed = (w, h, self.bar_height());
        if placed != self.placed_as {
            self.placed_as = placed;
            let count = self.shared.placed.fetch_add(1, Ordering::Relaxed) + 1;
            if self.state.resizing {
                self.awaited = Some(count);
            } else {
                self.settling = Some(count);
                let _ = self.to_host.send(Msg::PointerLost);
            }
        }
        self.shared.width.store(w, Ordering::Relaxed);
        self.shared.height.store(h, Ordering::Relaxed);
        // The window's bounds are stated outright. Left unset, they are "the full bounds
        // of the surface, including any subsurfaces" (xdg-shell), and the menu bar, if it's
        // in the window, is a subsurface above it.
        let bar = self.bar_height();
        self.window.xdg_surface().set_window_geometry(0, -(bar as i32), w as i32, (h + bar) as i32);
        self.window_bar.bar.fit(w, bar > 0);
        self.window_bar.width(w);
        self.state.width = w;
        self.state.height = h;
        if self.floating() {
            self.state.normal_width = w;
            self.state.normal_height = h;
        }
        // (the acknowledgement and the bounds apply with the next commit: see Shared::commits)
        video::redraw();
        render::invalidate();
    }

    /// how much of the window is the menu bar's
    pub(crate) fn bar_height(&self) -> u32 {
        if self.state.fullscreen { 0 } else { self.window_bar.height }
    }

    /// The free area and the smallest size, with the menu bar counted in: plugins' sizes are without
    pub(crate) fn count_bar(&mut self) {
        let bar = self.bar_height();
        self.state.bounds = self.area.map(|(w, h)| (w, h.saturating_sub(bar).max(1)));
        self.window.set_min_size(Some((self.min_size.0, self.min_size.1 + bar)));
    }

    /// the menu bar came into the window, went, or has another height
    pub(crate) fn bar_changed(&mut self, height: u32) {
        let before = self.bar_height();
        self.window_bar.height = height;
        self.count_bar();
        if self.configured {
            // (a floating window keeps the video's size; any other keeps its own)
            let (w, mut h) = (self.state.width, self.state.height);
            if !self.floating() || self.to_middle.is_some() {
                h = (h + before).saturating_sub(self.bar_height()).max(1);
            }
            self.set_size(w, h);
            self.send_state();
        }
        self.show_if_ready();
    }

    /// the first picture waits for a menu bar that's on its way, as that changes the window's size
    pub(crate) fn show_if_ready(&mut self) {
        if self.window_bar.show_after && !self.window_bar.coming() {
            self.window_bar.show_after = false;
            self.shared.may_show.store(true, Ordering::Relaxed);
            render::invalidate();
        }
    }

    /// remembers the size the window has, before a plugin changes it
    pub(crate) fn leave_size(&mut self) {
        self.left_sizes.retain(|l| l.1.elapsed() < STALE_SIZE);
        self.left_sizes.push(((self.state.width, self.state.height), std::time::Instant::now()));
    }

    pub(crate) fn update_screen(&mut self) {
        // (on none for a moment, between two screens or while they're off: what's known stays until it enters one)
        let Some(output) = self.outputs.last() else { return };
        let info = self.output_state.info(output);
        let size = info.as_ref().and_then(|i| i.logical_size);
        let screen = size.filter(|s| s.0 > 0 && s.1 > 0).map(|s| (s.0 as u32, s.1 as u32));
        // (in mHz; 0 where the screen has none, as a virtual one may)
        let refresh = info.and_then(|i| i.modes.iter().find(|m| m.current).map(|m| m.refresh_rate)).filter(|r| *r > 0).map(|r| r as f64 / 1000.0);
        if screen != self.state.screen || refresh != self.state.screen_refresh {
            self.state.screen = screen;
            self.state.screen_refresh = refresh;
            if self.state.shown {
                self.send_state();
            }
        }
    }

    pub(crate) fn floating(&self) -> bool {
        !(self.state.maximized || self.state.fullscreen || self.state.tiled)
    }

    pub(crate) fn set_scale(&mut self, scale120: u32) {
        if self.shared.scale120.swap(scale120, Ordering::Relaxed) != scale120 {
            self.state.scale = scale120 as f64 / 120.0;
            video::redraw();
            render::invalidate();
            if self.configured {
                self.send_state();
            }
        }
    }

    pub(crate) fn apply_cursor(&self, conn: &Connection) {
        if let Some(p) = &self.pointer {
            let _ = if self.cursor_visible { p.set_cursor(conn, self.cursor_shape) } else { p.hide_cursor() };
        }
    }

    /// what a plugin asked of the window
    pub(crate) fn apply(&mut self, c: Cmd, conn: &Connection, qh: &QueueHandle<Self>) {
        match c {
            Cmd::Resize(w, h) => {
                // (only a free-floating window can choose its size; otherwise the
                // compositor decides, and the request is ignored)
                if self.to_middle.is_some() {
                    self.to_middle = Some((w, h));
                } else if self.floating() {
                    self.leave_size();
                    self.set_size(w, h);
                    self.send_state();
                }
            }
            Cmd::Maximized(true) => self.window.set_maximized(),
            Cmd::Maximized(false) => self.window.unset_maximized(),
            Cmd::Fullscreen(true) => self.window.set_fullscreen(None),
            Cmd::Fullscreen(false) => self.window.unset_fullscreen(),
            Cmd::OnTop(on) => self.on_top.want(on, &self.to_self),
            Cmd::OnTopNow(now) => {
                if now.is_none() {
                    self.on_top.fail();
                }
                let on = now.unwrap_or(false);
                if on != self.state.on_top {
                    self.state.on_top = on;
                    if self.state.shown {
                        self.send_state();
                    }
                }
            }
            Cmd::Minimize => self.window.set_minimized(),
            Cmd::FloatingSize(f) => {
                self.floating_size = f;
                if let (Some(to), Some(f)) = (&mut self.to_middle, f) {
                    *to = f;
                } else if let (Some((w, h)), true) = (f, self.floating() && self.configured && !self.state.resizing) {
                    self.leave_size();
                    self.set_size(w, h);
                    self.send_state();
                }
            }
            Cmd::Title(t) => self.window.set_title(host::trust::guard::title(&t)),
            Cmd::MinSize(m) => {
                self.min_size = m.unwrap_or((160, 90));
                self.count_bar();
                video::redraw();
                render::invalidate();
            }
            Cmd::Cursor(visible) => {
                self.cursor_visible = visible;
                if self.pointer_inside {
                    self.apply_cursor(conn);
                }
            }
            Cmd::CursorShape(shape) => {
                self.cursor_shape = shape;
                if self.pointer_inside {
                    self.apply_cursor(conn);
                }
            }
            Cmd::Copy { text, selection } => self.clipboard.copy(qh, text, selection),
            Cmd::Paste { elem, selection } => self.clipboard.paste(self.to_host.clone(), elem, selection),
            Cmd::ReadClipboard { id } => self.clipboard.read(self.to_host.clone(), id),
            Cmd::TextInput(t) => self.composing.set(t),
            Cmd::TakesDrop(takes) => self.takes_drop(takes),
            Cmd::KeepAwake(on) => self.awake.set(on, self.window.wl_surface(), qh),
            Cmd::Open(o) => self.open(o, qh),
            Cmd::Menu(on) => {
                self.window_bar.menu(on.is_some(), self.state.screen);
                self.menu_bar.set(on, &self.to_host, &self.to_self, self.window.wl_surface(), qh);
                self.show_if_ready();
            }
            Cmd::GlobalMenu(shown) => {
                self.menu_bar.desktop(shown, self.window.wl_surface(), qh);
                self.window_bar.global(shown, self.state.screen);
                self.show_if_ready();
            }
            Cmd::MenuInWindow(on) => {
                self.window_bar.allow(on, self.state.screen);
                self.show_if_ready();
            }
            Cmd::BarHeight(h) => self.bar_changed(h),
            Cmd::BarFailed => {
                self.window_bar.failed();
                self.show_if_ready();
            }
            Cmd::MenuAt(address) => self.menu_bar.at(address, self.window.wl_surface(), qh),
            Cmd::Show => {
                self.window_bar.show_after = true;
                self.show_if_ready();
            }
            Cmd::Initial(_) | Cmd::QuitReady => {}
        }
    }
}

impl CompositorHandler for App {
    /// whole-number scale (used when the compositor doesn't tell a fractional one)
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, new_factor: i32) {
        if !self.fractional && surface == self.window.wl_surface() {
            self.set_scale(new_factor.max(1) as u32 * 120);
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    // (the window's own frame callbacks are `Picture`s)
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    /// the screen the window is on (the last one it entered, of those it's still on)
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, output: &wl_output::WlOutput) {
        if surface == self.window.wl_surface() {
            self.outputs.retain(|o| o != output);
            self.outputs.push(output.clone());
            self.update_screen();
            self.on_top.mapped(&self.to_self);
        }
    }
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, output: &wl_output::WlOutput) {
        if surface == self.window.wl_surface() {
            self.outputs.retain(|o| o != output);
            self.update_screen();
        }
    }
}

/// the compositor's preferred scale for the window, in 120ths (fractional-scale-v1)
impl Dispatch2<wp_fractional_scale_v1::WpFractionalScaleV1, App> for ScaleOf {
    fn event(&self, app: &mut App, _: &wp_fractional_scale_v1::WpFractionalScaleV1, event: wp_fractional_scale_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            app.set_scale(scale.max(1));
        }
    }
}

/// the window's picture is shown
impl Dispatch2<wl_callback::WlCallback, App> for Picture {
    fn event(&self, app: &mut App, _: &wl_callback::WlCallback, event: wl_callback::Event, _: &Connection, _: &QueueHandle<App>) {
        let wl_callback::Event::Done { .. } = event else { return };
        if app.awaited.is_some_and(|s| self.placed >= s) {
            app.awaited = None;
            if let Some((w, h)) = app.next_size.take() {
                app.set_size(w, h);
                app.send_state();
            }
        }
        if app.settling.is_some_and(|s| self.placed >= s) {
            app.settling = None;
            let _ = app.to_host.send(Msg::PointerSettled);
        }
        render::frame_done();
        let now = (app.state.width as u64) << 32 | app.state.height as u64;
        if app.to_middle.is_some() && app.shared.committed.load(Ordering::Relaxed) == now {
            let (w, h) = app.to_middle.take().unwrap();
            app.leave_size();
            app.set_size(w, h);
            app.send_state();
        }
    }
}

// (these objects send no events)
impl Dispatch2<WpViewporter, App> for Own {
    fn event(&self, _: &mut App, _: &WpViewporter, _: <WpViewporter as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}

impl Dispatch2<WpViewport, App> for Own {
    fn event(&self, _: &mut App, _: &WpViewport, _: <WpViewport as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}

impl Dispatch2<WpFractionalScaleManagerV1, App> for Own {
    fn event(&self, _: &mut App, _: &WpFractionalScaleManagerV1, _: <WpFractionalScaleManagerV1 as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        if self.outputs.last() == Some(&output) {
            self.update_screen();
        }
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.outputs.retain(|o| *o != output);
        self.update_screen();
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl WindowHandler for App {
    /// the close button: plugins get "close" and "quit", then the player quits
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        if !self.close_requested {
            self.close_requested = true;
            let _ = self.to_host.send(Msg::CloseRequested);
        }
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, configure: WindowConfigure, _serial: u32) {
        let st = configure.state;
        let was_floating = self.floating();
        let was_resizing = self.state.resizing;
        self.state.maximized = st.contains(WindowState::MAXIMIZED);
        self.state.fullscreen = st.contains(WindowState::FULLSCREEN);
        self.state.resizing = st.contains(WindowState::RESIZING);
        self.state.focused = st.contains(WindowState::ACTIVATED);
        self.state.suspended = st.contains(WindowState::SUSPENDED);
        self.state.tiled = st.intersects(WindowState::TILED_LEFT | WindowState::TILED_RIGHT | WindowState::TILED_TOP | WindowState::TILED_BOTTOM);
        self.area = configure.suggested_bounds.filter(|b| b.0 > 0 && b.1 > 0);
        self.count_bar();
        let bar = self.bar_height();
        // A size of 0 (None) means the window chooses: it keeps its own, or, coming back
        // from maximized, fullscreen or tiled, the size it had before.
        let (keep_w, keep_h) = if self.floating() && !was_floating {
            (self.state.normal_width, self.state.normal_height)
        } else {
            (self.state.width, self.state.height)
        };
        let mut w = configure.new_size.0.map_or(keep_w, |v| v.get());
        let mut h = configure.new_size.1.map_or(keep_h, |v| v.get().saturating_sub(bar).max(1));
        // Becoming a floating window (at the start, or back from maximized, fullscreen or
        // tiled), it takes the size a plugin set for that, if any: the compositor's size
        // is only a suggestion for a floating window. While the user resizes it, theirs.
        if self.floating() && (!was_floating || !self.configured) && !self.state.resizing {
            if let Some((fw, fh)) = self.floating_size {
                (w, h) = (fw, fh);
            }
        }
        // A size the window had until a moment ago, before a plugin changed it: the
        // compositor sent it (with the window becoming active, say) before it knew. Taking
        // it would undo the change.
        let stale = self.left_sizes.iter().any(|l| l.0 == (w, h) && l.1.elapsed() < STALE_SIZE);
        if stale && was_floating && self.floating() && !self.state.resizing {
            (w, h) = (self.state.width, self.state.height);
        }
        // Back from maximized or fullscreen without a size: the compositor has no place to put
        // it back to, as it opened that way. KWin then puts it at the top left. But it keeps a
        // window's middle when the window resizes itself, so it's as large as the free area
        // for one more picture, and takes its size after that.
        if !self.floating() {
            self.to_middle = None;
        } else if !was_floating && self.configured && configure.new_size == (None, None) {
            if let Some(area) = self.state.bounds.filter(|b| b.0 > w || b.1 > h) {
                self.to_middle = Some((w, h));
                (w, h) = area;
            }
        } else if self.to_middle.is_some() {
            (w, h) = (self.state.width, self.state.height);
        }
        self.next_size = None;
        if was_resizing && self.state.resizing && self.awaited.is_some() {
            self.next_size = Some((w, h));
            return;
        }
        self.awaited = None;
        self.set_size(w, h);
        self.configured = true;
        if self.state.shown && self.to_middle.is_none() {
            self.send_state();
        }
    }
}

delegate_registry!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_dispatch2!(App);
