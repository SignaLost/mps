//! Picture subtitles (PGS, DVD) of a local file, read beside mpv on a thread of their own:
//! somewhat ahead of the playback time, from a little before it after a seek.

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::{Arc, Condvar, Mutex};

/// seconds read ahead, and read again before a place jumped to (a line can have started
/// earlier: as much as mpv looks back, --demuxer-mkv-subtitle-preroll-secs-index)
const AHEAD: f64 = 10.0;
const BEFORE: f64 = 10.0;

pub struct Pic {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    /// mpv draws these itself (see mod.rs)
    pub forced: bool,
    /// premultiplied
    pub rgba: Vec<u8>,
}

/// pictures that show together
pub struct Event {
    pub id: u64,
    /// seconds in the file
    pub start: f64,
    pub end: Option<f64>,
    /// what they're placed in (0: unknown)
    pub size: (i32, i32),
    pub pics: Arc<Vec<Pic>>,
}

#[derive(Default)]
struct State {
    want: f64,
    stop: bool,
    /// open and reading; or why not
    open: Option<Result<(), String>>,
    events: VecDeque<Event>,
    /// the part of the file that has been read
    from: f64,
    to: f64,
    ended: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

pub struct Pictures(Arc<Shared>);

#[repr(C)]
#[derive(Default)]
struct CEvent {
    start: f64,
    end: f64,
    w: c_int,
    h: c_int,
    pictures: c_int,
}

type PicFn = unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int, c_int, *const u8);

extern "C" {
    fn mps_pics_open(path: *const c_char, index: c_int, codec: *const c_char, why: *mut c_char, why_size: c_int) -> *mut c_void;
    fn mps_pics_free(p: *mut c_void);
    fn mps_pics_seek(p: *mut c_void, t: f64) -> c_int;
    fn mps_pics_read(p: *mut c_void, e: *mut CEvent, at: *mut f64, f: PicFn, ctx: *mut c_void) -> c_int;
}

unsafe extern "C" fn add(ctx: *mut c_void, x: c_int, y: c_int, w: c_int, h: c_int, forced: c_int, rgba: *const u8) {
    let rgba = std::slice::from_raw_parts(rgba, w as usize * h as usize * 4).to_vec();
    (*(ctx as *mut Vec<Pic>)).push(Pic { x, y, w: w as u32, h: h as u32, forced: forced != 0, rgba });
}

struct File(*mut c_void);
impl Drop for File {
    fn drop(&mut self) {
        unsafe { mps_pics_free(self.0) }
    }
}

/// an event's id, what its pictures are placed in, and the pictures
pub type Shown = (u64, (i32, i32), Arc<Vec<Pic>>);

impl Pictures {
    /// starts reading; `news` is called whenever there's something new. `join`: lines closer
    /// together than this (seconds) follow without a gap (mpv's sub-fix-timing)
    pub fn open(path: CString, index: i32, codec: CString, at: f64, join: f64, news: impl Fn() + Send + 'static) -> Pictures {
        let shared = Arc::new(Shared { state: Mutex::new(State { want: at, ..Default::default() }), wake: Condvar::new() });
        let s = shared.clone();
        std::thread::Builder::new().name("subtitle pictures".into()).spawn(move || read(&s, path, index, codec, join, news)).unwrap();
        Pictures(shared)
    }

    /// None: still opening
    pub fn ready(&self) -> Option<Result<(), String>> {
        self.0.state.lock().unwrap().open.clone()
    }

    /// what shows at `t` (seconds in the file); it's read on from there
    pub fn at(&self, t: f64) -> Option<Shown> {
        let mut s = self.0.state.lock().unwrap();
        if s.want != t {
            s.want = t;
            self.0.wake.notify_one();
        }
        // (the newest that has started: mpv's get_current)
        let e = s.events.iter().rev().find(|e| t + 1e-6 >= e.start && e.end.is_none_or(|end| t + 1e-6 < end))?;
        (e.end.is_some() || t < e.start + 60.0).then(|| (e.id, e.size, e.pics.clone()))
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().stop = true;
        self.0.wake.notify_one();
    }
}

/// adds an event, which ends the one before it (mpv's sd_lavc.c, decode)
fn follow(events: &mut VecDeque<Event>, e: Event, join: f64) {
    if let Some(last) = events.back_mut() {
        if last.end.is_none_or(|end| end > e.start || e.start - end <= join) {
            last.end = Some(e.start);
        }
    }
    if !e.pics.is_empty() {
        events.push_back(e);
    }
}

