//! The drawing thread: one picture per refresh on the window's own surface (wgpu and Vello, on Vulkan or OpenGL: card.rs), paced
//! by the compositor's frame callbacks: the background, the layers under the video, the video, the layers over it.
//!
//! The app has no interface of its own: this draws what plugins build with `shell.ui` (the display list in
//! `crate::ui`), and leaves the window see-through where they draw nothing. It draws when the list changes, and every frame while something in
//! it animates. MPS_TEST_LAYER=1 adds moving test shapes.

pub mod card;
mod gl;
pub mod scale;

use crate::host::trust::permission::INPUT_BLOCKED;
use crate::render::scale::{physical, SurfaceScale};
use crate::ui::draw::replay::Made;
use crate::video::direct::Direct;
use crate::{Ptr, Shared, Stage};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use vello_common::kurbo::Rect;
use crate::ui::draw::canvas::Canvas;
use vello_gpu::{RenderTargetConfig, Renderer};

/// what the layer is waiting for
#[derive(Default)]
struct Signal {
    /// the compositor showed the last frame (a wl_surface.frame callback)
    frame_done: bool,
    /// something changed that needs a new frame (size, scale, quitting)
    dirty: bool,
    /// a new video frame for what reads the video: drawn at once, without waiting for
    /// the compositor's frame callback (so it lands as close to the video as it can)
    video: bool,
    /// something other than the video or the interface: there has to be a picture, even if it's the same
    other: bool,
    /// something changed that can go with the video's next frame, or at this time if there's none
    soon: Option<Instant>,
    last_video: Option<Instant>,
    /// how many frames of the video there were
    frames: u64,
}
/// how long a picture waits for the video, after nothing showed of it (mpv may be waiting for its next frame's time)
const UNHIDING: Duration = Duration::from_millis(60);
/// how long a change waits for the video's next frame
const WITH_VIDEO: Duration = Duration::from_millis(50);
/// how long the window waits for the first file before it appears without it (see `Shared::may_show`)
const PATIENCE: Duration = Duration::from_secs(1);

static SIGNAL: (Mutex<Signal>, Condvar) = (Mutex::new(Signal { frame_done: true, dirty: true, video: false, other: true, soon: None, last_video: None, frames: 0 }), Condvar::new());

pub fn frame_done() {
    SIGNAL.0.lock().unwrap().frame_done = true;
    SIGNAL.1.notify_one();
}
/// the interface has another display list
pub fn interface_changed() {
    SIGNAL.0.lock().unwrap().dirty = true;
    SIGNAL.1.notify_one();
}
pub fn invalidate() {
    let mut s = SIGNAL.0.lock().unwrap();
    (s.dirty, s.other) = (true, true);
    drop(s);
    SIGNAL.1.notify_one();
}
/// what changed only follows the playing position: while the video plays, it's drawn with the next frame, rather than
/// everything once for the frame and once more for the clock
pub fn invalidate_with_video() {
    let mut s = SIGNAL.0.lock().unwrap();
    if s.last_video.is_some_and(|t| t.elapsed() < WITH_VIDEO * 2) {
        s.soon.get_or_insert_with(|| Instant::now() + WITH_VIDEO);
    } else {
        s.dirty = true;
    }
    SIGNAL.1.notify_one();
}
/// a video frame is ready for the interface (see video::copy, video::share): the next one, or only the same again, as
/// for another size of the window. That one has no time to keep, and is drawn when the compositor is ready for a picture
pub fn video_frame(next: bool) {
    let mut s = SIGNAL.0.lock().unwrap();
    s.dirty = true;
    s.frames += 1;
    if next {
        s.video = true;
        s.last_video = Some(Instant::now());
    }
    SIGNAL.1.notify_one();
}

/// asks for a frame callback with the commit that's next, which goes with this many changes of the
/// window's size (`Shared::placed`)
pub type AskFrame = Box<dyn Fn(u64) + Send>;
/// asks the compositor when the next commit reaches the screen (presentation-time), for a
/// frame with a new video frame in it: mpv's target time for it (nanoseconds)
pub type AskPresented = Box<dyn Fn(i64) + Send>;

