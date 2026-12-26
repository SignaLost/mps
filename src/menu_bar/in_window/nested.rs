//! A Wayland compositor for one program: the helper that draws the menu bar with Qt or GTK
//! (helper.rs). Its window becomes a sub-surface above the video, its menus become popups of mps's
//! window. Nearly everything is passed on as it is, serials included, so the real compositor
//! treats them like any program's.
//!
//! What's asked of the real compositor here is asked on mps's own connection, where one mistake
//! closes the player. So what belongs to a surface is taken down in one place (`Nested::drop_surface`),
//! in the order the protocol wants, whatever the helper does, or if it dies.

use super::{Bar, Strip, HEIGHT_MAX};
use crate::host::trust::permission::INPUT_BLOCKED;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use wayland_client::globals::{GlobalList, GlobalListContents};
use wayland_client::protocol as c;
use wayland_client::{Connection, Dispatch as Hear, Proxy, QueueHandle};
use wayland_protocols::ext::background_effect::v1::{client as cb, server as sb};
use wayland_protocols::wp::fractional_scale::v1::{client as cf, server as sf};
use wayland_protocols::wp::viewporter::{client as cv, server as sv};
use wayland_protocols::xdg::shell::{client as cx, server as sx};
use wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use wayland_server::protocol as s;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

/// a surface of the helper's, and what stands for it on the real side
pub struct Surface {
    real: c::wl_surface::WlSurface,
    viewport: cv::wp_viewport::WpViewport,
    own: Mutex<Own>,
}

#[derive(Default)]
struct Own {
    /// it's the bar itself; its pictures are copied (see `Bar`)
    bar: bool,
    xdg: Option<cx::xdg_surface::XdgSurface>,
    popup: Option<(cx::xdg_popup::XdgPopup, sx::xdg_popup::XdgPopup)>,
    /// what's blurred behind it
    blur: Option<cb::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1>,
    /// it has shown a picture since it became a menu
    drawn: bool,
    /// taken down: nothing may be asked for it any more
    gone: bool,
    // ---- the bar's, until its commit
    attached: Option<Option<s::wl_buffer::WlBuffer>>,
    scale: i32,
    size: Option<(i32, i32)>,
    height: Option<i32>,
}

pub struct Buffer {
    fd: Arc<OwnedFd>,
    real: c::wl_buffer::WlBuffer,
    offset: i32,
    width: i32,
    height: i32,
    stride: i32,
    format: c::wl_shm::Format,
}

pub struct Nested {
    pub qh: QueueHandle<Nested>,
    pub bar: Arc<Bar>,
    compositor: c::wl_compositor::WlCompositor,
    subcompositor: c::wl_subcompositor::WlSubcompositor,
    shm: c::wl_shm::WlShm,
    wm: cx::xdg_wm_base::XdgWmBase,
    viewporter: cv::wp_viewporter::WpViewporter,
    scales: Option<cf::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    blur: Option<cb::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1>,
    seat: c::wl_seat::WlSeat,
    pointer: Option<c::wl_pointer::WlPointer>,
    keyboard: Option<c::wl_keyboard::WlKeyboard>,
    /// mps's window
    window: (c::wl_surface::WlSurface, cx::xdg_surface::XdgSurface),
    pub screen: (i32, i32),
    pub scale120: u32,

    surfaces: Vec<(s::wl_surface::WlSurface, Arc<Surface>)>,
    /// the open menus, the topmost last
    popups: Vec<Arc<Surface>>,
    toplevel: Option<(sx::xdg_surface::XdgSurface, sx::xdg_toplevel::XdgToplevel)>,
    pointers: Vec<s::wl_pointer::WlPointer>,
    keyboards: Vec<s::wl_keyboard::WlKeyboard>,
    seats: Vec<s::wl_seat::WlSeat>,
    blurs: Vec<sb::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1>,
    can_blur: u32,
    keymap: Option<(u32, OwnedFd, u32)>,
    repeat: Option<(i32, i32)>,
    under_pointer: Option<s::wl_surface::WlSurface>,
    has_keys: Option<s::wl_surface::WlSurface>,
    /// it's a menu that has them, not just mps's window (which counts as the bar, see the keyboard's `Enter`)
    in_menu: bool,
    width: u32,
    /// the bar's, once the helper has said it (a size without one counts for nothing in Qt)
    height: i32,
    serial: u32,
    /// the helper is gone
    pub left: Arc<AtomicBool>,
}

/// the helper's connection
pub struct Helper(pub Arc<AtomicBool>);
impl ClientData for Helper {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Nested {
    /// None: the real compositor lacks something this needs
    pub fn new(globals: &GlobalList, qh: &QueueHandle<Nested>, window: (c::wl_surface::WlSurface, cx::xdg_surface::XdgSurface), bar: Arc<Bar>, dh: &DisplayHandle) -> Option<Nested> {
        let n = Nested {
            qh: qh.clone(),
            bar,
            compositor: globals.bind(qh, 4..=6, ()).ok()?,
            subcompositor: globals.bind(qh, 1..=1, ()).ok()?,
            shm: globals.bind(qh, 1..=1, ()).ok()?,
            wm: globals.bind(qh, 1..=6, ()).ok()?,
            viewporter: globals.bind(qh, 1..=1, ()).ok()?,
            scales: globals.bind(qh, 1..=1, ()).ok(),
            blur: globals.bind(qh, 1..=1, ()).ok(),
            // (from 10 on KWin repeats held keys itself; below, the helper does)
            seat: globals.bind(qh, 5..=8, ()).ok()?,
            pointer: None,
            keyboard: None,
            window,
            screen: (1920, 1080),
            scale120: 120,
            surfaces: vec![],
            popups: vec![],
            toplevel: None,
            pointers: vec![],
            keyboards: vec![],
            seats: vec![],
            blurs: vec![],
            can_blur: 0,
            keymap: None,
            repeat: None,
            under_pointer: None,
            has_keys: None,
            in_menu: false,
            width: 0,
            height: 0,
            serial: 1,
            left: Default::default(),
        };
        // (the versions the real side has: what's asked of them is passed on)
        dh.create_global::<Nested, s::wl_compositor::WlCompositor, ()>(n.compositor.version(), ());
        dh.create_global::<Nested, s::wl_subcompositor::WlSubcompositor, ()>(1, ());
        dh.create_global::<Nested, s::wl_shm::WlShm, ()>(1, ());
        dh.create_global::<Nested, s::wl_seat::WlSeat, ()>(n.seat.version(), ());
        dh.create_global::<Nested, s::wl_output::WlOutput, ()>(4, ());
        dh.create_global::<Nested, s::wl_data_device_manager::WlDataDeviceManager, ()>(3, ());
        dh.create_global::<Nested, sx::xdg_wm_base::XdgWmBase, ()>(n.wm.version(), ());
        dh.create_global::<Nested, sv::wp_viewporter::WpViewporter, ()>(1, ());
        if n.scales.is_some() {
            dh.create_global::<Nested, sf::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, ()>(1, ());
        }
        if n.blur.is_some() {
            dh.create_global::<Nested, sb::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1, ()>(1, ());
        }
        Some(n)
    }

