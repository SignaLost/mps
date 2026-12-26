//! The video frame shared with the interface without copying: the interface layer
//! allocates images that both it and mpv's OpenGL can use, and the video thread draws each
//! frame into one of them. From Vulkan they're dma-bufs, laid out as the graphics card likes
//! it best (a DRM format modifier both drivers have; LINEAR where they don't agree); from
//! OpenGL, textures made into EGL images (both contexts are on the same EGL display).
//!
//! Four images take turns: the newest finished one, the ones the interface read in its
//! last two frames (none of them the newest, when two frames finish back to back, as after
//! a seek), and one to draw into. The video thread only hands an image over once
//! OpenGL has finished drawing it (a fence), and never draws into one the interface may
//! still be reading.
//!
//! Anything that fails (a driver without dma-buf export or import) falls back to a copy
//! read back through memory (copy.rs); MPS_VIDEO_SHARE=copy uses the copy from the start.

use ash::vk;
use glow::HasContext;
use std::ffi::c_void;
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

pub const IMAGES: usize = 4;
/// DRM_FORMAT_ABGR8888 ("AB24"): bytes R, G, B, A in memory, as VK_FORMAT_R8G8B8A8_UNORM
pub const FOURCC_ABGR8888: u32 = 0x3432_4241;
/// DRM_FORMAT_XBGR8888 ("XB24"): the same without an alpha, as the compositor is given it (direct.rs)
pub const FOURCC_XBGR8888: u32 = 0x3432_4258;
pub const MODIFIER_LINEAR: u64 = 0;

/// sharing failed (or was turned off): the copy is used instead
pub static FAILED: AtomicBool = AtomicBool::new(false);
/// the shared images are set up for mpv to draw into
pub static SHARING: AtomicBool = AtomicBool::new(false);
/// mpv's OpenGL is drawn in software (see video::run_inner): it can't take dma-bufs
pub static SOFTWARE: AtomicBool = AtomicBool::new(false);
/// images the interface read in its last two frames (bit per image)
pub static READING: AtomicU32 = AtomicU32::new(0);

/// the layouts (DRM format modifiers) mpv's OpenGL can draw into, set once it's known what draws there
pub static LAYOUTS: OnceLock<Vec<u64>> = OnceLock::new();
/// the layouts the compositor can show (direct.rs; none: it's never given any)
pub static SHOWABLE: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// images the compositor has and hasn't given back (bit per image)
pub static HELD: AtomicU32 = AtomicU32::new(0);
/// OpenGL didn't take an image in a layout it had named: LINEAR from now on
static ONLY_LINEAR: AtomicBool = AtomicBool::new(false);
/// the images have to be made again, for that
static AGAIN: AtomicBool = AtomicBool::new(false);

/// OpenGL couldn't take an image with this layout; true if new ones, LINEAR, are on their way
pub fn refused(modifier: u64) -> bool {
    if modifier == MODIFIER_LINEAR || ONLY_LINEAR.swap(true, Ordering::Relaxed) {
        return false;
    }
    AGAIN.store(true, Ordering::Relaxed);
    crate::render::invalidate();
    true
}

/// whether the compositor can show an image with this layout
pub fn showable(modifier: u64) -> bool {
    SHOWABLE.lock().unwrap().contains(&modifier)
}

/// whether the images have to be made again (said once)
pub fn again() -> bool {
    AGAIN.swap(false, Ordering::Relaxed)
}

/// one image as OpenGL imports it
pub enum Plane {
    DmaBuf { fd: OwnedFd, modifier: u64, stride: u32, offset: u32 },
    Egl(EglImage),
}

/// an EGL image of one of the interface's OpenGL textures, on the EGL display `dpy`. Once it's imported,
/// the textures keep what they share (EGL_KHR_image_base: destroying it leaves its siblings be)
pub struct EglImage {
    pub dpy: *mut c_void,
    pub image: *mut c_void,
    destroy: DestroyImage,
}
// (handles that any thread may use)
unsafe impl Send for EglImage {}
impl Drop for EglImage {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.dpy, self.image) };
    }
}
type CreateImage = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const i32) -> *mut c_void;
type DestroyImage = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;

