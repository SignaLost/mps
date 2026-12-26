//! The video: mpv draws each frame with OpenGL (libmpv's render API: render.h,
//! render_gl.h) into an image shared with the interface layer, or, where the drivers can't
//! share, into a texture that's read back (see copy.rs, share.rs). The interface layer
//! puts it on screen with everything else, in one pass; with nothing else to show, the compositor
//! gets it as it is (direct.rs). The OpenGL context has no surface of its own. All mpv_render_*
//! calls happen on this thread, which never waits for the player core.

pub mod copy;
pub mod direct;
pub mod place;
pub mod share;
pub mod sync;

use crate::mpv::*;
use crate::render::scale::physical;
use crate::{Ptr, Shared, Stage};
use khronos_egl as egl;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// set by mpv's update callback (and by the window): something to do
static WAKE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
/// set once the render context exists (a file may be loaded from then on)
static READY: (Mutex<Option<bool>>, Condvar) = (Mutex::new(None), Condvar::new());
/// set when the window has to be drawn and committed again even without a new frame
/// (a configure: its acknowledgement and the new bounds only apply with a commit)
static REDRAW: AtomicBool = AtomicBool::new(false);
/// nothing shows of the video (the interface hides all of it): mpv only keeps time then. Whoever ends that asks for a `redraw`,
/// as the last frame that was drawn is an old one
pub static HIDDEN: AtomicBool = AtomicBool::new(false);

pub fn wake() {
    *WAKE.0.lock().unwrap() = true;
    WAKE.1.notify_one();
}
pub fn redraw() {
    REDRAW.store(true, Ordering::Relaxed);
    wake();
}
/// false if the video layer couldn't be set up
pub fn wait_ready() -> bool {
    let mut r = READY.0.lock().unwrap();
    while r.is_none() {
        r = READY.1.wait(r).unwrap();
    }
    r.unwrap()
}
fn set_ready(ok: bool) {
    *READY.0.lock().unwrap() = Some(ok);
    READY.1.notify_all();
}

/// mpv's update callback: no mpv calls in here, only waking the thread (render.h)
unsafe extern "C" fn on_update(_: *mut c_void) {
    wake();
}

type Egl = egl::DynamicInstance<egl::EGL1_5>;

/// mpv asks for OpenGL functions by name through this (render_gl.h)
unsafe extern "C" fn get_proc_address(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    let egl = &*(ctx as *const Egl);
    let name = CStr::from_ptr(name).to_str().unwrap_or("");
    egl.get_proc_address(name).map_or(std::ptr::null_mut(), |f| f as *mut c_void)
}

/// mpv's render context, freed when dropped (the OpenGL context it was made on must be current)
struct RenderContext(*mut mpv_render_context);
impl Drop for RenderContext {
    fn drop(&mut self) {
        unsafe { mpv_render_context_free(self.0) };
    }
}