    /// the window is this wide now
    pub fn set_width(&mut self, width: u32) {
        if width != self.width && width > 0 {
            self.width = width;
            self.configure();
        }
    }

    fn configure(&mut self) {
        if let Some((xdg, top)) = self.toplevel.as_ref().filter(|_| self.width > 0) {
            let states = (sx::xdg_toplevel::State::Activated as u32).to_ne_bytes().to_vec();
            top.configure(self.width as i32, self.height, states);
            self.serial += 1;
            xdg.configure(self.serial);
        }
    }

    /// closes the menus, as a click beside them does
    pub fn dismiss(&mut self) {
        for p in self.popups.iter().rev() {
            if let Some((_, nested)) = &p.own.lock().unwrap().popup {
                nested.popup_done();
            }
        }
    }

    /// the helper is gone: so is all it had
    pub fn clear(&mut self) {
        while let Some(p) = self.popups.last().cloned() {
            self.drop_surface(&p);
        }
        for (_, surface) in std::mem::take(&mut self.surfaces) {
            self.drop_surface(&surface);
        }
        self.toplevel = None;
        self.height = 0;
        self.pointers.clear();
        self.keyboards.clear();
        self.seats.clear();
        self.blurs.clear();
        (self.under_pointer, self.has_keys) = (None, None);
        // (a new one for the next helper: the end of this one's connection may be heard of later)
        self.left = Default::default();
    }

    fn of(&self, real: &c::wl_surface::WlSurface) -> Option<s::wl_surface::WlSurface> {
        self.surfaces.iter().find(|(_, o)| o.real == *real).map(|(n, _)| n.clone())
    }

    /// takes down a menu, and those opened from it first: the real compositor insists on that order
    fn drop_popup(&mut self, p: &Arc<Surface>) {
        let Some(at) = self.popups.iter().position(|o| Arc::ptr_eq(o, p)) else { return };
        while self.popups.len() > at {
            let above = self.popups.pop().unwrap();
            let mut own = above.own.lock().unwrap();
            if let Some((real, _)) = own.popup.take() {
                real.destroy();
            }
            if let Some(x) = own.xdg.take() {
                x.destroy();
            }
            // (without its role nothing may be shown with it: an empty surface, until it's gone)
            above.real.attach(None, 0, 0);
            above.real.commit();
            (own.drawn, own.attached) = (false, None);
        }
        self.bar.open.store(!self.popups.is_empty(), Ordering::SeqCst);
    }

    fn drop_surface(&mut self, surface: &Arc<Surface>) {
        self.drop_popup(surface);
        let mut own = surface.own.lock().unwrap();
        if std::mem::replace(&mut own.gone, true) {
            return;
        }
        if own.bar {
            self.bar.take_down();
        }
        if let Some(b) = own.blur.take() {
            b.destroy();
        }
        surface.viewport.destroy();
        surface.real.destroy();
    }

    /// the bar has a new picture: a copy of it goes into the window
    fn commit_bar(&mut self, surface: &Surface) {
        let taken = {
            let mut own = surface.own.lock().unwrap();
            own.attached.take().map(|a| (a, own.scale.max(1), own.size, own.height))
        };
        let Some((buffer, scale, size, height)) = taken else {
            self.bar.commit();                               // (it asked for a next frame)
            return;
        };
        let strip = buffer.and_then(|b| {
            let info = b.data::<Arc<Buffer>>()?;
            let strip = self.copy(info, scale, size, height);
            b.release();
            strip
        });
        self.bar.show(strip);
    }

