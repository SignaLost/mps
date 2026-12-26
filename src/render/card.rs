//! The graphics card the window is drawn on, and how a finished picture gets to the window's surface: Vulkan, or
//! OpenGL (gl.rs) where no graphics card's Vulkan can draw to the window. `graphics = "opengl"` or `"vulkan"` in config.toml takes only that one, and `MPS_GRAPHICS` for one run.

use crate::render::gl;
use crate::Ptr;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle};
use std::ptr::NonNull;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::Proxy;

pub struct Card {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub format: wgpu::TextureFormat,
    /// what draws, for the log
    pub name: String,
    screen: Screen,
}

enum Screen {
    Vulkan(wgpu::Surface<'static>, wgpu::PresentMode),
    OpenGl(gl::Screen),
}

/// a picture of the window, to be drawn into and then presented
pub struct Picture {
    pub view: wgpu::TextureView,
    /// Vulkan's (OpenGL has one texture, which is copied to the window)
    swapped: Option<wgpu::SurfaceTexture>,
}

impl Card {
    pub fn open(display: Ptr, surface: &WlSurface) -> Result<Card, String> {
        let asked = std::env::var("MPS_GRAPHICS").ok().or_else(|| crate::app::config::get().graphics.clone());
        match asked.as_deref() {
            Some("opengl") => {
                eprintln!("[mps] graphics is opengl: the interface is drawn with OpenGL");
                gl::open(display, surface)
            }
            Some("vulkan") => vulkan(display, surface, true),
            other => {
                if let Some(o) = other {
                    eprintln!("[mps] MPS_GRAPHICS is \"opengl\" or \"vulkan\", not \"{o}\"");
                }
                vulkan(display, surface, false).or_else(|why| {
                    eprintln!("[mps] Vulkan can't be used ({why}): the interface is drawn with OpenGL");
                    gl::open(display, surface).or_else(|e| {
                        eprintln!("[mps] OpenGL can't be used either ({e})");
                        vulkan(display, surface, true).map_err(|_| format!("no Vulkan ({why}), and no OpenGL ({e})"))
                    })
                })
            }
        }
    }

    pub(super) fn opengl(device: wgpu::Device, queue: wgpu::Queue, name: String, screen: gl::Screen) -> Card {
        Card { device, queue, format: gl::FORMAT, name, screen: Screen::OpenGl(screen) }
    }

    /// the pictures' size from now on
    pub fn configure(&mut self, w: u32, h: u32) {
        match &mut self.screen {
            Screen::Vulkan(surface, present_mode) => surface.configure(
                &self.device,
                &wgpu::SurfaceConfiguration {
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    format: self.format,
                    color_space: wgpu::SurfaceColorSpace::Auto,
                    view_formats: vec![self.format],
                    alpha_mode: wgpu::CompositeAlphaMode::PreMultiplied,
                    width: w,
                    height: h,
                    desired_maximum_frame_latency: 2,
                    present_mode: *present_mode,
                },
            ),
            Screen::OpenGl(screen) => screen.configure(w, h),
        }
    }

    /// the next picture to draw into (None: the surface has to be configured again)
    pub fn picture(&self) -> Option<Picture> {
        match &self.screen {
            Screen::Vulkan(surface, _) => match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => {
                    Some(Picture { view: f.texture.create_view(&wgpu::TextureViewDescriptor::default()), swapped: Some(f) })
                }
                _ => None,
            },
            Screen::OpenGl(screen) => screen.view().map(|view| Picture { view, swapped: None }),
        }
    }

    /// puts a picture, whose drawing has been sent, on the window: commits its surface
    pub fn present(&mut self, p: Picture) -> Result<(), String> {
        match (&mut self.screen, p.swapped) {
            (Screen::OpenGl(screen), _) => screen.present(),
            (_, Some(f)) => {
                self.queue.present(f);
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// `software`: also when only the processor draws (Mesa's lavapipe). OpenGL goes before that, as it may have the card
fn vulkan(display: Ptr, surface: &WlSurface, software: bool) -> Result<Card, String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    if unsafe { instance.as_hal::<wgpu::hal::api::Vulkan>() }.is_none() {
        return Err("there's none on this system".into());
    }
    let surface_ptr = surface.id().as_ptr() as *mut std::ffi::c_void;
    let raw_display_handle = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(NonNull::new(display.0).ok_or("no display")?));
    let raw_window_handle = RawWindowHandle::Wayland(WaylandWindowHandle::new(NonNull::new(surface_ptr).ok_or("no surface")?));
    let wsurface = unsafe {
        instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle { raw_display_handle: Some(raw_display_handle), raw_window_handle })
    }
    .map_err(|e| format!("creating the Vulkan surface: {e}"))?;

    // a real graphics card before an integrated one, and that before a software one
    let mut adapters: Vec<wgpu::Adapter> =
        pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN)).into_iter().filter(|a| a.is_surface_supported(&wsurface)).collect();
    adapters.sort_by_key(|a| match a.get_info().device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 3,
        wgpu::DeviceType::Cpu => 4,
    });
    let adapter = adapters.into_iter().next().ok_or("no Vulkan device can draw to the Wayland surface")?;
    if !software && adapter.get_info().device_type == wgpu::DeviceType::Cpu {
        return Err(format!("only in software, {}", adapter.get_info().name));
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("mps"),
        // (timestamps: how long plugins' shaders take on the card; dma-buf: the video frame
        // shared with mpv's OpenGL, see video::share)
        required_features: adapter.features() & (wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS | wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF),
        required_limits: adapter.limits(),
        ..Default::default()
    }))
    .map_err(|e| format!("no device: {e}"))?;

    let caps = wsurface.get_capabilities(&adapter);
    if !caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
        // an opaque layer would hide the video: better none at all
        return Err("the Vulkan surface can't be transparent on this system".into());
    }
    // (a plain, not sRGB-encoding, format: Vello writes colours as they are)
    let format = caps
        .formats
        .iter()
        .copied()
        .find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm))
        .unwrap_or(caps.formats[0]);
    // Frames are handed over at once and the layer waits for the compositor's frame
    // callback before the next: the Vulkan queue's own pacing (Fifo) depends on how the
    // compositor releases it, which on KWin 6.8 can fall back to 20 frames a second.
    let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) { wgpu::PresentMode::Mailbox } else { wgpu::PresentMode::Fifo };
    let name = format!("Vulkan on {}, {present_mode:?}", adapter.get_info().name);
    Ok(Card { device, queue, format, name, screen: Screen::Vulkan(wsurface, present_mode) })
}
