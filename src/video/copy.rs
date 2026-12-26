//! Handing mpv's frames to the interface layer: into the images
//! shared with it (see share.rs), or, where the drivers can't share, into a texture of
//! our own that's read into one of two pixel buffers without waiting (glReadPixels into a
//! PBO, with a fence) and uploaded by the interface. Either way a frame is handed over once
//! OpenGL has finished it, with the time mpv meant it to be shown.

use crate::video::share::{Plane, Stamp};
use std::ffi::c_void;
use std::os::fd::AsRawFd;
use std::sync::Mutex;

/// the latest copy: premultiplied RGBA, rows top to bottom; `serial` counts frames;
/// `target`: when mpv meant it to be shown (mpv's clock, nanoseconds; 0: a redraw)
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub serial: u64,
    pub target: Stamp,
}
pub static LATEST: Mutex<Option<Frame>> = Mutex::new(None);

const FRAMEBUFFER: u32 = 0x8D40;
const READ_FRAMEBUFFER: u32 = 0x8CA8;
const COLOR_ATTACHMENT0: u32 = 0x8CE0;
const TEXTURE_2D: u32 = 0x0DE1;
const RGBA8: i32 = 0x8058;
const RGBA: u32 = 0x1908;
const UNSIGNED_BYTE: u32 = 0x1401;
const LINEAR: u32 = 0x2601;
const TEXTURE_MIN_FILTER: u32 = 0x2801;
const TEXTURE_MAG_FILTER: u32 = 0x2800;
const PIXEL_PACK_BUFFER: u32 = 0x88EB;
const STREAM_READ: u32 = 0x88E1;
const MAP_READ_BIT: u32 = 0x0001;
const PACK_ALIGNMENT: u32 = 0x0D05;
const SYNC_GPU_COMMANDS_COMPLETE: u32 = 0x9117;
const ALREADY_SIGNALED: u32 = 0x911A;
const CONDITION_SATISFIED: u32 = 0x911C;
const FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;

#[allow(non_snake_case)]
struct Gl {
    GenFramebuffers: unsafe extern "C" fn(i32, *mut u32),
    BindFramebuffer: unsafe extern "C" fn(u32, u32),
    FramebufferTexture2D: unsafe extern "C" fn(u32, u32, u32, u32, i32),
    GenTextures: unsafe extern "C" fn(i32, *mut u32),
    BindTexture: unsafe extern "C" fn(u32, u32),
    TexImage2D: unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void),
    TexParameteri: unsafe extern "C" fn(u32, u32, i32),
    GenBuffers: unsafe extern "C" fn(i32, *mut u32),
    BindBuffer: unsafe extern "C" fn(u32, u32),
    BufferData: unsafe extern "C" fn(u32, isize, *const c_void, u32),
    ReadPixels: unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void),
    PixelStorei: unsafe extern "C" fn(u32, i32),
    MapBufferRange: unsafe extern "C" fn(u32, isize, isize, u32) -> *mut c_void,
    UnmapBuffer: unsafe extern "C" fn(u32) -> u8,
    FenceSync: unsafe extern "C" fn(u32, u32) -> *mut c_void,
    Flush: unsafe extern "C" fn(),
    ClientWaitSync: unsafe extern "C" fn(*mut c_void, u32, u64) -> u32,
    DeleteSync: unsafe extern "C" fn(*mut c_void),
    CheckFramebufferStatus: unsafe extern "C" fn(u32) -> u32,
    DeleteTextures: unsafe extern "C" fn(i32, *const u32),
    DeleteFramebuffers: unsafe extern "C" fn(i32, *const u32),
    EGLImageTargetTexture2DOES: unsafe extern "C" fn(u32, *mut c_void),
    CreateImageKHR: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const i32) -> *mut c_void,
    DestroyImageKHR: unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32,
}