/// the interface's images for the video thread: `generation` changes when they're remade
pub struct Offer {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub planes: Vec<Plane>,
}
pub static OFFER: Mutex<Option<Offer>> = Mutex::new(None);

/// the newest finished image: (generation, which image, serial, its stamp)
pub static LATEST: Mutex<Option<(u64, usize, u64, Stamp)>> = Mutex::new(None);

/// what a drawn picture is of: the number of mpv's frame (a redraw keeps it; the subtitles
/// are found by it), and when mpv means it to be shown (its clock, ns; 0: a redraw)
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Stamp {
    pub frame: u64,
    pub target: i64,
}

pub fn fail(why: &str) {
    if !FAILED.swap(true, Ordering::Relaxed) {
        eprintln!("[mps] sharing the video's frames without copying didn't work ({why}): copying them through memory");
    }
}

/// how the video's frames reach the interface: "shared" (without copying) or "copied" (through
/// memory); None until it's known
pub fn how() -> Option<&'static str> {
    if FAILED.load(Ordering::Relaxed) {
        Some("copied")
    } else if SHARING.load(Ordering::Relaxed) {
        Some("shared")
    } else {
        None
    }
}

/// at start-up: MPS_VIDEO_SHARE=copy turns sharing off
pub fn configure() {
    if std::env::var("MPS_VIDEO_SHARE").is_ok_and(|v| v == "copy") {
        FAILED.store(true, Ordering::Relaxed);
        eprintln!("[mps] MPS_VIDEO_SHARE=copy: the video's frames are copied through memory");
    }
}

/// an image of `w` x `h` RGBA: the texture the interface samples, and what mpv's OpenGL imports
pub fn create(device: &wgpu::Device, w: u32, h: u32) -> Result<(wgpu::Texture, Plane), String> {
    if unsafe { device.as_hal::<wgpu::hal::api::Gles>() }.is_some() {
        create_gl(device, w, h)
    } else if SOFTWARE.load(Ordering::Relaxed) {
        Err("OpenGL is drawn in software".into())
    } else {
        create_vulkan(device, w, h)
    }
}

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

fn hal_desc(w: u32, h: u32) -> wgpu::hal::TextureDescriptor<'static> {
    wgpu::hal::TextureDescriptor {
        label: Some("mps shared video frame"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUses::RESOURCE,
        memory_flags: wgpu::hal::MemoryFlags::empty(),
        view_formats: vec![],
    }
}

/// a texture as wgpu knows it (one it made itself would be cleared before it's first read)
fn wrap<A: wgpu::hal::Api>(device: &wgpu::Device, texture: A::Texture, w: u32, h: u32) -> wgpu::Texture {
    let desc = wgpu::TextureDescriptor {
        label: Some("mps shared video frame"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };
    unsafe { device.create_texture_from_hal::<A>(texture, &desc, wgpu::TextureUses::UNINITIALIZED) }
}

/// Before OpenGL gets new images: puts them in the state they're read in, for good. A texture's first use would do it
/// otherwise, and by then the first frame is in it, which Vulkan may drop (from UNDEFINED, a layout transition keeps nothing)
pub fn settle<'a>(device: &wgpu::Device, queue: &wgpu::Queue, images: impl Iterator<Item = &'a wgpu::Texture>) {
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.transition_resources(std::iter::empty(), images.map(|texture| wgpu::TextureTransition { texture, selector: None, state: wgpu::TextureUses::RESOURCE }));
    queue.submit([encoder.finish()]);
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
}

