//! The window drawn with OpenGL (wgpu on EGL), where Vulkan can't.
//!
//! wgpu has a surface of its own for EGL, but it leaves the swap interval at 1: eglSwapBuffers then waits for the
//! compositor's frame callback, which a hidden window never gets, with the window's lock held (`Shared::commits`).
//! It also calls every such surface opaque. So mps has the EGL surface itself: a picture is drawn into a texture,
//! and that's copied to the window and swapped without waiting. The pace is the drawing thread's own, as with Vulkan.

use crate::render::card::Card;
use crate::Ptr;
use glow::HasContext;
use khronos_egl as egl;
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, RawDisplayHandle, WaylandDisplayHandle};
use std::ptr::NonNull;
use std::sync::OnceLock;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::Proxy;
use wgpu::hal::api::Gles;

pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Kept until the end. mpv's OpenGL is on the same EGL display (there's one for each Wayland connection), and wgpu
/// terminates it with the last of its own instances.
static INSTANCE: OnceLock<wgpu::Instance> = OnceLock::new();

#[derive(Debug)]
struct Display(NonNull<std::ffi::c_void>);
// (libwayland is thread-safe: see `Ptr`)
unsafe impl Send for Display {}
unsafe impl Sync for Display {}
impl HasDisplayHandle for Display {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(unsafe { DisplayHandle::borrow_raw(RawDisplayHandle::Wayland(WaylandDisplayHandle::new(self.0))) })
    }
}

/// the window's EGL surface, and the texture its pictures are drawn into
pub struct Screen {
    device: wgpu::Device,
    surface: egl::Surface,
    window: wayland_egl::WlEglSurface,
    /// swaps don't wait (said once: it's the surface's)
    free: bool,
    /// for reading the texture
    fbo: glow::Framebuffer,
    picture: Option<wgpu::Texture>,
}

pub fn open(display: Ptr, surface: &WlSurface) -> Result<Card, String> {
    let handle = Display(NonNull::new(display.0).ok_or("no display")?);
    let instance = INSTANCE.get_or_init(|| {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::GL,
            ..wgpu::InstanceDescriptor::new_with_display_handle(Box::new(handle))
        })
    });
    let config = unsafe { instance.as_hal::<Gles>() }.ok_or("no OpenGL 3.3 or OpenGL ES 3.0 on EGL")?.egl_config();
    let adapter = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::GL)).into_iter().next().ok_or("no OpenGL 3.3 or OpenGL ES 3.0")?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("mps"),
        // (timestamps: how long plugins' shaders take on the card)
        required_features: adapter.features() & wgpu::Features::TIMESTAMP_QUERY,
        required_limits: adapter.limits(),
        ..Default::default()
    }))
    .map_err(|e| format!("no device: {e}"))?;
    let info = adapter.get_info();

    let screen = {
        let hal = unsafe { device.as_hal::<Gles>() }.ok_or("not an OpenGL device")?;
        let context = hal.context();
        let (egl, dpy) = (context.egl_instance().ok_or("no EGL")?, *context.raw_display().ok_or("no EGL display")?);
        if egl.get_config_attrib(dpy, config, egl::ALPHA_SIZE).unwrap_or(0) < 8 {
            return Err("its window can't be transparent on this system".into());
        }
        let gl = context.lock();
        let egl5 = egl.upcast::<egl::EGL1_5>().ok_or("EGL is older than 1.5")?;
        let window = wayland_egl::WlEglSurface::new(surface.id(), 1, 1).map_err(|e| format!("wl_egl_window: {e}"))?;
        let made = unsafe { egl5.create_platform_window_surface(dpy, config, window.ptr() as egl::NativeWindowType, &[egl::ATTRIB_NONE]) }
            .map_err(|e| format!("eglCreatePlatformWindowSurface: {e}"))?;
        let fbo = unsafe { gl.create_framebuffer() }?;
        drop(gl);
        Screen { device: device.clone(), surface: made, window, free: false, fbo, picture: None }
    };
    Ok(Card::opengl(device, queue, format!("OpenGL on {} ({})", info.name, info.driver_info), screen))
}

impl Screen {
    pub fn configure(&mut self, w: u32, h: u32) {
        // (it goes for the next swap: the last one is done, and nothing has been drawn into the window since)
        self.window.resize(w as i32, h as i32, 0, 0);
        self.picture = Some(self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mps window"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            // (sampled only so that it's a texture and not a renderbuffer)
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }));
    }

    pub fn view(&self) -> Option<wgpu::TextureView> {
        self.picture.as_ref().map(|p| p.create_view(&wgpu::TextureViewDescriptor::default()))
    }

    /// copies the picture to the window and swaps: that commits the window's surface
    pub fn present(&mut self) -> Result<(), String> {
        let Some(picture) = &self.picture else { return Ok(()) };
        let (w, h) = (picture.width() as i32, picture.height() as i32);
        let raw = match unsafe { picture.as_hal::<Gles>() }.ok_or("not an OpenGL texture")?.inner {
            wgpu::hal::gles::TextureInner::Texture { raw, .. } => raw,
            _ => return Err("the window's picture isn't a texture".into()),
        };
        let hal = unsafe { self.device.as_hal::<Gles>() }.ok_or("not an OpenGL device")?;
        let context = hal.context();
        let (egl, dpy) = (context.egl_instance().ok_or("no EGL")?, *context.raw_display().ok_or("no EGL display")?);
        // (current without a surface; letting go of it makes it current nowhere again)
        let gl = context.lock();
        let on = unsafe { egl::Context::from_ptr(context.raw_context()) };
        egl.make_current(dpy, Some(self.surface), Some(self.surface), Some(on)).map_err(|e| format!("eglMakeCurrent: {e}"))?;
        if !self.free {
            egl.swap_interval(dpy, 0).map_err(|e| format!("eglSwapInterval: {e}"))?;
            self.free = true;
        }
        unsafe {
            gl.disable(glow::SCISSOR_TEST);
            gl.color_mask(true, true, true, true);
            // (wgpu leaves this on; the colours are copied as they are)
            let srgb = gl.is_enabled(glow::FRAMEBUFFER_SRGB);
            gl.disable(glow::FRAMEBUFFER_SRGB);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.fbo));
            gl.framebuffer_texture_2d(glow::READ_FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(raw), 0);
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
            // (the context was first current without a surface, and then drew nowhere)
            gl.draw_buffers(&[glow::BACK]);
            // (the texture's first row is the picture's top, the window's its bottom)
            gl.blit_framebuffer(0, 0, w, h, 0, h, w, 0, glow::COLOR_BUFFER_BIT, glow::NEAREST);
            gl.framebuffer_texture_2d(glow::READ_FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, None, 0);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            if srgb {
                gl.enable(glow::FRAMEBUFFER_SRGB);
            }
        }
        egl.swap_buffers(dpy, self.surface).map_err(|e| format!("eglSwapBuffers: {e}"))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let Some(hal) = (unsafe { self.device.as_hal::<Gles>() }) else { return };
        let context = hal.context();
        unsafe { context.lock().delete_framebuffer(self.fbo) };
        if let (Some(egl), Some(dpy)) = (context.egl_instance(), context.raw_display()) {
            let _ = egl.destroy_surface(*dpy, self.surface);
        }
    }
}