/// the interface's shared images, imported into OpenGL (see share.rs)
struct Shared {
    generation: u64,
    size: (u32, u32),
    /// EGL image (null: not ours to destroy), texture and framebuffer for each
    images: Vec<(*mut c_void, u32, u32)>,
    /// being drawn: its fence, which image, and the frame's target time
    pending: Option<(*mut c_void, usize, Stamp)>,
    /// the image mpv is drawing into now
    current: Option<usize>,
    /// the newest finished image
    latest: Option<usize>,
}

struct Slot {
    pbo: u32,
    /// in flight: its fence, the copy's size, and the frame's target time
    pending: Option<(*mut c_void, u32, u32, Stamp)>,
}

pub struct Copier {
    gl: Gl,
    fbo: u32,
    tex: u32,
    size: (u32, u32),
    slots: [Slot; 2],
    next: usize,
    serial: u64,
    /// the EGL display (for importing shared images)
    dpy: *mut c_void,
    shared: Option<Shared>,
}

impl Copier {
    /// `load` finds an OpenGL function by name (the context must be current)
    pub fn new(dpy: *mut c_void, load: impl Fn(&str) -> *const c_void) -> Result<Copier, String> {
        macro_rules! f {
            ($name:literal) => {{
                let p = load($name);
                if p.is_null() {
                    return Err(format!("OpenGL has no {}", $name));
                }
                // (to the type of the field it's for)
                #[allow(clippy::missing_transmute_annotations)]
                let f = unsafe { std::mem::transmute::<*const c_void, _>(p) };
                f
            }};
        }
        let gl = Gl {
            GenFramebuffers: f!("glGenFramebuffers"),
            BindFramebuffer: f!("glBindFramebuffer"),
            FramebufferTexture2D: f!("glFramebufferTexture2D"),
            GenTextures: f!("glGenTextures"),
            BindTexture: f!("glBindTexture"),
            TexImage2D: f!("glTexImage2D"),
            TexParameteri: f!("glTexParameteri"),
            GenBuffers: f!("glGenBuffers"),
            BindBuffer: f!("glBindBuffer"),
            BufferData: f!("glBufferData"),
            ReadPixels: f!("glReadPixels"),
            PixelStorei: f!("glPixelStorei"),
            MapBufferRange: f!("glMapBufferRange"),
            UnmapBuffer: f!("glUnmapBuffer"),
            FenceSync: f!("glFenceSync"),
            Flush: f!("glFlush"),
            ClientWaitSync: f!("glClientWaitSync"),
            DeleteSync: f!("glDeleteSync"),
            CheckFramebufferStatus: f!("glCheckFramebufferStatus"),
            DeleteTextures: f!("glDeleteTextures"),
            DeleteFramebuffers: f!("glDeleteFramebuffers"),
            EGLImageTargetTexture2DOES: f!("glEGLImageTargetTexture2DOES"),
            CreateImageKHR: f!("eglCreateImageKHR"),
            DestroyImageKHR: f!("eglDestroyImageKHR"),
        };
        let (mut fbo, mut tex, mut pbos) = (0u32, 0u32, [0u32; 2]);
        unsafe {
            (gl.GenFramebuffers)(1, &mut fbo);
            (gl.GenTextures)(1, &mut tex);
            (gl.GenBuffers)(2, pbos.as_mut_ptr());
        }
        Ok(Copier {
            gl,
            fbo,
            tex,
            size: (0, 0),
            slots: [Slot { pbo: pbos[0], pending: None }, Slot { pbo: pbos[1], pending: None }],
            next: 0,
            serial: 0,
            dpy,
            shared: None,
        })
    }

    /// whether a frame is on its way (the video thread then checks back soon)
    pub fn pending(&self) -> bool {
        self.slots.iter().any(|s| s.pending.is_some()) || self.shared.as_ref().is_some_and(|s| s.pending.is_some())
    }

    fn drop_shared(&mut self) {
        let Some(sh) = self.shared.take() else { return };
        let gl = &self.gl;
        unsafe {
            if let Some((fence, _, _)) = sh.pending {
                (gl.DeleteSync)(fence);
            }
            for (img, tex, fbo) in sh.images {
                (gl.DeleteFramebuffers)(1, &fbo);
                (gl.DeleteTextures)(1, &tex);
                if !img.is_null() {
                    (gl.DestroyImageKHR)(self.dpy, img);
                }
            }
        }
    }