fn read(shared: &Shared, path: CString, index: i32, codec: CString, join: f64, news: impl Fn()) {
    let mut why = [0 as c_char; 256];
    let p = unsafe { mps_pics_open(path.as_ptr(), index, codec.as_ptr(), why.as_mut_ptr(), why.len() as c_int) };
    let file = (!p.is_null()).then(|| File(p));
    let result = if file.is_some() { Ok(()) } else { Err(unsafe { CStr::from_ptr(why.as_ptr()) }.to_string_lossy().into_owned()) };
    {
        let mut s = shared.state.lock().unwrap();
        s.open = Some(result);
        // (nothing read yet: goes to where it's wanted first)
        (s.from, s.to) = (f64::INFINITY, f64::INFINITY);
    }
    news();
    let Some(file) = file else { return };
    let mut id = 0;
    loop {
        let seek = {
            let mut s = shared.state.lock().unwrap();
            loop {
                if s.stop {
                    return;
                }
                let away = s.want < s.from || (!s.ended && s.want > s.to + AHEAD);
                if away {
                    (s.from, s.to) = (s.want - BEFORE, s.want - BEFORE);
                    s.ended = false;
                    s.events.clear();
                    break Some(s.from.max(0.0));
                }
                if !s.ended && s.to < s.want + AHEAD {
                    break None;
                }
                s = shared.wake.wait(s).unwrap();
            }
        };
        if let Some(t) = seek {
            unsafe { mps_pics_seek(file.0, t) };
        }
        let mut pics: Vec<Pic> = vec![];
        let (mut e, mut at) = (CEvent::default(), f64::NAN);
        let r = unsafe { mps_pics_read(file.0, &mut e, &mut at, add, &mut pics as *mut Vec<Pic> as *mut c_void) };
        let mut s = shared.state.lock().unwrap();
        if at.is_finite() {
            s.to = s.to.max(at);
        }
        if r < 0 {
            s.ended = true;
        }
        if r > 0 {
            id += 1;
            let end = e.end.is_finite().then_some(e.end);
            follow(&mut s.events, Event { id, start: e.start, end, size: (e.w, e.h), pics: Arc::new(pics) }, join);
        }
        // (a while back: let go)
        if s.want - s.from > 60.0 {
            let from = s.want - 30.0;
            s.from = from;
            while s.events.front().is_some_and(|e| e.end.is_some_and(|end| end < from)) {
                s.events.pop_front();
            }
        }
        // (only what may be showing now: what's ahead is found when it's due)
        let now = r > 0 && e.start <= s.want + 0.1;
        drop(s);
        if now {
            news();
        }
    }
}

// ---- where they go

/// how mpv is set to place them
pub struct Placing {
    /// the window, and the space around the video: left, right, top, bottom
    pub window: (i32, i32),
    pub space: [i32; 4],
    pub video: (i32, i32),
    pub video_par: f64,
    pub dvd: bool,
    /// stretch-dvd-subs, stretch-image-subs-to-screen, image-subs-video-resolution
    pub stretch_dvd: bool,
    pub stretch: bool,
    pub video_res: bool,
    /// sub-pos and sub-scale (as they were, 100 and 1, when styles aren't to be changed)
    pub pos: f32,
    pub scale: f32,
}

/// x, y, width and height in the window for each picture, and whether it's (still) in the
/// lower half of what it's placed in, where subtitles are (mpv's sd_lavc.c, get_bitmaps, and osd.c,
/// osd_rescale_bitmaps)
pub fn place(p: &Placing, size: (i32, i32), pics: &[(i32, i32, i32, i32)]) -> Vec<([i32; 4], bool)> {
    let normal = p.video_par.is_normal();
    let mut par = 0.0;
    if p.dvd {
        if p.stretch_dvd && normal {
            par = p.video_par;
        }
    } else {
        let sd = p.video.0 == 720 && (p.video.1 == 480 || p.video.1 == 576);
        par = if sd && normal { -p.video_par } else { -1.0 };
    }
    let [left, right, top, bottom] = if p.stretch { [0; 4] } else { p.space };
    let (mut w, mut h) = size;
    if w <= 0 || h <= 0 || p.video_res {
        (w, h) = p.video;
    }
    let reach = pics.iter().fold((0, 0), |m, r| (m.0.max(r.0 + r.2), m.1.max(r.1 + r.3)));
    if reach.0 > w || reach.1 > h {
        (w, h) = (p.video.0.max(reach.0), p.video.1.max(reach.1));
    }
    let (vw, vh) = (p.window.0 - left - right, p.window.1 - top - bottom);
    let (mut kx, ky) = (vw as f64 / w as f64, vh as f64 / h as f64);
    if par < 0.0 {
        par = -(kx / ky / par);
    }
    if par > 0.0 {
        kx /= par;
    }
    let cx = vw / 2 - (w as f64 * kx) as i32 / 2;
    let cy = vh / 2 - (h as f64 * ky) as i32 / 2;
    let round = |v: f64| v.round_ties_even() as i32;
    pics.iter()
        .map(|&(x, mut y, pw, ph)| {
            let mut low = y >= h / 2;
            if p.pos != 100.0 && low {
                y = (y as f32 - (100.0 - p.pos) / 100.0 * h as f32).max(0.0) as i32;
                y = (y + ph).min(h) - ph;
                // (at the top now, as the second track's are)
                low = y + ph / 2 >= h / 2;
            }
            let (x0, y0) = (round(x as f64 * kx), round(y as f64 * ky));
            let (x1, y1) = (round((x + pw) as f64 * kx), round((y + ph) as f64 * ky));
            let mut r = [x0 + cx + left, y0 + cy + top, x1 - x0, y1 - y0];
            if p.scale != 1.0 {
                let k = (p.scale - 1.0) / 2.0;
                let (dw, dh) = (r[2] as f32, r[3] as f32);
                r = [(r[0] as f32 - dw * k) as i32, (r[1] as f32 - dh * k) as i32, (dw + dw * k * 2.0) as i32, (dh + dh * k * 2.0) as i32];
            }
            (r, low)
        })
        .collect()
}

