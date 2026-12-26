//! The video without any drawing of mps's: while nothing is over or under it, mpv's finished image (share.rs)
//! goes to the compositor as it is, on a subsurface that covers the window. As soon as something is to be drawn, the
//! window's own picture takes over again.
//!
//! The subsurface is synchronized: what it's given counts from the window's next commit on (wl_subsurface),
//! which for the window's own pictures is the one that brings them. So both changes, to the subsurface and back, are one
//! step for the compositor, and never show anything between. The images are as large as the window in pixels, and shown
//! in the same place.
//!
//! It needs dma-bufs the compositor takes (linux-dmabuf): with OpenGL, or with copied frames, the window is always
//! drawn. `video_direct = false` in config.toml turns it off, and MPS_VIDEO_DIRECT=off for one run. The colours are the same as long as neither surface says what they are.

use crate::render::scale::SurfaceScale;
use crate::ui::draw::paint::VideoFrame;
use crate::video::share::{self, Plane, FOURCC_XBGR8888, IMAGES};
use crate::window::{App, Picture};
use smithay_client_toolkit::dispatch2::Dispatch2;
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_subcompositor::WlSubcompositor;
use wayland_client::protocol::wl_subsurface::WlSubsurface;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::color_management::v1::client::wp_color_manager_v1::{self, TransferFunction, WpColorManagerV1};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::{self, Flags, ZwpLinuxBufferParamsV1};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1};
use wayland_protocols::wp::presentation_time::client::wp_presentation::WpPresentation;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;

/// The compositor takes the name "srgb" for a surface's colours: then Mesa's Vulkan gives the window's it (wsi_common_wayland.c,
/// `needs_color_surface`), and these images, without it, could look different. (KWin doesn't)
static NAMED: AtomicBool = AtomicBool::new(false);

/// marks this module's objects
struct Ours;

/// A set of shared images as the compositor knows them: made one by one, when it has looked at each (None: the set has gone)
type Buffers = Mutex<Option<[Option<WlBuffer>; IMAGES]>>;

/// the set in use
static CURRENT: Mutex<Option<Arc<Buffers>>> = Mutex::new(None);

/// which image of which set a buffer is
struct Of(Arc<Buffers>, usize);

struct Released;

pub struct Direct {
    conn: Connection,
    qh: QueueHandle<App>,
    window: WlSurface,
    /// the subsurface's
    scale: SurfaceScale,
    dmabuf: ZwpLinuxDmabufV1,
    presentation: Option<WpPresentation>,
    /// the generation of the images in CURRENT (see share::Offer)
    generation: Option<u64>,
    /// what's on the subsurface: the frame's serial (None: nothing, the window shows its own picture)
    shown: Option<u64>,
    /// the size it was last given
    size: (u32, u32, u32),
    /// MPS_STATS: says when it changes
    stats: bool,
}

impl Direct {
    /// (None: turned off, or the compositor lacks something for it)
    pub fn new(conn: &Connection, globals: &GlobalList, qh: &QueueHandle<App>, compositor: &WlCompositor, window: &WlSurface, viewporter: Option<&WpViewporter>, presentation: Option<WpPresentation>) -> Option<Direct> {
        let on = match std::env::var("MPS_VIDEO_DIRECT").as_deref() {
            Ok("off") => false,
            Ok("on") => true,
            _ => crate::app::config::get().video_direct,
        };
        if !on {
            eprintln!("[mps] video_direct is off: the window is always drawn");
            return None;
        }
        // (version 3 tells the layouts one by one, right away)
        let dmabuf: ZwpLinuxDmabufV1 = globals.bind(qh, 3..=3, Ours).ok()?;
        // (it says what it takes at once; asked as Mesa asks, version 1)
        let _: Option<WpColorManagerV1> = globals.bind(qh, 1..=1, Ours).ok();
        let subcompositor: WlSubcompositor = globals.bind(qh, 1..=1, Ours).ok()?;
        let surface = compositor.create_surface(qh, Ours);
        let sub: WlSubsurface = subcompositor.get_subsurface(&surface, window, qh, Ours);
        sub.set_position(0, 0);
        // (the pointer is the window's: nothing here takes it)
        let nothing = compositor.create_region(qh, Ours);
        surface.set_input_region(Some(&nothing));
        nothing.destroy();
        let viewport = viewporter.map(|v| v.get_viewport(&surface, qh, crate::Own));
        Some(Direct {
            conn: conn.clone(),
            qh: qh.clone(),
            window: window.clone(),
            scale: SurfaceScale { surface, viewport },
            dmabuf,
            presentation,
            generation: None,
            shown: None,
            size: (0, 0, 0),
            stats: std::env::var_os("MPS_STATS").is_some(),
        })
    }

    /// the interface has set itself up again: its images are new
    pub fn forget(&mut self) {
        self.generation = None;
        let mut current = CURRENT.lock().unwrap();
        // (what's shown stays: its storage isn't used again, wl_buffer.destroy)
        for b in current.take().and_then(|s| s.lock().unwrap().take()).into_iter().flatten().flatten() {
            b.destroy();
        }
        share::HELD.store(0, Ordering::Release);
    }