    /// an EGL image of a dma-buf (null: it didn't work)
    fn import(&self, fd: i32, modifier: u64, stride: u32, offset: u32, w: u32, h: u32) -> *mut c_void {
        const EGL_WIDTH: i32 = 0x3057;
        const EGL_HEIGHT: i32 = 0x3056;
        const EGL_LINUX_DRM_FOURCC_EXT: i32 = 0x3271;
        const EGL_DMA_BUF_PLANE0_FD_EXT: i32 = 0x3272;
        const EGL_DMA_BUF_PLANE0_OFFSET_EXT: i32 = 0x3273;
        const EGL_DMA_BUF_PLANE0_PITCH_EXT: i32 = 0x3274;
        const EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT: i32 = 0x3443;
        const EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT: i32 = 0x3444;
        const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
        const EGL_NONE: i32 = 0x3038;
        let attrs = [
            EGL_WIDTH, w as i32,
            EGL_HEIGHT, h as i32,
            EGL_LINUX_DRM_FOURCC_EXT, crate::video::share::FOURCC_ABGR8888 as i32,
            EGL_DMA_BUF_PLANE0_FD_EXT, fd,
            EGL_DMA_BUF_PLANE0_OFFSET_EXT, offset as i32,
            EGL_DMA_BUF_PLANE0_PITCH_EXT, stride as i32,
            EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT, (modifier & 0xffff_ffff) as i32,
            EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT, (modifier >> 32) as i32,
            EGL_NONE,
        ];
        unsafe { (self.gl.CreateImageKHR)(self.dpy, std::ptr::null_mut(), EGL_LINUX_DMA_BUF_EXT, std::ptr::null_mut(), attrs.as_ptr()) }
    }

    /// takes up the interface's shared images when it offers new ones; true while
    /// frames go to them (false: the half-size copy is used)
    pub fn shared_ready(&mut self) -> bool {
        use std::sync::atomic::Ordering;
        if crate::video::share::FAILED.load(Ordering::Relaxed) {
            self.drop_shared();
            return false;
        }
        let mut offer = crate::video::share::OFFER.lock().unwrap();
        let Some(o) = offer.as_ref() else { return self.shared.is_some() };
        if self.shared.as_ref().is_some_and(|s| s.generation == o.generation) {
            return true;
        }
        let (generation, w, h) = (o.generation, o.width, o.height);
        self.drop_shared();
        let gl = &self.gl;
        let mut images: Vec<(*mut c_void, u32, u32)> = vec![];
        for plane in &o.planes {
            // (the interface's own image, or one made of its dma-buf)
            let (img, own) = match plane {
                Plane::Egl(e) if e.dpy == self.dpy => (e.image, false),
                Plane::DmaBuf { fd, modifier, stride, offset } if !crate::video::share::SOFTWARE.load(Ordering::Relaxed) => (self.import(fd.as_raw_fd(), *modifier, *stride, *offset, w, h), true),
                _ => (std::ptr::null_mut(), false),
            };
            if img.is_null() {
                for (img, tex, fbo) in images {
                    unsafe {
                        (gl.DeleteFramebuffers)(1, &fbo);
                        (gl.DeleteTextures)(1, &tex);
                        if !img.is_null() {
                            (gl.DestroyImageKHR)(self.dpy, img);
                        }
                    }
                }
                if matches!(plane, Plane::DmaBuf { modifier, .. } if crate::video::share::refused(*modifier)) {
                    *offer = None;
                } else {
                    crate::video::share::fail("OpenGL couldn't import the shared image");
                }
                return false;
            }
            let (mut tex, mut fbo) = (0u32, 0u32);
            let complete = unsafe {
                (gl.GenTextures)(1, &mut tex);
                (gl.BindTexture)(TEXTURE_2D, tex);
                (gl.EGLImageTargetTexture2DOES)(TEXTURE_2D, img);
                (gl.BindTexture)(TEXTURE_2D, 0);
                (gl.GenFramebuffers)(1, &mut fbo);
                (gl.BindFramebuffer)(FRAMEBUFFER, fbo);
                (gl.FramebufferTexture2D)(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, tex, 0);
                let st = (gl.CheckFramebufferStatus)(FRAMEBUFFER);
                (gl.BindFramebuffer)(FRAMEBUFFER, 0);
                st == FRAMEBUFFER_COMPLETE
            };
            images.push((if own { img } else { std::ptr::null_mut() }, tex, fbo));
            if !complete {
                if matches!(plane, Plane::DmaBuf { modifier, .. } if crate::video::share::refused(*modifier)) {
                    *offer = None;
                } else {
                    crate::video::share::fail("OpenGL can't draw into the shared image");
                }
                self.shared = Some(Shared { generation, size: (w, h), images, pending: None, current: None, latest: None });
                self.drop_shared();
                return false;
            }
        }
        if self.shared.is_none() {
            eprintln!("[mps] the interface shares the video's frames without copying ({w}x{h})");
        }
        crate::video::share::SHARING.store(true, Ordering::Relaxed);
        self.shared = Some(Shared { generation, size: (w, h), images, pending: None, current: None, latest: None });
        true
    }