/// moves pictures off the boxes to avoid (x, y, right, bottom in pixels): those in the lower
/// half up, the others down; sideways for something taller than it's wide. They keep their
/// distance to each other.
pub fn make_room(at: &mut [([i32; 4], bool)], boxes: &[[f32; 4]], window: (i32, i32)) {
    for b in boxes {
        let b = b.map(|v| v.round() as i32);
        let over = |r: &[i32; 4]| r[0] < b[2] && r[0] + r[2] > b[0] && r[1] < b[3] && r[1] + r[3] > b[1];
        let (a, wide) = if b[2] - b[0] >= b[3] - b[1] { (1, true) } else { (0, false) };
        let side = if wide { window.1 } else { window.0 };
        let after = b[a] + b[a + 2] > side;
        let part = |low: bool| !wide || low == after;
        let hit = at.iter().filter(|(r, low)| part(*low) && over(r));
        let by = if after { hit.map(|(r, _)| b[a] - (r[a] + r[a + 2])).min() } else { hit.map(|(r, _)| b[a + 2] - r[a]).max() };
        let Some(by) = by else { continue };
        for (r, low) in at.iter_mut() {
            if part(*low) {
                r[a] = (r[a] + by).clamp(0, (side - r[a + 2]).max(0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(start: f64, end: Option<f64>, n: usize) -> Event {
        let pic = || Pic { x: 0, y: 0, w: 1, h: 1, forced: false, rgba: vec![0; 4] };
        Event { id: 0, start, end, size: (0, 0), pics: Arc::new((0..n).map(|_| pic()).collect()) }
    }

    #[test]
    fn each_ends_the_one_before() {
        let mut v = VecDeque::new();
        follow(&mut v, event(1.0, None, 1), 0.21);
        follow(&mut v, event(2.0, None, 0), 0.21);
        // (a small gap is closed, a longer one stays)
        follow(&mut v, event(2.1, Some(3.0), 1), 0.21);
        follow(&mut v, event(5.0, None, 1), 0.21);
        assert_eq!(v.iter().map(|e| (e.start, e.end)).collect::<Vec<_>>(), [(1.0, Some(2.1)), (2.1, Some(3.0)), (5.0, None)]);
    }

    #[test]
    fn placed_in_the_video() {
        let mut p = Placing { window: (1920, 1200), space: [0, 0, 60, 60], video: (1920, 1080), video_par: 1.0, dvd: false, stretch_dvd: false, stretch: false, video_res: false, pos: 100.0, scale: 1.0 };
        assert_eq!(place(&p, (1920, 1080), &[(800, 900, 300, 80)]), [([800, 960, 300, 80], true)]);
        p.pos = 90.0;
        assert_eq!(place(&p, (1920, 1080), &[(800, 900, 300, 80), (0, 20, 10, 10)]), [([800, 852, 300, 80], true), ([0, 80, 10, 10], false)]);
    }

    #[test]
    fn room_is_made() {
        let mut at = [([100, 600, 200, 40], true), ([100, 650, 200, 40], true), ([100, 20, 200, 40], false)];
        make_room(&mut at, &[[0.0, 680.0, 900.0, 720.0]], (900, 720));
        assert_eq!(at.map(|a| a.0[1]), [590, 640, 20]);
        make_room(&mut at, &[[250.0, 0.0, 900.0, 720.0]], (900, 720));
        assert_eq!(at.map(|a| a.0[0]), [50, 50, 50]);
    }
}