    fn copy(&self, b: &Buffer, scale: i32, size: Option<(i32, i32)>, height: Option<i32>) -> Option<Strip> {
        let (w, h) = size.unwrap_or((b.width / scale, b.height / scale));
        let height = height.unwrap_or(h).min(h);
        if b.width < 1 || b.height < 1 || w < 1 || !(1..=HEIGHT_MAX).contains(&height) || b.stride < b.width * 4 {
            return None;
        }
        // The window may be wider for a moment than what the helper has drawn: its last column is
        // repeated to the right, and `Bar` shows as much as the window is wide
        const WIDE: usize = 8192;
        let (line, wide) = (b.width as usize * 4, WIDE.max(b.width as usize) * 4);
        let file = unsafe { std::fs::File::from_raw_fd(b.fd.try_clone().ok().map(std::os::fd::IntoRawFd::into_raw_fd)?) };
        let mut out = vec![0u8; wide * b.height as usize];
        for (y, row) in out.chunks_exact_mut(wide).enumerate() {
            file.read_exact_at(&mut row[..line], b.offset as u64 + y as u64 * b.stride as u64).ok()?;
            let last: [u8; 4] = row[line - 4..line].try_into().unwrap();
            row[line..].as_chunks_mut::<4>().0.iter_mut().for_each(|p| *p = last);
        }
        let fd = unsafe { libc::memfd_create(c"mps-menu-bar".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        file.write_all_at(&out, 0).ok()?;
        let pool = self.shm.create_pool(file.as_fd(), out.len() as i32, &self.qh, ());
        let free = Arc::new(AtomicBool::new(false));
        let buffer = pool.create_buffer(0, (wide / 4) as i32, b.height, wide as i32, b.format, &self.qh, Copied(free.clone()));
        pool.destroy();
        Some(Strip { buffer, free, width: (wide / 4) as f64, per_unit: b.width as f64 / w as f64, rows: height as f64 * b.height as f64 / h as f64, height: height as u32 })
    }
}

/// a copy of the bar's picture, and whether the compositor is done with it
pub struct Copied(Arc<AtomicBool>);

fn input_blocked() -> bool {
    INPUT_BLOCKED.load(Ordering::SeqCst)
}

// ---------------------------------------------------------------- what the helper asks

/// an object that's only made, or whose requests mean nothing here
macro_rules! ignored {
    ($($t:ty),* $(,)?) => {$(
        impl Dispatch<$t, ()> for Nested {
            fn request(_: &mut Self, _: &Client, _: &$t, _: <$t as Resource>::Request, _: &(), _: &DisplayHandle, _: &mut DataInit<'_, Self>) {}
        }
    )*};
}
ignored!(s::wl_callback::WlCallback, s::wl_output::WlOutput, s::wl_touch::WlTouch, s::wl_keyboard::WlKeyboard, s::wl_data_source::WlDataSource, s::wl_data_device::WlDataDevice, sx::xdg_toplevel::XdgToplevel, sf::wp_fractional_scale_v1::WpFractionalScaleV1, s::wl_subsurface::WlSubsurface);

macro_rules! global {
    ($($t:ty),* $(,)?) => {$(
        impl GlobalDispatch<$t, ()> for Nested {
            fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, r: New<$t>, _: &(), i: &mut DataInit<'_, Self>) {
                i.init(r, ());
            }
        }
    )*};
}
global!(s::wl_compositor::WlCompositor, s::wl_subcompositor::WlSubcompositor, s::wl_data_device_manager::WlDataDeviceManager, sx::xdg_wm_base::XdgWmBase, sv::wp_viewporter::WpViewporter, sf::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);

impl GlobalDispatch<s::wl_shm::WlShm, ()> for Nested {
    fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, r: New<s::wl_shm::WlShm>, _: &(), i: &mut DataInit<'_, Self>) {
        let shm = i.init(r, ());
        shm.format(s::wl_shm::Format::Argb8888);
        shm.format(s::wl_shm::Format::Xrgb8888);
    }
}

impl GlobalDispatch<s::wl_output::WlOutput, ()> for Nested {
    fn bind(st: &mut Self, _: &DisplayHandle, _: &Client, r: New<s::wl_output::WlOutput>, _: &(), i: &mut DataInit<'_, Self>) {
        use s::wl_output::{Mode, Subpixel, Transform};
        let o = i.init(r, ());
        o.geometry(0, 0, 0, 0, Subpixel::Unknown, "mps".into(), "window".into(), Transform::Normal);
        o.mode(Mode::Current | Mode::Preferred, st.screen.0, st.screen.1, 60_000);
        if o.version() >= 2 {
            o.scale(1);
        }
        if o.version() >= 4 {
            o.name("mps-1".into());
        }
        if o.version() >= 2 {
            o.done();
        }
    }
}

impl GlobalDispatch<s::wl_seat::WlSeat, ()> for Nested {
    fn bind(st: &mut Self, _: &DisplayHandle, _: &Client, r: New<s::wl_seat::WlSeat>, _: &(), i: &mut DataInit<'_, Self>) {
        let seat = i.init(r, ());
        seat.capabilities(st.abilities());
        if seat.version() >= 2 {
            seat.name("seat0".into());
        }
        st.seats.push(seat);
    }
}

impl Nested {
    fn abilities(&self) -> s::wl_seat::Capability {
        let mut a = s::wl_seat::Capability::empty();
        a.set(s::wl_seat::Capability::Pointer, self.pointer.is_some());
        a.set(s::wl_seat::Capability::Keyboard, self.keyboard.is_some());
        a
    }
}

impl Dispatch<s::wl_compositor::WlCompositor, ()> for Nested {
    fn request(st: &mut Self, _: &Client, _: &s::wl_compositor::WlCompositor, r: s::wl_compositor::Request, _: &(), _: &DisplayHandle, i: &mut DataInit<'_, Self>) {
        match r {
            s::wl_compositor::Request::CreateSurface { id } => {
                let real = st.compositor.create_surface(&st.qh, ());
                let viewport = st.viewporter.get_viewport(&real, &st.qh, ());
                let surface = Arc::new(Surface { real, viewport, own: Default::default() });
                let nested = i.init(id, surface.clone());
                st.surfaces.push((nested, surface));
            }
            s::wl_compositor::Request::CreateRegion { id } => {
                let real = st.compositor.create_region(&st.qh, ());
                i.init(id, real);
            }
            _ => {}
        }
    }
}

impl Dispatch<s::wl_region::WlRegion, c::wl_region::WlRegion> for Nested {
    fn request(_: &mut Self, _: &Client, _: &s::wl_region::WlRegion, r: s::wl_region::Request, real: &c::wl_region::WlRegion, _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        match r {
            s::wl_region::Request::Add { x, y, width, height } => real.add(x, y, width, height),
            s::wl_region::Request::Subtract { x, y, width, height } => real.subtract(x, y, width, height),
            _ => {}
        }
    }
    fn destroyed(_: &mut Self, _: ClientId, _: &s::wl_region::WlRegion, real: &c::wl_region::WlRegion) {
        real.destroy();
    }
}

impl Dispatch<s::wl_surface::WlSurface, Arc<Surface>> for Nested {
    fn request(st: &mut Self, _: &Client, _: &s::wl_surface::WlSurface, r: s::wl_surface::Request, o: &Arc<Surface>, _: &DisplayHandle, i: &mut DataInit<'_, Self>) {
        use s::wl_surface::Request as R;
        let (bar, gone) = {
            let own = o.own.lock().unwrap();
            (own.bar, own.gone)
        };
        if let R::Frame { callback } = r {
            let nested = i.init(callback, ());
            if !gone {
                o.real.frame(&st.qh, nested);
            }
            return;
        }
        if gone {
            return;
        }
        match r {
            R::Attach { buffer, x, y } if !bar => {
                let real = buffer.as_ref().and_then(|b| b.data::<Arc<Buffer>>()).map(|b| &b.real);
                // (what it has before it's the bar is kept too)
                o.real.attach(real, if o.real.version() < 5 { x } else { 0 }, if o.real.version() < 5 { y } else { 0 });
                o.own.lock().unwrap().attached = Some(buffer);
            }
            R::Attach { buffer, .. } => o.own.lock().unwrap().attached = Some(buffer),
            R::SetBufferScale { scale } => {
                o.own.lock().unwrap().scale = scale;
                if !bar {
                    o.real.set_buffer_scale(scale);
                }
            }
            R::Commit if bar => st.commit_bar(o),
            R::Commit => {
                let mut own = o.own.lock().unwrap();
                if let Some(b) = own.attached.take() {
                    own.drawn = b.is_some();
                }
                o.real.commit();
            }
            _ if bar => {}
            R::Damage { x, y, width, height } => o.real.damage(x, y, width, height),
            R::DamageBuffer { x, y, width, height } => o.real.damage_buffer(x, y, width, height),
            R::SetOpaqueRegion { region } => o.real.set_opaque_region(region.as_ref().and_then(|r| r.data::<c::wl_region::WlRegion>())),
            R::SetInputRegion { region } => o.real.set_input_region(region.as_ref().and_then(|r| r.data::<c::wl_region::WlRegion>())),
            R::Offset { x, y } if o.real.version() >= 5 => o.real.offset(x, y),
            _ => {}
        }
    }
    fn destroyed(st: &mut Self, _: ClientId, n: &s::wl_surface::WlSurface, o: &Arc<Surface>) {
        st.surfaces.retain(|(s, _)| s != n);
        for f in [&mut st.under_pointer, &mut st.has_keys] {
            if f.as_ref() == Some(n) {
                *f = None;
            }
        }
        st.drop_surface(o);
    }
}

impl Dispatch<s::wl_subcompositor::WlSubcompositor, ()> for Nested {
    // (GTK wants to have it, but puts nothing of a menu in one)
    fn request(_: &mut Self, _: &Client, _: &s::wl_subcompositor::WlSubcompositor, r: s::wl_subcompositor::Request, _: &(), _: &DisplayHandle, i: &mut DataInit<'_, Self>) {
        if let s::wl_subcompositor::Request::GetSubsurface { id, .. } = r {
            i.init(id, ());
        }
    }
}

impl Dispatch<s::wl_data_device_manager::WlDataDeviceManager, ()> for Nested {
    // (a menu bar has nothing to copy or drag)
    fn request(_: &mut Self, _: &Client, _: &s::wl_data_device_manager::WlDataDeviceManager, r: s::wl_data_device_manager::Request, _: &(), _: &DisplayHandle, i: &mut DataInit<'_, Self>) {
        match r {
            s::wl_data_device_manager::Request::CreateDataSource { id } => {
                i.init(id, ());
            }
            s::wl_data_device_manager::Request::GetDataDevice { id, .. } => {
                i.init(id, ());
            }
            _ => {}
        }
    }
}

// ---- pictures

pub struct Pool {
    fd: Arc<OwnedFd>,
    real: c::wl_shm_pool::WlShmPool,
}

impl Dispatch<s::wl_shm::WlShm, ()> for Nested {
    fn request(st: &mut Self, _: &Client, _: &s::wl_shm::WlShm, r: s::wl_shm::Request, _: &(), _: &DisplayHandle, i: &mut DataInit<'_, Self>) {
        if let s::wl_shm::Request::CreatePool { id, fd, size } = r {
            let real = st.shm.create_pool(fd.as_fd(), size, &st.qh, ());
            i.init(id, Pool { fd: Arc::new(fd), real });
        }
    }
}

impl Dispatch<s::wl_shm_pool::WlShmPool, Pool> for Nested {
    fn request(st: &mut Self, _: &Client, _: &s::wl_shm_pool::WlShmPool, r: s::wl_shm_pool::Request, p: &Pool, _: &DisplayHandle, i: &mut DataInit<'_, Self>) {
        match r {
            s::wl_shm_pool::Request::CreateBuffer { id, offset, width, height, stride, format } => {
                let format = c::wl_shm::Format::try_from(u32::from(format)).unwrap_or(c::wl_shm::Format::Argb8888);
                let nested = Arc::new(OnceLock::new());
                let real = p.real.create_buffer(offset, width, height, stride, format, &st.qh, Passed(nested.clone()));
                let b = i.init(id, Arc::new(Buffer { fd: p.fd.clone(), real, offset, width, height, stride, format }));
                let _ = nested.set(b);
            }
            s::wl_shm_pool::Request::Resize { size } => p.real.resize(size),
            _ => {}
        }
    }
    fn destroyed(_: &mut Self, _: ClientId, _: &s::wl_shm_pool::WlShmPool, p: &Pool) {
        p.real.destroy();
    }
}

impl Dispatch<s::wl_buffer::WlBuffer, Arc<Buffer>> for Nested {
    fn request(_: &mut Self, _: &Client, _: &s::wl_buffer::WlBuffer, _: s::wl_buffer::Request, _: &Arc<Buffer>, _: &DisplayHandle, _: &mut DataInit<'_, Self>) {}
    fn destroyed(_: &mut Self, _: ClientId, _: &s::wl_buffer::WlBuffer, b: &Arc<Buffer>) {
        b.real.destroy();
    }
}

impl Dispatch<sv::wp_viewporter::WpViewporter, ()> for Nested {
    fn request(_: &mut Self, _: &Client, _: &sv::wp_viewporter::WpViewporter, r: sv::wp_viewporter::Request, _: &(), _: &DisplayHandle, i: &mut DataInit<'_, Self>) {
        if let sv::wp_viewporter::Request::GetViewport { id, surface } = r {
            if let Some(o) = surface.data::<Arc<Surface>>() {
                i.init(id, o.clone());
            }
        }
    }
}

impl Dispatch<sv::wp_viewport::WpViewport, Arc<Surface>> for Nested {
    fn request(_: &mut Self, _: &Client, _: &sv::wp_viewport::WpViewport, r: sv::wp_viewport::Request, o: &Arc<Surface>, _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        let mut own = o.own.lock().unwrap();
        if own.gone {
            return;
        }
        match r {
            sv::wp_viewport::Request::SetDestination { width, height } => {
                own.size = (width > 0 && height > 0).then_some((width, height));
                if !own.bar {
                    o.viewport.set_destination(width, height);
                }
            }
            sv::wp_viewport::Request::SetSource { x, y, width, height } if !own.bar => o.viewport.set_source(x, y, width, height),
            _ => {}
        }
    }
}

impl Dispatch<sf::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, ()> for Nested {
    fn request(st: &mut Self, _: &Client, _: &sf::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, r: sf::wp_fractional_scale_manager_v1::Request, _: &(), _: &DisplayHandle, i: &mut DataInit<'_, Self>) {
        if let sf::wp_fractional_scale_manager_v1::Request::GetFractionalScale { id, surface } = r {
            let nested = i.init(id, ());
            // (the window's, until the compositor says what this surface's is)
            nested.preferred_scale(st.scale120);
            if let (Some(m), Some(o)) = (&st.scales, surface.data::<Arc<Surface>>()) {
                if !o.own.lock().unwrap().gone {
                    m.get_fractional_scale(&o.real, &st.qh, nested);
                }
            }
        }
    }
}

// ---- blur behind menus

impl GlobalDispatch<sb::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1, ()> for Nested {
    fn bind(st: &mut Self, _: &DisplayHandle, _: &Client, r: New<sb::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1>, _: &(), i: &mut DataInit<'_, Self>) {
        let m = i.init(r, ());
        m.capabilities(sb::ext_background_effect_manager_v1::Capability::from_bits_truncate(st.can_blur));
        st.blurs.push(m);
    }
}

impl Dispatch<sb::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1, ()> for Nested {
    fn request(st: &mut Self, _: &Client, _: &sb::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1, r: sb::ext_background_effect_manager_v1::Request, _: &(), _: &DisplayHandle, i: &mut DataInit<'_, Self>) {
        if let sb::ext_background_effect_manager_v1::Request::GetBackgroundEffect { id, surface } = r {
            let Some(o) = surface.data::<Arc<Surface>>() else { return };
            i.init(id, o.clone());
            let mut own = o.own.lock().unwrap();
            if let (Some(m), false) = (&st.blur, own.gone || own.blur.is_some()) {
                own.blur = Some(m.get_background_effect(&o.real, &st.qh, ()));
            }
        }
    }
}

impl Dispatch<sb::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1, Arc<Surface>> for Nested {
    fn request(_: &mut Self, _: &Client, _: &sb::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1, r: sb::ext_background_effect_surface_v1::Request, o: &Arc<Surface>, _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        let own = o.own.lock().unwrap();
        if let (sb::ext_background_effect_surface_v1::Request::SetBlurRegion { region }, Some(b)) = (r, &own.blur) {
            b.set_blur_region(region.as_ref().and_then(|r| r.data::<c::wl_region::WlRegion>()));
            // It counts with the surface's next picture. Qt can ask once a menu is drawn, and the next
            // picture is then the one for the pointer moving into it: so now, if nothing is half done
            if own.drawn && own.attached.is_none() && own.popup.is_some() {
                o.real.commit();
            }
        }
    }
    fn destroyed(_: &mut Self, _: ClientId, _: &sb::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1, o: &Arc<Surface>) {
        if let Some(b) = o.own.lock().unwrap().blur.take() {
            b.destroy();
        }
    }
}

impl Hear<cb::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1, ()> for Nested {
    fn event(st: &mut Self, _: &cb::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1, e: cb::ext_background_effect_manager_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let cb::ext_background_effect_manager_v1::Event::Capabilities { flags } = e {
            st.can_blur = u32::from(flags);
            for m in &st.blurs {
                m.capabilities(sb::ext_background_effect_manager_v1::Capability::from_bits_truncate(st.can_blur));
            }
        }
    }
}

// ---- windows

/// the helper's xdg_surface
pub struct XdgSurface(Arc<Surface>);

impl Dispatch<sx::xdg_wm_base::XdgWmBase, ()> for Nested {
    fn request(st: &mut Self, _: &Client, _: &sx::xdg_wm_base::XdgWmBase, r: sx::xdg_wm_base::Request, _: &(), _: &DisplayHandle, i: &mut DataInit<'_, Self>) {
        match r {
            sx::xdg_wm_base::Request::CreatePositioner { id } => {
                let real = st.wm.create_positioner(&st.qh, ());
                i.init(id, real);
            }
            sx::xdg_wm_base::Request::GetXdgSurface { id, surface } => {
                if let Some(o) = surface.data::<Arc<Surface>>() {
                    i.init(id, XdgSurface(o.clone()));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<sx::xdg_positioner::XdgPositioner, cx::xdg_positioner::XdgPositioner> for Nested {
    fn request(_: &mut Self, _: &Client, _: &sx::xdg_positioner::XdgPositioner, r: sx::xdg_positioner::Request, p: &cx::xdg_positioner::XdgPositioner, _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        use cx::xdg_positioner as to;
        use sx::xdg_positioner::Request as R;
        match r {
            R::SetSize { width, height } if width > 0 && height > 0 => p.set_size(width, height),
            R::SetAnchorRect { x, y, width, height } if width >= 0 && height >= 0 => p.set_anchor_rect(x, y, width, height),
            R::SetAnchor { anchor } => {
                if let Ok(a) = to::Anchor::try_from(u32::from(anchor)) {
                    p.set_anchor(a);
                }
            }
            R::SetGravity { gravity } => {
                if let Ok(g) = to::Gravity::try_from(u32::from(gravity)) {
                    p.set_gravity(g);
                }
            }
            R::SetConstraintAdjustment { constraint_adjustment } => {
                p.set_constraint_adjustment(to::ConstraintAdjustment::from_bits_truncate(u32::from(constraint_adjustment)));
            }
            R::SetOffset { x, y } => p.set_offset(x, y),
            R::SetReactive if p.version() >= 3 => p.set_reactive(),
            // (set_parent_size and set_parent_configure are about the bar, not mps's window)
            _ => {}
        }
    }
    fn destroyed(_: &mut Self, _: ClientId, _: &sx::xdg_positioner::XdgPositioner, p: &cx::xdg_positioner::XdgPositioner) {
        p.destroy();
    }
}

impl Dispatch<sx::xdg_surface::XdgSurface, XdgSurface> for Nested {
    fn request(st: &mut Self, _: &Client, x: &sx::xdg_surface::XdgSurface, r: sx::xdg_surface::Request, XdgSurface(o): &XdgSurface, _: &DisplayHandle, i: &mut DataInit<'_, Self>) {
        use sx::xdg_surface::Request as R;
        match r {
            R::GetToplevel { id } => {
                let top = i.init(id, ());
                if st.toplevel.is_some() || o.own.lock().unwrap().gone {
                    top.close();                              // (the helper has one window)
                    return;
                }
                o.own.lock().unwrap().bar = true;
                let sub = st.subcompositor.get_subsurface(&o.real, &st.window.0, &st.qh, ());
                st.bar.put(o.real.clone(), o.viewport.clone(), sub);
                st.toplevel = Some((x.clone(), top));
                st.configure();
            }
            R::GetPopup { id, parent, positioner } => {
                let popup = i.init(id, o.clone());
                // the window a menu hangs from: the bar stands for mps's, whose top left corner is the bar's
                let from = parent.as_ref().and_then(|p| p.data::<XdgSurface>()).and_then(|p| {
                    let own = p.0.own.lock().unwrap();
                    if own.bar { Some(st.window.1.clone()) } else { own.xdg.clone().filter(|_| own.popup.is_some()) }
                });
                let place = positioner.data::<cx::xdg_positioner::XdgPositioner>();
                let mut own = o.own.lock().unwrap();
                let (Some(from), Some(place), false) = (from, place, own.gone || own.xdg.is_some()) else {
                    popup.popup_done();
                    return;
                };
                // (one that was a menu before must be empty to become one again)
                o.real.attach(None, 0, 0);
                o.real.commit();
                let xdg = st.wm.get_xdg_surface(&o.real, &st.qh, x.clone());
                let real = xdg.get_popup(Some(&from), place, &st.qh, popup.clone());
                (own.xdg, own.popup) = (Some(xdg), Some((real, popup)));
                drop(own);
                st.popups.push(o.clone());
                st.bar.open.store(true, Ordering::SeqCst);
            }
            R::SetWindowGeometry { x, y, width, height } if width > 0 && height > 0 => {
                let mut own = o.own.lock().unwrap();
                own.height = Some(height);
                let news = own.bar && st.height != height;
                if let Some(real) = &own.xdg {
                    real.set_window_geometry(x, y, width, height);
                }
                drop(own);
                if news {
                    st.height = height;
                    st.configure();
                }
            }
            R::AckConfigure { serial } => {
                if let Some(real) = &o.own.lock().unwrap().xdg {
                    real.ack_configure(serial);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<sx::xdg_popup::XdgPopup, Arc<Surface>> for Nested {
    fn request(st: &mut Self, _: &Client, _: &sx::xdg_popup::XdgPopup, r: sx::xdg_popup::Request, o: &Arc<Surface>, _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        let own = o.own.lock().unwrap();
        let Some((real, _)) = &own.popup else { return };
        match r {
            sx::xdg_popup::Request::Grab { serial, .. } => real.grab(&st.seat, serial),
            sx::xdg_popup::Request::Reposition { positioner, token } if real.version() >= 3 => {
                if let Some(p) = positioner.data::<cx::xdg_positioner::XdgPositioner>() {
                    real.reposition(p, token);
                }
            }
            _ => {}
        }
    }
    fn destroyed(st: &mut Self, _: ClientId, _: &sx::xdg_popup::XdgPopup, o: &Arc<Surface>) {
        st.drop_popup(o);
    }
}

// ---- input

impl Dispatch<s::wl_seat::WlSeat, ()> for Nested {
    fn request(st: &mut Self, _: &Client, _: &s::wl_seat::WlSeat, r: s::wl_seat::Request, _: &(), _: &DisplayHandle, i: &mut DataInit<'_, Self>) {
        match r {
            s::wl_seat::Request::GetPointer { id } => st.pointers.push(i.init(id, ())),
            s::wl_seat::Request::GetKeyboard { id } => {
                let k = i.init(id, ());
                if let Some((format, fd, size)) = &st.keymap {
                    if let Ok(f) = s::wl_keyboard::KeymapFormat::try_from(*format) {
                        k.keymap(f, fd.as_fd(), *size);
                    }
                }
                if let (Some((rate, delay)), true) = (st.repeat, k.version() >= 4) {
                    k.repeat_info(rate, delay);
                }
                st.keyboards.push(k);
            }
            s::wl_seat::Request::GetTouch { id } => {
                i.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<s::wl_pointer::WlPointer, ()> for Nested {
    fn request(st: &mut Self, _: &Client, _: &s::wl_pointer::WlPointer, r: s::wl_pointer::Request, _: &(), _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        if let s::wl_pointer::Request::SetCursor { serial, surface, hotspot_x, hotspot_y } = r {
            // (only over the bar and its menus: over the video the cursor is a plugin's)
            if let (Some(p), Some(_)) = (&st.pointer, &st.under_pointer) {
                let real = surface.as_ref().and_then(|s| s.data::<Arc<Surface>>()).filter(|o| !o.own.lock().unwrap().gone);
                p.set_cursor(serial, real.map(|o| &o.real), hotspot_x, hotspot_y);
            }
        }
    }
}

// ---------------------------------------------------------------- what the real compositor says

macro_rules! silent {
    ($($t:ty),* $(,)?) => {$(
        impl Hear<$t, ()> for Nested {
            fn event(_: &mut Self, _: &$t, _: <$t as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    )*};
}
silent!(c::wl_compositor::WlCompositor, c::wl_subcompositor::WlSubcompositor, c::wl_subsurface::WlSubsurface, c::wl_shm::WlShm, c::wl_shm_pool::WlShmPool, c::wl_surface::WlSurface, c::wl_region::WlRegion, cx::xdg_positioner::XdgPositioner, cv::wp_viewporter::WpViewporter, cv::wp_viewport::WpViewport, cf::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, cb::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1);

impl Hear<c::wl_registry::WlRegistry, GlobalListContents> for Nested {
    fn event(_: &mut Self, _: &c::wl_registry::WlRegistry, _: c::wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Hear<cx::xdg_wm_base::XdgWmBase, ()> for Nested {
    fn event(_: &mut Self, wm: &cx::xdg_wm_base::XdgWmBase, e: cx::xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let cx::xdg_wm_base::Event::Ping { serial } = e {
            wm.pong(serial);
        }
    }
}

/// the helper's buffer a real one stands for
pub struct Passed(Arc<OnceLock<s::wl_buffer::WlBuffer>>);
impl Hear<c::wl_buffer::WlBuffer, Passed> for Nested {
    fn event(_: &mut Self, _: &c::wl_buffer::WlBuffer, _: c::wl_buffer::Event, n: &Passed, _: &Connection, _: &QueueHandle<Self>) {
        if let Some(b) = n.0.get() {
            b.release();
        }
    }
}
impl Hear<c::wl_buffer::WlBuffer, Copied> for Nested {
    fn event(st: &mut Self, b: &c::wl_buffer::WlBuffer, _: c::wl_buffer::Event, free: &Copied, _: &Connection, _: &QueueHandle<Self>) {
        free.0.store(true, Ordering::SeqCst);
        st.bar.released(b);
    }
}

impl Hear<c::wl_callback::WlCallback, s::wl_callback::WlCallback> for Nested {
    fn event(_: &mut Self, _: &c::wl_callback::WlCallback, e: c::wl_callback::Event, n: &s::wl_callback::WlCallback, _: &Connection, _: &QueueHandle<Self>) {
        if let c::wl_callback::Event::Done { callback_data } = e {
            n.done(callback_data);
        }
    }
}

impl Hear<cf::wp_fractional_scale_v1::WpFractionalScaleV1, sf::wp_fractional_scale_v1::WpFractionalScaleV1> for Nested {
    fn event(_: &mut Self, _: &cf::wp_fractional_scale_v1::WpFractionalScaleV1, e: cf::wp_fractional_scale_v1::Event, n: &sf::wp_fractional_scale_v1::WpFractionalScaleV1, _: &Connection, _: &QueueHandle<Self>) {
        if let cf::wp_fractional_scale_v1::Event::PreferredScale { scale } = e {
            n.preferred_scale(scale);
        }
    }
}

impl Hear<cx::xdg_surface::XdgSurface, sx::xdg_surface::XdgSurface> for Nested {
    fn event(_: &mut Self, _: &cx::xdg_surface::XdgSurface, e: cx::xdg_surface::Event, n: &sx::xdg_surface::XdgSurface, _: &Connection, _: &QueueHandle<Self>) {
        if let cx::xdg_surface::Event::Configure { serial } = e {
            n.configure(serial);
        }
    }
}

impl Hear<cx::xdg_popup::XdgPopup, sx::xdg_popup::XdgPopup> for Nested {
    fn event(_: &mut Self, _: &cx::xdg_popup::XdgPopup, e: cx::xdg_popup::Event, n: &sx::xdg_popup::XdgPopup, _: &Connection, _: &QueueHandle<Self>) {
        match e {
            cx::xdg_popup::Event::Configure { x, y, width, height } => n.configure(x, y, width, height),
            cx::xdg_popup::Event::PopupDone => n.popup_done(),
            cx::xdg_popup::Event::Repositioned { token } => n.repositioned(token),
            _ => {}
        }
    }
}

impl Hear<c::wl_seat::WlSeat, ()> for Nested {
    fn event(st: &mut Self, seat: &c::wl_seat::WlSeat, e: c::wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        let c::wl_seat::Event::Capabilities { capabilities } = e else { return };
        let has = u32::from(capabilities);
        let (pointer, keys) = (has & 1 != 0, has & 2 != 0);
        match (pointer, st.pointer.take()) {
            (true, None) => st.pointer = Some(seat.get_pointer(qh, ())),
            (true, p) => st.pointer = p,
            (false, p) => {
                p.inspect(|p| p.release());
                st.under_pointer = None;
            }
        }
        match (keys, st.keyboard.take()) {
            (true, None) => st.keyboard = Some(seat.get_keyboard(qh, ())),
            (true, k) => st.keyboard = k,
            (false, k) => {
                k.inspect(|k| k.release());
                st.has_keys = None;
            }
        }
        for s in &st.seats {
            s.capabilities(st.abilities());
        }
    }
}

impl Hear<c::wl_pointer::WlPointer, ()> for Nested {
    fn event(st: &mut Self, _: &c::wl_pointer::WlPointer, e: c::wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use c::wl_pointer::Event as E;
        use s::wl_pointer as to;
        if let E::Enter { serial, surface, surface_x, surface_y } = &e {
            st.under_pointer = st.of(surface);
            if let Some(n) = &st.under_pointer {
                st.pointers.iter().for_each(|p| p.enter(*serial, n, *surface_x, *surface_y));
            }
            return;
        }
        let Some(over) = st.under_pointer.clone() else { return };
        let since = |p: &&s::wl_pointer::WlPointer, v| p.version() >= v;
        let all = || st.pointers.iter();
        match e {
            E::Leave { serial, .. } => {
                all().for_each(|p| p.leave(serial, &over));
                st.under_pointer = None;
            }
            E::Motion { time, surface_x, surface_y } => all().for_each(|p| p.motion(time, surface_x, surface_y)),
            E::Button { serial, time, button, state } => {
                let Ok(state) = to::ButtonState::try_from(u32::from(state)) else { return };
                if !(input_blocked() && state == to::ButtonState::Pressed) {
                    all().for_each(|p| p.button(serial, time, button, state));
                }
            }
            E::Axis { time, axis, value } => {
                if let Ok(a) = to::Axis::try_from(u32::from(axis)) {
                    all().for_each(|p| p.axis(time, a, value));
                }
            }
            E::Frame => all().filter(|p| since(p, 5)).for_each(|p| p.frame()),
            E::AxisSource { axis_source } => {
                if let Ok(a) = to::AxisSource::try_from(u32::from(axis_source)) {
                    all().filter(|p| since(p, 5)).for_each(|p| p.axis_source(a));
                }
            }
            E::AxisStop { time, axis } => {
                if let Ok(a) = to::Axis::try_from(u32::from(axis)) {
                    all().filter(|p| since(p, 5)).for_each(|p| p.axis_stop(time, a));
                }
            }
            E::AxisDiscrete { axis, discrete } => {
                if let Ok(a) = to::Axis::try_from(u32::from(axis)) {
                    all().filter(|p| since(p, 5) && p.version() < 8).for_each(|p| p.axis_discrete(a, discrete));
                }
            }
            E::AxisValue120 { axis, value120 } => {
                if let Ok(a) = to::Axis::try_from(u32::from(axis)) {
                    all().filter(|p| since(p, 8)).for_each(|p| p.axis_value120(a, value120));
                }
            }
            _ => {}
        }
    }
}

impl Hear<c::wl_keyboard::WlKeyboard, ()> for Nested {
    fn event(st: &mut Self, _: &c::wl_keyboard::WlKeyboard, e: c::wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use c::wl_keyboard::Event as E;
        use s::wl_keyboard as to;
        match e {
            E::Keymap { format, fd, size } => {
                let format = u32::from(format);
                if let Ok(f) = to::KeymapFormat::try_from(format) {
                    st.keyboards.iter().for_each(|k| k.keymap(f, fd.as_fd(), size));
                }
                st.keymap = Some((format, fd, size));
            }
            E::RepeatInfo { rate, delay } => {
                st.repeat = Some((rate, delay));
                st.keyboards.iter().filter(|k| k.version() >= 4).for_each(|k| k.repeat_info(rate, delay));
            }
            E::Enter { serial, surface, keys } => {
                // mps's window has the keys: for the helper, its bar does. It would think itself
                // left otherwise, and Qt closes a menu then, also the next one when going from one
                // to the other. What's typed there isn't passed on
                st.in_menu = surface != st.window.0;
                st.has_keys = if st.in_menu { st.of(&surface) } else { st.surfaces.iter().find(|(_, o)| o.own.lock().unwrap().bar).map(|(n, _)| n.clone()) };
                let keys = if st.in_menu { keys } else { vec![] };
                if let Some(n) = &st.has_keys {
                    st.keyboards.iter().for_each(|k| k.enter(serial, n, keys.clone()));
                }
            }
            E::Leave { serial, .. } => {
                if let Some(n) = st.has_keys.take() {
                    st.keyboards.iter().for_each(|k| k.leave(serial, &n));
                }
            }
            E::Key { serial, time, key, state } if st.has_keys.is_some() && st.in_menu => {
                let Ok(state) = to::KeyState::try_from(u32::from(state)) else { return };
                if !(input_blocked() && state == to::KeyState::Pressed) {
                    st.keyboards.iter().for_each(|k| k.key(serial, time, key, state));
                }
            }
            E::Modifiers { serial, mods_depressed, mods_latched, mods_locked, group } if st.has_keys.is_some() && st.in_menu => {
                st.keyboards.iter().for_each(|k| k.modifiers(serial, mods_depressed, mods_latched, mods_locked, group));
            }
            _ => {}
        }
    }
}