    /// hands over frames OpenGL has finished (shared or copied)
    pub fn collect_any(&mut self) {
        self.shared_ready();
        self.collect_shared();
        self.collect();
    }

    /// where mpv draws the next frame: a framebuffer and its size (a free shared image, or
    /// our own texture of the window's size, `w` x `h`)
    pub fn target(&mut self, w: i32, h: i32) -> (u32, i32, i32) {
        if self.shared_ready() {
            // (the last frame still on its way: wait for it, briefly)
            if let Some((fence, _, _)) = self.shared.as_ref().unwrap().pending {
                unsafe { (self.gl.ClientWaitSync)(fence, 0, 20_000_000) };
                self.collect_shared();
            }
            let sh = self.shared.as_mut().unwrap();
            if let Some(i) = crate::video::share::free_image(sh.latest) {
                sh.current = Some(i);
                return (sh.images[i].2, sh.size.0 as i32, sh.size.1 as i32);
            }
            sh.current = None;
        }
        // (the last copy still on its way: wait for it, briefly. mpv's next draw blocks until
        // that frame's time, which would hold this one back for a whole video frame)
        let mut waited = false;
        for slot in &self.slots {
            if let Some((fence, _, _, _)) = slot.pending {
                unsafe { (self.gl.ClientWaitSync)(fence, 0, 20_000_000) };
                waited = true;
            }
        }
        if waited {
            self.collect();
        }
        let (cw, ch) = (w.max(1) as u32, h.max(1) as u32);
        if self.size != (cw, ch) {
            let gl = &self.gl;
            unsafe {
                (gl.BindTexture)(TEXTURE_2D, self.tex);
                (gl.TexImage2D)(TEXTURE_2D, 0, RGBA8, cw as i32, ch as i32, 0, RGBA, UNSIGNED_BYTE, std::ptr::null());
                (gl.TexParameteri)(TEXTURE_2D, TEXTURE_MIN_FILTER, LINEAR as i32);
                (gl.TexParameteri)(TEXTURE_2D, TEXTURE_MAG_FILTER, LINEAR as i32);
                (gl.BindTexture)(TEXTURE_2D, 0);
                (gl.BindFramebuffer)(FRAMEBUFFER, self.fbo);
                (gl.FramebufferTexture2D)(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, self.tex, 0);
                (gl.BindFramebuffer)(FRAMEBUFFER, 0);
                for s in &self.slots {
                    (gl.BindBuffer)(PIXEL_PACK_BUFFER, s.pbo);
                    (gl.BufferData)(PIXEL_PACK_BUFFER, (cw * ch * 4) as isize, std::ptr::null(), STREAM_READ);
                }
                (gl.BindBuffer)(PIXEL_PACK_BUFFER, 0);
            }
            self.size = (cw, ch);
        }
        (self.fbo, cw as i32, ch as i32)
    }