/// a texture of the interface's OpenGL, and an EGL image of it
fn create_gl(device: &wgpu::Device, w: u32, h: u32) -> Result<(wgpu::Texture, Plane), String> {
    const EGL_GL_TEXTURE_2D_KHR: u32 = 0x30B1;
    const EGL_NONE: i32 = 0x3038;
    let hal = unsafe { device.as_hal::<wgpu::hal::api::Gles>() }.ok_or("not an OpenGL device")?;
    let context = hal.context();
    let egl = context.egl_instance().ok_or("no EGL")?;
    let dpy = context.raw_display().ok_or("no EGL display")?.as_ptr();
    let load = |name: &str| egl.get_proc_address(name).ok_or_else(|| format!("EGL has no {name}"));
    let create: CreateImage = unsafe { std::mem::transmute(load("eglCreateImageKHR")?) };
    let destroy: DestroyImage = unsafe { std::mem::transmute(load("eglDestroyImageKHR")?) };
    let gl = context.lock();
    let (texture, image) = unsafe {
        let t = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(t));
        gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w as i32, h as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, 0);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        gl.bind_texture(glow::TEXTURE_2D, None);
        let image = create(dpy, context.raw_context(), EGL_GL_TEXTURE_2D_KHR, t.0.get() as usize as *mut c_void, [EGL_NONE].as_ptr());
        if image.is_null() {
            gl.delete_texture(t);
            return Err("eglCreateImageKHR of a texture".into());
        }
        (t, image)
    };
    drop(gl);
    // (wgpu-hal owns the texture from here)
    let hal_tex = unsafe { hal.texture_from_raw(texture.0, &hal_desc(w, h), None) };
    drop(hal);
    Ok((wrap::<wgpu::hal::api::Gles>(device, hal_tex, w, h), Plane::Egl(EglImage { dpy, image, destroy })))
}

const VK_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

/// the layouts this device has for such an image, with their planes and what they can do
fn known(instance: &ash::Instance, phys: vk::PhysicalDevice) -> Vec<vk::DrmFormatModifierPropertiesEXT> {
    let mut count = vk::DrmFormatModifierPropertiesListEXT::default();
    unsafe { instance.get_physical_device_format_properties2(phys, VK_FORMAT, &mut vk::FormatProperties2::default().push_next(&mut count)) };
    let mut all = vec![vk::DrmFormatModifierPropertiesEXT::default(); count.drm_format_modifier_count as usize];
    let mut list = vk::DrmFormatModifierPropertiesListEXT::default().drm_format_modifier_properties(&mut all);
    unsafe { instance.get_physical_device_format_properties2(phys, VK_FORMAT, &mut vk::FormatProperties2::default().push_next(&mut list)) };
    all
}

/// The layouts for a shared image that this device can draw into and read, and mpv's OpenGL can draw into. Of one plane only:
/// with the card's compression, which has planes of its own, frames took it no less time
fn layouts(instance: &ash::Instance, phys: vk::PhysicalDevice, w: u32, h: u32) -> Vec<u64> {
    let theirs = LAYOUTS.get().map_or(&[][..], |l| &l[..]);
    if ONLY_LINEAR.load(Ordering::Relaxed) || theirs.is_empty() {
        return vec![MODIFIER_LINEAR];
    }
    let needed = vk::FormatFeatureFlags::SAMPLED_IMAGE | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR | vk::FormatFeatureFlags::COLOR_ATTACHMENT;
    let fits = |p: &vk::DrmFormatModifierPropertiesEXT| {
        if !p.drm_format_modifier_tiling_features.contains(needed) || p.drm_format_modifier_plane_count != 1 || !theirs.contains(&p.drm_format_modifier) {
            return false;
        }
        let mut modifier = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default().drm_format_modifier(p.drm_format_modifier).sharing_mode(vk::SharingMode::EXCLUSIVE);
        let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let info = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(VK_FORMAT)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(USAGE)
            .push_next(&mut modifier)
            .push_next(&mut external);
        let mut props = vk::ExternalImageFormatProperties::default();
        let mut out = vk::ImageFormatProperties2::default().push_next(&mut props);
        if unsafe { instance.get_physical_device_image_format_properties2(phys, &info, &mut out) }.is_err() {
            return false;
        }
        let most = out.image_format_properties.max_extent;
        w <= most.width && h <= most.height && props.external_memory_properties.external_memory_features.contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
    };
    let mut found: Vec<u64> = known(instance, phys).iter().filter(|p| fits(p)).map(|p| p.drm_format_modifier).collect();
    // (one the compositor can show too, if there is one: see direct.rs)
    if found.iter().any(|m| showable(*m)) {
        found.retain(|m| showable(*m));
    }
    if found.is_empty() {
        found.push(MODIFIER_LINEAR);
    }
    found
}

// (OpenGL draws into it: laid out as a render target too)
const USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(vk::ImageUsageFlags::SAMPLED.as_raw() | vk::ImageUsageFlags::COLOR_ATTACHMENT.as_raw());