/// GL_RENDERER of the current OpenGL context
fn renderer(egl: &Egl) -> Option<String> {
    const GL_RENDERER: u32 = 0x1F01;
    let f = egl.get_proc_address("glGetString")?;
    let get: unsafe extern "C" fn(u32) -> *const c_char = unsafe { std::mem::transmute(f) };
    let p = unsafe { get(GL_RENDERER) };
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

/// the layouts (DRM format modifiers) of shared images that OpenGL can draw into (EGL_EXT_image_dma_buf_import_modifiers)
fn layouts(egl: &Egl, dpy: *mut c_void) -> Vec<u64> {
    type Query = unsafe extern "C" fn(*mut c_void, i32, i32, *mut u64, *mut u32, *mut i32) -> u32;
    let Some(f) = egl.get_proc_address("eglQueryDmaBufModifiersEXT") else { return vec![] };
    let query: Query = unsafe { std::mem::transmute(f) };
    let format = crate::video::share::FOURCC_ABGR8888 as i32;
    let mut n = 0;
    if unsafe { query(dpy, format, 0, std::ptr::null_mut(), std::ptr::null_mut(), &mut n) } == 0 || n <= 0 {
        return vec![];
    }
    // (external only: to be read, never drawn into)
    let (mut all, mut external) = (vec![0u64; n as usize], vec![0u32; n as usize]);
    if unsafe { query(dpy, format, n, all.as_mut_ptr(), external.as_mut_ptr(), &mut n) } == 0 {
        return vec![];
    }
    all.into_iter().zip(external).take(n.max(0) as usize).filter(|(_, e)| *e == 0).map(|(m, _)| m).collect()
}

const EGL_PLATFORM_WAYLAND_KHR: egl::Enum = 0x31D8;

pub fn run(mpv: Handle, display: Ptr, shared: Arc<Shared>) {
    if let Err(e) = run_inner(mpv, display, &shared) {
        eprintln!("[mps] the video layer failed: {e}");
        set_ready(false);
    }
}

fn run_inner(mpv: Handle, display: Ptr, shared: &Shared) -> Result<(), String> {
    let size = |shared: &Shared| {
        let s = crate::render::scale::usable(shared.scale120.load(Ordering::Relaxed), shared.viewport.load(Ordering::Relaxed));
        let (w, h) = (shared.width.load(Ordering::Relaxed), shared.height.load(Ordering::Relaxed));
        (w, h, s, physical(w, s) as i32, physical(h, s) as i32)
    };
    let egl: Egl = unsafe { Egl::load_required() }.map_err(|e| format!("loading libEGL: {e:?}"))?;
    let dpy = unsafe { egl.get_platform_display(EGL_PLATFORM_WAYLAND_KHR, display.0, &[egl::ATTRIB_NONE]) }
        .map_err(|e| format!("eglGetPlatformDisplay: {e}"))?;
    egl.initialize(dpy).map_err(|e| format!("eglInitialize: {e}"))?;
    egl.bind_api(egl::OPENGL_API).map_err(|e| format!("eglBindAPI(OpenGL): {e}"))?;
    let config = egl
        .choose_first_config(
            dpy,
            &[
                egl::RENDERABLE_TYPE, egl::OPENGL_BIT,
                // (alpha: mpv's bars go see-through when layers are placed under the video)
                egl::RED_SIZE, 8, egl::GREEN_SIZE, 8, egl::BLUE_SIZE, 8, egl::ALPHA_SIZE, 8,
                egl::NONE,
            ],
        )
        .map_err(|e| format!("eglChooseConfig: {e}"))?
        .ok_or("no suitable EGL config")?;
    let context = egl
        .create_context(
            dpy,
            config,
            None,
            &[
                egl::CONTEXT_MAJOR_VERSION, 3, egl::CONTEXT_MINOR_VERSION, 3,
                egl::CONTEXT_OPENGL_PROFILE_MASK, egl::CONTEXT_OPENGL_CORE_PROFILE_BIT,
                egl::NONE,
            ],
        )
        .map_err(|e| format!("eglCreateContext (OpenGL 3.3 core): {e}"))?;
    // (no surface: mpv draws into textures, EGL_KHR_surfaceless_context)
    egl.make_current(dpy, None, None, Some(context)).map_err(|e| format!("eglMakeCurrent (no surface): {e}"))?;

    // OpenGL drawn in software (Mesa's llvmpipe and softpipe, also under zink on lavapipe: their renderer
    // strings, lp_screen.c, sp_screen.c, zink_screen.c): importing the shared images crashed it
    // ("dmabuf import failed to mmap"), and with the Wayland display mpv's VA-API set-up crashed inside
    // mpv_render_context_create (libva-wayland, a VM without a render node). So no dma-bufs (share.rs), and no display.
    let software = renderer(&egl).filter(|r| {
        let r = r.to_lowercase();
        r.contains("llvmpipe") || r.contains("softpipe")
    });
    if let Some(r) = &software {
        crate::video::share::SOFTWARE.store(true, Ordering::Relaxed);
        eprintln!("[mps] mpv's OpenGL is drawn in software ({r}): it isn't given the Wayland display (no hardware decoding)");
    }
    let software = software.is_some();
    let _ = crate::video::share::LAYOUTS.set(if software { vec![] } else { layouts(&egl, dpy.as_ptr()) });

    // ---- mpv's render context on this OpenGL context, once plugins had their say in mpv's options
    shared.wait_for(Stage::Loaded);
    let api = c"opengl";
    let mut gl_init = mpv_opengl_init_params { get_proc_address: Some(get_proc_address), get_proc_address_ctx: &egl as *const Egl as *mut c_void };
    let mut advanced: c_int = 1;
    let mut rctx: *mut mpv_render_context = std::ptr::null_mut();
    // the Wayland display lets mpv set up hardware decoding (render_gl.h);
    // MPS_NO_WL_DISPLAY=1 leaves it out (the entry is then the API type again)
    let no_wl = std::env::var_os("MPS_NO_WL_DISPLAY").is_some() || software;
    let wl_param = || {
        if no_wl {
            mpv_render_param { type_: MPV_RENDER_PARAM_API_TYPE, data: api.as_ptr() as *mut c_void }
        } else {
            mpv_render_param { type_: MPV_RENDER_PARAM_WL_DISPLAY, data: display.0 }
        }
    };
    // the gpu-next renderer where libmpv has the choice (API 2.7+, mpv 0.43+)
    let has_choice = unsafe { mpv_client_api_version() } >= ((2 << 16) | 7);
    let mut renderer = "gpu";
    let mut r = -1;
    if has_choice {
        let next = c"gpu-next";
        let mut params = [
            mpv_render_param { type_: MPV_RENDER_PARAM_API_TYPE, data: api.as_ptr() as *mut c_void },
            mpv_render_param { type_: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS, data: &mut gl_init as *mut _ as *mut c_void },
            wl_param(),
            mpv_render_param { type_: MPV_RENDER_PARAM_ADVANCED_CONTROL, data: &mut advanced as *mut _ as *mut c_void },
            mpv_render_param { type_: MPV_RENDER_PARAM_RENDERER, data: next.as_ptr() as *mut c_void },
            mpv_render_param { type_: MPV_RENDER_PARAM_INVALID, data: std::ptr::null_mut() },
        ];
        r = unsafe { mpv_render_context_create(&mut rctx, mpv.0, params.as_mut_ptr()) };
        if r >= 0 {
            renderer = "gpu-next";
        }
    }
    if r < 0 {
        let mut params = [
            mpv_render_param { type_: MPV_RENDER_PARAM_API_TYPE, data: api.as_ptr() as *mut c_void },
            mpv_render_param { type_: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS, data: &mut gl_init as *mut _ as *mut c_void },
            wl_param(),
            mpv_render_param { type_: MPV_RENDER_PARAM_ADVANCED_CONTROL, data: &mut advanced as *mut _ as *mut c_void },
            mpv_render_param { type_: MPV_RENDER_PARAM_INVALID, data: std::ptr::null_mut() },
        ];
        r = unsafe { mpv_render_context_create(&mut rctx, mpv.0, params.as_mut_ptr()) };
    }
    if r < 0 {
        return Err(format!("mpv_render_context_create: {}", err(r)));
    }
    // (freed on every way out, while this thread's OpenGL context is current: render.h)
    let owner = RenderContext(rctx);
    unsafe { mpv_render_context_set_update_callback(rctx, Some(on_update), std::ptr::null_mut()) };

    // (the half-size copy of frames for the interface layer, while it wants one)
    let copier = match crate::video::copy::Copier::new(dpy.as_ptr(), |n| {
        let c = std::ffi::CString::new(n).unwrap();
        unsafe { get_proc_address(&egl as *const Egl as *mut c_void, c.as_ptr()) as *const c_void }
    }) {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("[mps] the interface can't get the video's frames: {e}");
            None
        }
    };
    let stats = std::env::var_os("MPS_STATS").is_some();
    let (mut frames, mut worst, mut since) = (0u32, Duration::ZERO, Instant::now());
    let mut first = true;
    let mut number = 0u64;
    let Some(mut copier) = copier else {
        return Err("no way to hand the video's frames to the interface".into());
    };
    shared.wait_for(Stage::Configured);
    let (mut lw, mut lh, mut s120, mut w, mut h) = size(shared);
    println!("[mps] video layer: mpv's {renderer} renderer on OpenGL, {w}x{h} (scale {:.2})", s120 as f64 / 120.0);
    // (only now may files be loaded)
    set_ready(true);
    // Runs until the player has shut down: it has to keep being served while it stops.
    while !shared.player_gone.load(Ordering::Relaxed) {
        {
            let mut flag = WAKE.0.lock().unwrap();
            if !*flag {
                // (a frame for the interface on its way: look again soon)
                let wait = if copier.pending() { 1 } else { 100 };
                flag = WAKE.1.wait_timeout(flag, Duration::from_millis(wait)).unwrap().0;
            }
            *flag = false;
        }
        let (nlw, nlh, ns, nw, nh) = size(shared);
        let resized = (nlw, nlh, ns) != (lw, lh, s120);
        if resized {
            (lw, lh, s120, w, h) = (nlw, nlh, ns, nw, nh);
        }
        // (with ADVANCED_CONTROL this must be called after every update callback)
        let flags = unsafe { mpv_render_context_update(rctx) };
        let new_frame = flags & MPV_RENDER_UPDATE_FRAME != 0;
        let forced = REDRAW.swap(false, Ordering::Relaxed);
        copier.collect_any();
        if !(new_frame || resized || first || forced) {
            continue;
        }
        // when this frame is meant to be on screen (mpv's clock in nanoseconds: vo.h, though
        // render.h says microseconds; 0: a redraw)
        let mut info = mpv_render_frame_info::default();
        unsafe { mpv_render_context_get_info(rctx, mpv_render_param { type_: MPV_RENDER_PARAM_NEXT_FRAME_INFO, data: &mut info as *mut _ as *mut c_void }) };
        let target = if new_frame { info.target_time } else { 0 };
        if new_frame {
            number += 1;
            crate::subs::frame(number);
        }
        if HIDDEN.load(Ordering::Relaxed) && !(resized || first || forced) {
            // (it waits for the frame's time all the same: vo_libmpv.c)
            let mut skip: c_int = 1;
            let mut params = [mpv_render_param { type_: MPV_RENDER_PARAM_SKIP_RENDERING, data: &mut skip as *mut _ as *mut c_void }, mpv_render_param { type_: MPV_RENDER_PARAM_INVALID, data: std::ptr::null_mut() }];
            unsafe { mpv_render_context_render(rctx, params.as_mut_ptr()) };
            continue;
        }
        first = false;
        let t0 = Instant::now();
        // into a shared image, or our own texture that's read back
        let (target_fbo, tw, th) = copier.target(w, h);
        let mut fbo = mpv_opengl_fbo { fbo: target_fbo as c_int, w: tw, h: th, internal_format: 0 };
        // (not flipped: row 0 of the image is its top, as Vulkan reads it)
        let mut flip: c_int = 0;
        let mut params = [
            mpv_render_param { type_: MPV_RENDER_PARAM_OPENGL_FBO, data: &mut fbo as *mut _ as *mut c_void },
            mpv_render_param { type_: MPV_RENDER_PARAM_FLIP_Y, data: &mut flip as *mut _ as *mut c_void },
            mpv_render_param { type_: MPV_RENDER_PARAM_INVALID, data: std::ptr::null_mut() },
        ];
        let r = unsafe { mpv_render_context_render(rctx, params.as_mut_ptr()) };
        if r < 0 {
            eprintln!("[mps] mpv_render_context_render: {}", err(r));
        }
        copier.finish(crate::video::share::Stamp { frame: number, target });
        if stats {
            frames += new_frame as u32;
            worst = worst.max(t0.elapsed());
            if since.elapsed() >= Duration::from_secs(2) {
                println!(
                    "[mps] video: {:.1} frames/s at {w}x{h}, slowest draw {:.1} ms (mpv's wait for the frame's time included)",
                    frames as f64 / since.elapsed().as_secs_f64(),
                    worst.as_secs_f64() * 1000.0
                );
                (frames, worst, since) = (0, Duration::ZERO, Instant::now());
            }
        }
    }

    // (the render context goes before the player does, and before the OpenGL context: render.h)
    drop(owner);
    let _ = egl.make_current(dpy, None, None, None);
    let _ = egl.destroy_context(dpy, context);
    Ok(())
}