    /// after mpv drew into what `target` gave: the frame goes on its way (a fence, and
    /// for our own texture a read into a pixel buffer); `target_time` from mpv's frame info
    pub fn finish(&mut self, target_time: Stamp) {
        let gl = &self.gl;
        if let Some(sh) = self.shared.as_mut() {
            if let Some(i) = sh.current.take() {
                unsafe {
                    let fence = (gl.FenceSync)(SYNC_GPU_COMMANDS_COMPLETE, 0);
                    (gl.Flush)();
                    sh.pending = Some((fence, i, target_time));
                }
                return;
            }
        }
        let k = self.next;
        if let Some((fence, _, _, _)) = self.slots[k].pending.take() {
            // (both still in flight: the older is dropped)
            unsafe { (gl.DeleteSync)(fence) };
        }
        let (cw, ch) = self.size;
        unsafe {
            (gl.BindFramebuffer)(READ_FRAMEBUFFER, self.fbo);
            (gl.BindBuffer)(PIXEL_PACK_BUFFER, self.slots[k].pbo);
            (gl.PixelStorei)(PACK_ALIGNMENT, 1);
            (gl.ReadPixels)(0, 0, cw as i32, ch as i32, RGBA, UNSIGNED_BYTE, std::ptr::null_mut());
            (gl.BindBuffer)(PIXEL_PACK_BUFFER, 0);
            (gl.BindFramebuffer)(FRAMEBUFFER, 0);
            let fence = (gl.FenceSync)(SYNC_GPU_COMMANDS_COMPLETE, 0);
            (gl.Flush)();
            self.slots[k].pending = Some((fence, cw, ch, target_time));
        }
        self.next = 1 - self.next;
    }

    /// hands over a shared image OpenGL has finished
    fn collect_shared(&mut self) {
        let gl = &self.gl;
        let Some(sh) = self.shared.as_mut() else { return };
        let Some((fence, i, target)) = sh.pending else { return };
        let r = unsafe { (gl.ClientWaitSync)(fence, 0, 0) };
        if r != ALREADY_SIGNALED && r != CONDITION_SATISFIED {
            return;
        }
        unsafe { (gl.DeleteSync)(fence) };
        sh.pending = None;
        sh.latest = Some(i);
        self.serial += 1;
        *crate::video::share::LATEST.lock().unwrap() = Some((sh.generation, i, self.serial, target));
        crate::render::video_frame(target.target != 0);
    }

    /// takes copies that have finished and hands the newest over
    fn collect(&mut self) {
        let gl = &self.gl;
        let mut got = None;
        for slot in &mut self.slots {
            let Some((fence, w, h, target)) = slot.pending else { continue };
            let r = unsafe { (gl.ClientWaitSync)(fence, 0, 0) };
            if r != ALREADY_SIGNALED && r != CONDITION_SATISFIED {
                continue;
            }
            unsafe { (gl.DeleteSync)(fence) };
            slot.pending = None;
            let len = (w * h * 4) as usize;
            unsafe {
                (gl.BindBuffer)(PIXEL_PACK_BUFFER, slot.pbo);
                let p = (gl.MapBufferRange)(PIXEL_PACK_BUFFER, 0, len as isize, MAP_READ_BIT);
                if !p.is_null() {
                    let data = std::slice::from_raw_parts(p as *const u8, len).to_vec();
                    if got.as_ref().is_none_or(|g: &(u32, u32, Vec<u8>, Stamp)| target >= g.3) {
                        got = Some((w, h, data, target));
                    }
                }
                (gl.UnmapBuffer)(PIXEL_PACK_BUFFER);
                (gl.BindBuffer)(PIXEL_PACK_BUFFER, 0);
            }
        }
        let Some((width, height, rgba, target)) = got else { return };
        self.serial += 1;
        *LATEST.lock().unwrap() = Some(Frame { width, height, rgba, serial: self.serial, target });
        crate::render::video_frame(target.target != 0);
    }

}