/// a dma-buf
fn create_vulkan(device: &wgpu::Device, w: u32, h: u32) -> Result<(wgpu::Texture, Plane), String> {
    if !device.features().contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF) {
        return Err("the Vulkan driver has no dma-buf support".into());
    }
    let hal = unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() }.ok_or("not a Vulkan device")?;
    let raw = hal.raw_device().clone();
    let instance = hal.shared_instance().raw_instance();
    let phys = hal.raw_physical_device();
    let fd_fns = ash::khr::external_memory_fd::Device::new(instance, &raw);
    let modifier_fns = ash::ext::image_drm_format_modifier::Device::new(instance, &raw);

    let modifiers = layouts(instance, phys, w, h);
    let mut list = vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&modifiers);
    let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(VK_FORMAT)
        .extent(vk::Extent3D { width: w, height: h, depth: 1 })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(USAGE)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut external)
        .push_next(&mut list);
    let image = unsafe { raw.create_image(&info, None) }.map_err(|e| format!("vkCreateImage: {e}"))?;
    let cleanup_image = |raw: &ash::Device| unsafe { raw.destroy_image(image, None) };

    let req = unsafe { raw.get_image_memory_requirements(image) };
    let props = unsafe { instance.get_physical_device_memory_properties(phys) };
    let Some(index) = (0..props.memory_type_count).find(|i| {
        req.memory_type_bits & (1 << i) != 0 && props.memory_types[*i as usize].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
    }) else {
        cleanup_image(&raw);
        return Err("no device memory for a shared image".into());
    };
    let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
    let alloc = vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(index).push_next(&mut export).push_next(&mut dedicated);
    let memory = match unsafe { raw.allocate_memory(&alloc, None) } {
        Ok(m) => m,
        Err(e) => {
            cleanup_image(&raw);
            return Err(format!("vkAllocateMemory (exportable): {e}"));
        }
    };
    let free = |raw: &ash::Device| unsafe {
        raw.free_memory(memory, None);
        raw.destroy_image(image, None);
    };
    if let Err(e) = unsafe { raw.bind_image_memory(image, memory, 0) } {
        free(&raw);
        return Err(format!("vkBindImageMemory: {e}"));
    }
    // (the driver took the best of them for it: that's what OpenGL is told)
    let mut mp = vk::ImageDrmFormatModifierPropertiesEXT::default();
    if let Err(e) = unsafe { modifier_fns.get_image_drm_format_modifier_properties(image, &mut mp) } {
        free(&raw);
        return Err(format!("vkGetImageDrmFormatModifierPropertiesEXT: {e}"));
    }
    let modifier = mp.drm_format_modifier;
    let layout = unsafe { raw.get_image_subresource_layout(image, vk::ImageSubresource { aspect_mask: vk::ImageAspectFlags::MEMORY_PLANE_0_EXT, mip_level: 0, array_layer: 0 }) };
    let fd = match unsafe { fd_fns.get_memory_fd(&vk::MemoryGetFdInfoKHR::default().memory(memory).handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)) } {
        Ok(fd) => unsafe { OwnedFd::from_raw_fd(fd) },
        Err(e) => {
            free(&raw);
            return Err(format!("vkGetMemoryFdKHR (dma-buf): {e}"));
        }
    };

    // (wgpu-hal owns the image and its memory from here)
    let hal_tex = unsafe { hal.texture_from_raw(image, &hal_desc(w, h), None, wgpu::hal::vulkan::TextureMemory::Dedicated(memory)) };
    drop(hal);
    Ok((wrap::<wgpu::hal::api::Vulkan>(device, hal_tex, w, h), Plane::DmaBuf { fd, modifier, stride: layout.row_pitch as u32, offset: layout.offset as u32 }))
}

/// the image the video thread may draw into next: not the newest, and not one the
/// interface read in its last two frames, nor one the compositor has
pub fn free_image(latest: Option<usize>) -> Option<usize> {
    let reading = READING.load(Ordering::Acquire) | HELD.load(Ordering::Acquire);
    (0..IMAGES).find(|i| Some(*i) != latest && reading & (1 << i) == 0)
}