/// sizes are on their way, or plugins want to hear of frames: tells the host when the next one
/// is due, how long one takes, and whether the last was shown (a hidden window's aren't)
pub type AskSizes = Box<dyn Fn(Instant, Duration, bool) + Send>;

/// tells the host that a shader element was turned off, and why
pub type ReportStop = Box<dyn Fn(u64, String) + Send>;

/// waits a moment for the interface to be laid out for a window of another size: a picture with the one before would have
/// everything at the right and the bottom in the wrong place
fn laid_out(size: (u32, u32), at_most: Duration) {
    let until = Instant::now() + at_most;
    let ready = || crate::ui::FRAME.lock().unwrap().as_ref().is_none_or(|f| f.window == (size.0 as f32, size.1 as f32));
    let mut sig = SIGNAL.0.lock().unwrap();
    while !ready() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        sig = SIGNAL.1.wait_timeout(sig, left).unwrap().0;
    }
    // (what it signalled is about to be drawn)
    sig.dirty = false;
}

/// has mpv draw the video again after nothing showed of it, and waits for that: the last frame that was drawn is an old one
fn unhide_video() {
    if !crate::video::HIDDEN.swap(false, Ordering::Relaxed) {
        return;
    }
    let until = Instant::now() + UNHIDING;
    let sig = SIGNAL.0.lock().unwrap();
    let before = sig.frames;
    crate::video::redraw();
    drop(SIGNAL.1.wait_timeout_while(sig, until.saturating_duration_since(Instant::now()), |s| s.frames == before).unwrap());
}

enum Failure {
    /// the graphics card was reset (the layer starts again); the shaders that had work on
    /// the card when it happened
    Lost(Vec<u64>),
    Other(String),
}
impl From<String> for Failure {
    fn from(s: String) -> Self {
        Failure::Other(s)
    }
}
impl From<&str> for Failure {
    fn from(s: &str) -> Self {
        Failure::Other(s.to_string())
    }
}