    /// the frame's image as the compositor knows it (None: it can't show it, or not yet)
    fn buffer(&mut self, v: &VideoFrame) -> Option<(usize, WlBuffer)> {
        let (generation, image) = v.image?;
        if self.generation != Some(generation) {
            self.forget();
            self.generation = Some(generation);
            let set: Arc<Buffers> = Arc::new(Mutex::new(Some(Default::default())));
            *CURRENT.lock().unwrap() = Some(set.clone());
            let offer = share::OFFER.lock().unwrap();
            let o = offer.as_ref().filter(|o| o.generation == generation)?;
            for (i, plane) in o.planes.iter().enumerate() {
                let Plane::DmaBuf { fd, modifier, stride, offset } = plane else { return None };
                if !share::showable(*modifier) {
                    return None;
                }
                let params = self.dmabuf.create_params(&self.qh, Of(set.clone(), i));
                params.add(fd.as_fd(), 0, *offset, *stride, (modifier >> 32) as u32, *modifier as u32);
                params.create(o.width as i32, o.height as i32, FOURCC_XBGR8888, Flags::empty());
            }
            let _ = self.conn.flush();
        }
        let current = CURRENT.lock().unwrap();
        let made = current.as_ref()?.lock().unwrap();
        // (all or none: the video would go back and forth between the two ways)
        let all = made.as_ref().filter(|all| all.iter().all(|b| b.is_some()))?;
        Some((image, all[image].clone()?))
    }

    /// Shows the frame for a window of this size (and scale), in place of the window's own picture, and commits both. False: it
    /// can't, and nothing has changed
    pub fn show(&mut self, v: &VideoFrame, size: (u32, u32, u32), placed: u64) -> bool {
        if NAMED.load(Ordering::Relaxed) {
            return false;
        }
        let Some((image, buffer)) = self.buffer(v) else { return false };
        let surface = &self.scale.surface;
        if self.size != size {
            self.size = size;
            self.scale.apply(size.0, size.1, size.2);
        }
        if self.shown != Some(v.serial) {
            share::HELD.fetch_or(1 << image, Ordering::AcqRel);
            surface.attach(Some(&buffer), 0, 0);
            surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        }
        surface.frame(&self.qh, Picture { placed });
        if self.shown.replace(v.serial).is_none() && self.stats {
            println!("[mps] the compositor shows the video's images");
        }
        true
    }

    /// asks when the frame that's being shown reaches the screen (see render::AskPresented)
    pub fn ask_presented(&self, target: i64) {
        if let Some(p) = &self.presentation {
            p.feedback(&self.scale.surface, &self.qh, target);
        }
    }

    pub fn commit(&self) {
        self.scale.surface.commit();
        self.window.commit();
        let _ = self.conn.flush();
    }

    /// the window shows its own picture again, from its next commit on
    pub fn hide(&mut self) {
        if self.shown.take().is_some() {
            self.scale.surface.attach(None, 0, 0);
            self.scale.surface.commit();
            if self.stats {
                println!("[mps] the window is drawn");
            }
        }
    }
}

impl Dispatch2<ZwpLinuxDmabufV1, App> for Ours {
    fn event(&self, _: &mut App, _: &ZwpLinuxDmabufV1, event: zwp_linux_dmabuf_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        if let zwp_linux_dmabuf_v1::Event::Modifier { format: FOURCC_XBGR8888, modifier_hi, modifier_lo } = event {
            share::SHOWABLE.lock().unwrap().push((modifier_hi as u64) << 32 | modifier_lo as u64);
        }
    }
}

impl Dispatch2<WpColorManagerV1, App> for Ours {
    fn event(&self, _: &mut App, _: &WpColorManagerV1, event: wp_color_manager_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        if let wp_color_manager_v1::Event::SupportedTfNamed { tf: WEnum::Value(TransferFunction::Srgb) } = event {
            NAMED.store(true, Ordering::Relaxed);
        }
    }
}

impl Dispatch2<ZwpLinuxBufferParamsV1, App> for Of {
    fn event(&self, _: &mut App, params: &ZwpLinuxBufferParamsV1, event: zwp_linux_buffer_params_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        match event {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => match self.0.lock().unwrap().as_mut() {
                Some(made) => made[self.1] = Some(buffer),
                None => buffer.destroy(),
            },
            zwp_linux_buffer_params_v1::Event::Failed => eprintln!("[mps] the compositor can't show the video's images as they are: the window is always drawn"),
            _ => {}
        }
        params.destroy();
    }

    fn event_created_child(_: u16, qh: &QueueHandle<App>) -> Arc<dyn wayland_client::backend::ObjectData> {
        qh.make_data::<WlBuffer, _>(Released)
    }
}

/// the compositor doesn't use an image any more
impl Dispatch2<WlBuffer, App> for Released {
    fn event(&self, _: &mut App, buffer: &WlBuffer, event: wl_buffer::Event, _: &Connection, _: &QueueHandle<App>) {
        let wl_buffer::Event::Release = event else { return };
        let current = CURRENT.lock().unwrap();
        let Some(set) = current.as_ref() else { return };
        let i = set.lock().unwrap().as_ref().and_then(|all| all.iter().position(|b| b.as_ref() == Some(buffer)));
        if let Some(i) = i {
            share::HELD.fetch_and(!(1 << i), Ordering::AcqRel);
        }
    }
}

// (the window's own events say all there is to know; the others have none)
impl Dispatch2<WlSurface, App> for Ours {
    fn event(&self, _: &mut App, _: &WlSurface, _: <WlSurface as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}
impl Dispatch2<WlSubcompositor, App> for Ours {
    fn event(&self, _: &mut App, _: &WlSubcompositor, _: <WlSubcompositor as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}
impl Dispatch2<WlSubsurface, App> for Ours {
    fn event(&self, _: &mut App, _: &WlSubsurface, _: <WlSubsurface as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}
impl Dispatch2<WlRegion, App> for Ours {
    fn event(&self, _: &mut App, _: &WlRegion, _: <WlRegion as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}