/// draws the whole window on its surface (`scale`): the layers under the video, the
/// video, and the layers above it, in one frame
#[allow(clippy::too_many_arguments)]
pub fn run(display: Ptr, scale: SurfaceScale, mut direct: Option<Direct>, shared: Arc<Shared>, ask_frame: AskFrame, ask_presented: AskPresented, ask_sizes: AskSizes, report: ReportStop) {
    let mut resets: Vec<Instant> = vec![];
    loop {
        match run_inner(display, &scale, &mut direct, &shared, &ask_frame, &ask_presented, &ask_sizes, &report) {
            Ok(()) => return,
            Err(Failure::Other(e)) => {
                eprintln!("[mps] the interface layer failed: {e}");
                return;
            }
            Err(Failure::Lost(suspects)) => {
                for elem in suspects {
                    report(elem, "the graphics card was reset while this shader had work on it".into());
                }
                resets.retain(|t| t.elapsed() < Duration::from_secs(60));
                resets.push(Instant::now());
                if resets.len() > 3 {
                    eprintln!("[mps] the graphics card was reset 4 times in a minute: the interface layer stops");
                    return;
                }
                eprintln!("[mps] the graphics card was reset: the interface layer starts again");
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

/// how the last picture was made, for doing it again with the video's next frame
struct Kept {
    from: Made,
    inputs: crate::ui::draw::paint::Inputs,
    /// something changes then (a caret blinks)
    wake: Option<Instant>,
    mixed: bool,
    /// whether anything is drawn under the video, and over it
    layers: bool,
    draws: bool,
}

/// whether nothing is drawn over the video's frame (its number), nor under it but black, until something changes
fn bare(ui: Option<&crate::ui::Frame>, frame: u64, now: Instant) -> bool {
    // (always asked: the subtitles go by the frame that's shown)
    let subtitles = crate::subs::picture(Some(frame)).map(|p| p.is_some());
    let Some(f) = ui else { return true };
    f.below_background.is_none_or(|c| c == [0.0, 0.0, 0.0, 1.0])
        && !(f.sizing || f.frames || f.glides_until.is_some_and(|t| now < t))
        && [&f.items, &f.below].iter().all(|l| crate::ui::draw::paint::empty(l, subtitles, now))
}

#[allow(clippy::too_many_arguments)]
fn run_inner(display: Ptr, scale: &SurfaceScale, direct: &mut Option<Direct>, shared: &Shared, ask_frame: &AskFrame, ask_presented: &AskPresented, ask_sizes: &AskSizes, report: &ReportStop) -> Result<(), Failure> {
    let mut card = card::Card::open(display, &scale.surface)?;
    let (device, queue, format) = (card.device.clone(), card.queue.clone(), card.format);

    // (a mistake in a draw call is logged, not fatal: plugins' shaders run here)
    device.on_uncaptured_error(std::sync::Arc::new(|e: wgpu::Error| eprintln!("[mps] interface layer: {e}")));
    let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let lost = lost.clone();
        device.set_device_lost_callback(move |reason, msg| {
            if reason != wgpu::DeviceLostReason::Destroyed {
                eprintln!("[mps] the interface layer lost the graphics card ({reason:?}): {msg}");
                lost.store(true, Ordering::Release);
            }
        });
    }

    let size = |shared: &Shared| {
        let s = scale.usable(shared.scale120.load(Ordering::Relaxed));
        let (w, h) = (shared.width.load(Ordering::Relaxed), shared.height.load(Ordering::Relaxed));
        (w, h, s, physical(w, s).min(u16::MAX as u32), physical(h, s).min(u16::MAX as u32))
    };
    // (made while plugins still load; the window's size comes after that)
    let (.., w, h) = size(shared);
    let (mut renderer, mut res) = Renderer::new(&device, &queue, &RenderTargetConfig { format, width: w.max(1) as u16, height: h.max(1) as u16 });
    shared.wait_for(Stage::Configured);
    let (mut lw, mut lh, mut s120, mut w, mut h) = size(shared);
    card.configure(w, h);
    if let Some(d) = direct.as_mut() {
        d.forget();
    }
    let mut last_presented: u64 = 0;
    println!("[mps] interface layer: {}, {w}x{h}", card.name);

    let mut textures = crate::ui::draw::paint::Textures::new(device.clone(), queue.clone());
    let mut scene = Canvas::new((w, h), false);
    // (what's under the video, when there is something)
    let mut under_scene = Canvas::new((w, h), false);
    // what the last picture was made from, if only the video moves in it (see ui/draw/replay.rs)
    let mut made: Option<Kept> = None;
    // the interface without what's hidden, while something hides all that's under it (see ui/draw/cover.rs), and which one that is
    let mut covered: Option<(Arc<crate::ui::Frame>, Arc<crate::ui::Frame>)> = None;

    let test = std::env::var_os("MPS_TEST_LAYER").is_some();
    let stats = std::env::var_os("MPS_STATS").is_some();
    let mut start = Instant::now();
    // the first picture is what makes the window appear (see Shared::may_show)
    let mut on_screen = false;
    let mut animating = false;
    // the last picture was for a size the window no longer had: it was dropped
    let mut dropped = false;
    let mut wake: Option<Instant> = None;
    let mut period = Duration::from_millis(16);
    let (mut last, mut gaps, mut since) = (Instant::now(), Vec::<f64>::new(), Instant::now());
    loop {
        // wait until the last frame was shown, and (with nothing moving) for a reason to draw
        let (shown, other) = {
            let mut sig = SIGNAL.0.lock().unwrap();
            let until = Instant::now() + Duration::from_millis(250);
            loop {
                if shared.player_gone.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let waited_out = Instant::now() >= until;
                sig.dirty |= sig.soon.is_some_and(|t| Instant::now() >= t);
                // (a hidden window gets no frame callbacks: after the wait it draws anyway, slowly)
                // (nor does the window appear over a question about what's opening: it would hide it)
                let asking = !on_screen && INPUT_BLOCKED.load(Ordering::SeqCst);
                if asking {
                    start = Instant::now();
                }
                let may_show = on_screen || !asking && (shared.may_show.load(Ordering::Relaxed) || start.elapsed() >= PATIENCE);
                if may_show && (sig.frame_done || waited_out || sig.video) && (sig.dirty || test || animating || wake.is_some_and(|w| Instant::now() >= w)) {
                    break;
                }
                // (everything else that ends the wait signals; the window's first picture waits for a time as well)
                let next = if !on_screen {
                    Some(Instant::now() + Duration::from_millis(250))
                } else if sig.frame_done || waited_out {
                    wake.into_iter().chain(sig.soon).min()
                } else {
                    Some(until)
                };
                sig = match next {
                    Some(t) => SIGNAL.1.wait_timeout(sig, t.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))).unwrap().0,
                    None => SIGNAL.1.wait(sig).unwrap(),
                };
            }
            sig.dirty = false;
            sig.video = false;
            sig.soon = None;
            (std::mem::take(&mut sig.frame_done), std::mem::take(&mut sig.other))
        };
        let (nlw, nlh, ns, nw, nh) = size(shared);
        let resized = std::mem::take(&mut dropped) || (nlw, nlh, ns) != (lw, lh, s120);
        if resized {
            (lw, lh, s120, w, h) = (nlw, nlh, ns, nw, nh);
            card.configure(w, h);
            made = None;
            covered = None;
            if on_screen {
                laid_out((lw, lh), period);
            }
        }
        if lost.load(Ordering::Acquire) {
            let suspects = textures.shaders.outstanding.lock().unwrap().keys().copied().collect();
            return Err(Failure::Lost(suspects));
        }
        let ui_frame = crate::ui::FRAME.lock().unwrap().clone();
        if !covered.as_ref().is_some_and(|(of, _)| ui_frame.as_ref().is_some_and(|f| Arc::ptr_eq(of, f))) {
            let now = Instant::now();
            let was = covered.take().map(|(_, rest)| rest);
            covered = ui_frame.as_ref().and_then(|f| {
                let rest = crate::ui::draw::cover::uncovered(f, (w, h), s120 as f64 / 120.0, now)?;
                // (only something hidden is different: what's drawn is still the same)
                let rest = was.filter(|was| crate::ui::draw::same::same_frame(was, &rest, now)).unwrap_or_else(|| Arc::new(rest));
                Some((f.clone(), rest))
            });
        }
        if covered.is_none() {
            unhide_video();
        }
        // the video's frame (see video::share, video::copy)
        let video = textures.video_frame(w, h);
        // (the subtitles go by the frame that's shown)
        let numbered = video.as_ref().map(|v| v.frame);
        let subtitled = covered.as_ref().is_none_or(|(_, rest)| rest.items.iter().any(|it| matches!(it, crate::ui::Item::Subtitles(_))));
        let (video, ui_frame) = match &covered {
            None => (video, ui_frame),
            Some((_, rest)) => {
                last_presented = video.map_or(last_presented, |v| v.serial);
                crate::video::HIDDEN.store(!subtitled, Ordering::Relaxed);
                // (another frame of the video changes nothing then, nor does what's hidden)
                let same = |k: &Kept| k.from.frame.as_ref().is_some_and(|f| Arc::ptr_eq(f, rest)) && k.wake.is_none_or(|t| Instant::now() < t);
                if !other && !subtitled && !resized && on_screen && !test && !animating && !textures.resizing() && made.as_ref().is_some_and(same) {
                    SIGNAL.0.lock().unwrap().frame_done |= shown;
                    continue;
                }
                (None, Some(rest.clone()))
            }
        };
        // nothing else to draw: the compositor shows it as it is (see video::direct)
        if let (Some(d), Some(v), false) = (direct.as_mut(), &video, resized || !on_screen || test) {
            let held = shared.commits.lock().unwrap();
            let (nlw, nlh, ns, ..) = size(shared);
            if v.size == (w, h) && (nlw, nlh, ns) == (lw, lh, s120) && bare(ui_frame.as_deref(), v.frame, Instant::now()) && d.show(v, (lw, lh, s120), shared.placed.load(Ordering::Relaxed)) {
                if v.serial != last_presented && v.target != 0 {
                    d.ask_presented(v.target);
                }
                last_presented = v.serial;
                d.commit();
                drop(held);
                (animating, wake) = (false, None);
                last = Instant::now();
                continue;
            }
        }
        let Some(picture) = card.picture() else {
            // (lost or outdated: set it up again and try once more)
            card.configure(w, h);
            std::thread::sleep(Duration::from_millis(5));
            let mut sig = SIGNAL.0.lock().unwrap();
            sig.dirty = true;
            sig.frame_done = true;
            continue;
        };

        let (px, py) = (shared.pointer_x.load(Ordering::Relaxed), shared.pointer_y.load(Ordering::Relaxed));
        let pointer = (px >= 0).then_some((px as f64, py as f64));
        let now = Instant::now();
        let drawn_for = now;
        textures.sends.borrow_mut().begin_timing();
        textures.begin_frame(format);
        textures.corners = ui_frame.as_ref().map_or(1.0, |f| f.corners.value(now));
        // (worked out once: the picture and what reads it have to agree)
        let at = video.as_ref().map(|v| crate::video::place::transform(v.size, (w, h))).unwrap_or_default();
        crate::subs::window(w, h);
        if subtitled {
            textures.subtitles(&crate::ui::draw::paint::Gpu { renderer: &mut renderer, format, sends: textures.sends.clone() }, numbered);
        }
        // layers that shaders read, drawn into textures first
        let mut inputs = match &ui_frame {
            Some(f) => {
                let mut gpu = crate::ui::draw::paint::Gpu { renderer: &mut renderer, format, sends: textures.sends.clone() };
                crate::ui::draw::paint::draw_layers(&mut res, &mut textures, &mut gpu, f, (w, h), s120 as f64 / 120.0, pointer, now)
            }
            None => Default::default(),
        };
        if let (Some(v), Some(f)) = (&video, &ui_frame) {
            let mut gpu = crate::ui::draw::paint::Gpu { renderer: &mut renderer, format, sends: textures.sends.clone() };
            inputs.layers.insert("video".into(), crate::ui::draw::paint::video_layer(&mut textures, &mut gpu, f, v, (w, h), at, now));
        }
        let display_scale = s120 as f64 / 120.0;
        let background = ui_frame.as_ref().and_then(|f| f.below_background).unwrap_or([0.0, 0.0, 0.0, 1.0]);
        // (plugins that hear of every frame keep them coming, and so do colours on their way)
        animating = textures.resizing() || ui_frame.as_ref().is_some_and(|f| f.frames || f.glides_until.is_some_and(|t| now < t));
        let from = Made { frame: ui_frame.clone(), size: (w, h, s120), video: video.as_ref().map(|v| (v.size, at)), subtitles: textures.subtitles_drawn() };
        let mut gpu = crate::ui::draw::paint::Gpu { renderer: &mut renderer, format, sends: textures.sends.clone() };
        // the same as the last one, with another frame of the video in it?
        let same = !animating && !test && made.as_ref().is_some_and(|k| k.from == from && k.wake.is_none_or(|t| now < t));
        let again = match (&ui_frame, made.as_mut().filter(|_| same)) {
            (Some(f), Some(k)) => {
                k.inputs.layers = std::mem::take(&mut inputs.layers);
                k.inputs.all_changed();
                textures.replay(&mut gpu, &mut res, &k.inputs, f, video.as_ref(), display_scale, pointer, now)
            }
            _ => false,
        };
        if !again {
            if let Some(k) = made.take().filter(|_| same) {
                inputs.layers = k.inputs.layers;
            }
            textures.forget_steps();
            textures.source(crate::ui::draw::same::Source {
                made: from.clone(),
                serial: video.as_ref().map_or(0, |v| v.serial),
                gliding: ui_frame.as_ref().is_some_and(|f| f.glides_until.is_some_and(|t| now < t) || !f.corners.done(now)),
            });
            let empty: &[crate::ui::Item] = &[];
            let (below, above, ui_scale) = match &ui_frame {
                Some(f) => (&f.below[..], &f.items[..], f.scale),
                None => (empty, empty, 1.0),
            };
            let under = crate::ui::draw::paint::Under { below, background: Some(background), video: video.as_ref(), at };
            // (what moves inside filters is drawn here: it keeps the frames coming too)
            let pa = crate::ui::draw::paint::prepare(&mut res, &mut textures, &mut gpu, &mut inputs, below, ui_scale, Some(background), None, false, (w as u16, h as u16), display_scale, pointer, now);
            let pb = crate::ui::draw::paint::prepare(&mut res, &mut textures, &mut gpu, &mut inputs, above, ui_scale, None, Some(&under), true, (w as u16, h as u16), display_scale, pointer, now);
            // The background and the video are drawn by themselves, which is far cheaper than in a scene, unless
            // something mixes with them
            let mixed = crate::ui::draw::paint::mixes(below) || crate::ui::draw::paint::mixes(above);
            scene = Canvas::new((w, h), mixed);
            under_scene = Canvas::new((w, h), false);
            let first = if mixed { &mut scene } else { &mut under_scene };
            if mixed {
                crate::ui::draw::paint::fill(first, &mut textures, background);
            }
            let a = crate::ui::draw::paint::compose(first, &mut res, &mut textures, &inputs, below, ui_scale, false, display_scale, pointer, now);
            if let Some(v) = video.as_ref().filter(|_| mixed) {
                crate::ui::draw::paint::video(first, v.tex, Rect::new(0.0, 0.0, v.size.0 as f64, v.size.1 as f64), v.size, at);
            }
            let b = crate::ui::draw::paint::compose(&mut scene, &mut res, &mut textures, &inputs, above, ui_scale, true, display_scale, pointer, now);
            animating |= a.animating || b.animating || pa.animating || pb.animating;
            wake = [a.wake, b.wake, pa.wake, pb.wake].into_iter().flatten().min();
            let (layers, draws) = (textures.anything(below, now), mixed || test || textures.anything(above, now));
            made = Some(Kept { from, inputs, wake, mixed, layers, draws });
        }
        let k = made.as_ref().unwrap();
        let (mixed, draws) = (k.mixed, k.draws);
        // the window, bottom to top: the background (mpv's colour, or nothing when the window
        // is transparent), the layers under the video, the video, the layers above it
        if !mixed {
            let all = [0, 0, w, h];
            let placed = || video.as_ref().map(|v| v.placed(at));
            textures.blits(format).draw(&picture.view, (w, h), Some(background), placed().filter(|_| !k.layers), all);
            if k.layers {
                textures.draw(&mut gpu, &mut res, &under_scene, &picture.view, true, "window").map_err(Failure::Other)?;
                textures.blits(format).draw(&picture.view, (w, h), None, placed(), all);
            }
        }
        shared.pointer_read.store(ui_frame.as_ref().is_some_and(|f| crate::ui::draw::paint::reads_pointer(&[&f.items, &f.below], now)), Ordering::Relaxed);
        // (what moves, mixes with the video, or shows other layers is worked out for each picture)
        if animating || test || mixed || ui_frame.as_ref().is_some_and(|f| crate::ui::draw::paint::wanted_layers(&[&f.items, &f.below], now).iter().any(|n| n != "video")) {
            made = None;
        }
        textures.end_frame();
        for (elem, why) in textures.shaders.stops.drain(..) {
            report(elem, why);
        }

        if test {
            // sizes in logical pixels, drawn at the display's scale
            let k = s120 as f64 / 120.0;
            let t = start.elapsed().as_secs_f64();
            let (fw, fh) = (lw as f64, lh as f64);
            let mut dot = |x0: f64, y0: f64, x1: f64, y1: f64, r: f64, c: [f32; 4]| scene.round_box(Rect::new(x0 * k, y0 * k, x1 * k, y1 * k), r * k, c);
            dot(40.0, fh - 110.0, fw - 40.0, fh - 40.0, 18.0, [0.08, 0.08, 0.09, 0.75]);
            let span = (fw - 160.0).max(1.0);
            let phase = (t * 0.35).fract();
            let bx = 80.0 + span * if phase < 0.5 { phase * 2.0 } else { 2.0 - phase * 2.0 };
            dot(bx - 16.0, fh - 91.0, bx + 16.0, fh - 59.0, 16.0, [0.96, 0.46, 0.13, 1.0]);
            let (px, py) = (shared.pointer_x.load(Ordering::Relaxed), shared.pointer_y.load(Ordering::Relaxed));
            if px >= 0 {
                dot(px as f64 - 18.0, py as f64 - 18.0, px as f64 + 18.0, py as f64 + 18.0, 18.0, [1.0, 1.0, 1.0, 0.6]);
            }
        }

        let sends = textures.sends.clone();
        // (with nothing over the video, there's nothing left to draw)
        if draws {
            let mut gpu = crate::ui::draw::paint::Gpu { renderer: &mut renderer, format, sends: sends.clone() };
            textures.draw(&mut gpu, &mut res, &scene, &picture.view, !mixed, "window").map_err(|e| if lost.load(Ordering::Acquire) { Failure::Lost(textures.shaders.outstanding.lock().unwrap().keys().copied().collect()) } else { Failure::Other(format!("drawing: {e}")) })?;
        }
        {
            let mut s = sends.borrow_mut();
            s.end_timing();
            s.send();
        }
        // (see Shared::commits)
        let held = shared.commits.lock().unwrap();
        let (nlw, nlh, ns, ..) = size(shared);
        if (nlw, nlh, ns) != (lw, lh, s120) {
            drop(held);
            drop(picture);
            dropped = true;
            let mut sig = SIGNAL.0.lock().unwrap();
            sig.dirty = true;
            sig.frame_done = true;
            continue;
        }
        // (surface state for this commit is set before the present, which commits)
        if resized || gaps.is_empty() {
            scale.apply(lw, lh, s120);
        }
        if let Some(d) = direct.as_mut() {
            d.hide();
        }
        ask_frame(shared.placed.load(Ordering::Relaxed));
        if let Some(v) = &video {
            if v.serial != last_presented && v.target != 0 {
                ask_presented(v.target);
            }
            last_presented = v.serial;
        }
        card.present(picture)?;
        shared.committed.store((lw as u64) << 32 | lh as u64, Ordering::Relaxed);
        drop(held);
        on_screen = true;

        let now = Instant::now();
        // (the time between two frames, without the pauses when nothing moves)
        let gap = now - last;
        if gap < Duration::from_millis(50) {
            period = period.mul_f64(0.9) + gap.mul_f64(0.1);
        }
        if ui_frame.as_ref().is_some_and(|f| f.sizing || f.frames) {
            ask_sizes(drawn_for + period, period, shown);
        }
        gaps.push((now - last).as_secs_f64() * 1000.0);
        last = now;
        if since.elapsed() >= Duration::from_secs(2) {
            if stats && test {
                let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
                let max = gaps.iter().cloned().fold(0.0, f64::max);
                let late = gaps.iter().filter(|g| **g > mean * 1.5).count();
                println!(
                    "[mps] interface layer: {:.1} frames/s at {w}x{h}, gap mean {mean:.2} ms, worst {max:.2} ms, {late} late of {}",
                    1000.0 / mean,
                    gaps.len()
                );
            }
            gaps.truncate(1);
            since = Instant::now();
        }
    }
}
