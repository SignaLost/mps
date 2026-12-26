//! The subtitles layer. mpv reads the subtitles (any file, stream or format, with its own
//! delay, speed and filters) and reports the lines showing at each frame as ASS text;
//! this draws them with libass, styled as mpv would, for the interface to put in the
//! `subs-1` layer together with the very frame they belong to (the second track's go in
//! `subs-2`).
//!
//! mpv's own drawing of them is switched off with `sub-forced-events-only`: text
//! subtitles have no forced lines, so it draws none, while everything else about them
//! (`sub-visibility` included) works as always. What isn't drawn here stays with mpv, in the
//! video: DVB pictures and teletext, for example. Two tracks can be on (`secondary-sid`);
//! the option counts for both, so either all of it is drawn here or all of it by mpv.
//!
//! Picture subtitles (PGS, DVD) mpv doesn't hand out at all: for local files they're read
//! beside it (pics.rs). Their lines can be marked "forced", and those mpv still draws with
//! that option on, so exactly those are left to it. It applies the option as it decodes a
//! picture, so to have it draw one after all its track is chosen again (`forced_only`).
//!
//! How a line finds its frame: mpv announces a new playback time, then the lines for it,
//! then hands the frame to the video thread, all about one frame's length before that
//! frame is due. Each drawing is kept under its frame's number until it's shown.

pub mod draw;
mod color;
mod libass;
mod lines;
mod pics;
mod sheet;
mod thread;

use crate::mpv::{Handle, PVal};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use thread::Subs;

/// the properties this follows. The first three are reported in this order.
const PROPS: &[&str] = &[
    "time-pos",
    "sub-text/ass-full",
    "secondary-sub-text/ass-full",
    "current-tracks/sub",
    "current-tracks/sub2",
    "track-list",
    "path",
    "sub-ass-extradata",
    "video-params",
    "container-fps",
    "play-direction",
    "sub-forced-events-only",
    "sub-visibility",
    "secondary-sub-visibility",
    "sub-delay",
    "secondary-sub-delay",
    "sub-speed",
    "sub-fps",
    "sub-pos",
    "secondary-sub-pos",
    "sub-scale",
    "secondary-sub-scale",
    "sub-ass",
    "sub-ass-override",
    "secondary-sub-ass-override",
    "sub-ass-style-overrides",
    "sub-ass-styles",
    "sub-ass-justify",
    "sub-ass-use-video-data",
    "sub-ass-video-aspect-override",
    "sub-ass-vsfilter-color-compat",
    "sub-ass-scale-with-window",
    "sub-ass-force-margins",
    "sub-scale-with-window",
    "sub-scale-by-window",
    "sub-scale-signs",
    "sub-use-margins",
    "sub-line-spacing",
    "sub-hinting",
    "sub-shaper",
    "sub-gauss",
    "sub-gray",
    "stretch-dvd-subs",
    "stretch-image-subs-to-screen",
    "image-subs-video-resolution",
    "current-demuxer",
    "demuxer-start-time",
    "rebase-start-time",
    "sub-vsfilter-bidi-compat",
    "sub-fix-timing",
    "sub-fix-timing-threshold",
    "sub-glyph-limit",
    "sub-bitmap-max-size",
    "embeddedfonts",
    "sub-fonts-dir",
    "sub-font-provider",
    "sub-font",
    "sub-font-size",
    "sub-color",
    "sub-outline-color",
    "sub-back-color",
    "sub-border-style",
    "sub-outline-size",
    "sub-shadow-offset",
    "sub-spacing",
    "sub-margin-x",
    "sub-margin-y",
    "sub-margin-y-offset",
    "sub-align-x",
    "sub-align-y",
    "sub-justify",
    "sub-blur",
    "sub-bold",
    "sub-italic",
];
/// what each of the two tracks has of its own; everything else counts for both
const TRACK: [&str; 2] = ["current-tracks/sub", "current-tracks/sub2"];
const TEXT: [&str; 2] = ["sub-text/ass-full", "secondary-sub-text/ass-full"];
const START: [&str; 2] = ["sub-start", "secondary-sub-start"];
const ID: [&str; 2] = ["sid", "secondary-sid"];
const VISIBLE: [&str; 2] = ["sub-visibility", "secondary-sub-visibility"];
const DELAY: [&str; 2] = ["sub-delay", "secondary-sub-delay"];
const POS: [&str; 2] = ["sub-pos", "secondary-sub-pos"];
const SCALE: [&str; 2] = ["sub-scale", "secondary-sub-scale"];
const OVERRIDE: [&str; 2] = ["sub-ass-override", "secondary-sub-ass-override"];
const FIRST_ID: u64 = u64::MAX - 1000;

enum Msg {
    Prop(&'static str, PVal),
    /// the video thread took a new frame, with this number
    Frame(u64),
    /// the window's size in pixels
    Window(u32, u32),
    /// mpv placed the video somewhere else in the window
    Placed,
    /// a plugin set sub-forced-events-only
    Forced(bool),
    /// pics.rs has something new
    Pictures,
    /// what the subtitles make room for
    Avoid(Vec<Avoid>),
    /// a screenshot that needed mpv's own subtitles was taken
    ShotDone,
    Quit,
}

static TO: OnceLock<Mutex<Sender<Msg>>> = OnceLock::new();

fn send(m: Msg) {
    if let Some(tx) = TO.get() {
        let _ = tx.lock().unwrap().send(m);
    }
}

/// the subtitles of a frame: each track's, if it shows any
pub type Picture = [Option<Arc<Drawing>>; 2];

/// one track's: where each piece of a sheet goes
pub struct Drawing {
    pub id: u64,
    /// the window size it was drawn for
    pub size: (u32, u32),
    pub sheet: (u32, u32),
    /// the sheet's pixels: premultiplied RGBA (`colors`), or how solid each is
    pub colors: bool,
    pub data: Vec<u8>,
    pub pieces: Vec<Piece>,
}

#[derive(Clone, Copy)]
pub struct Piece {
    /// in the window
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    /// in the sheet
    pub u: u32,
    pub v: u32,
    pub sw: u32,
    pub sh: u32,
    /// R, G, B, A
    pub color: [u8; 4],
}

type Drawn = VecDeque<(u64, Picture)>;
/// the last few frames' subtitles, by frame number
static DRAWN: Mutex<Drawn> = Mutex::new(VecDeque::new());
/// the video frame the interface shows
static SHOWN: AtomicU64 = AtomicU64::new(0);

/// the subtitles for a video frame (None: the newest)
pub fn picture(frame: Option<u64>) -> Picture {
    SHOWN.store(frame.unwrap_or(u64::MAX), Ordering::Relaxed);
    let drawn = DRAWN.lock().unwrap();
    let found = match frame {
        Some(f) => drawn.iter().rfind(|(n, _)| *n <= f),
        None => drawn.back(),
    };
    found.map(|(_, p)| p.clone()).unwrap_or_default()
}

/// a box subtitles keep clear of: x, y, right, bottom as fractions of the window, and, when
/// it's on its way out, until when
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Avoid {
    pub rect: [f32; 4],
    pub until: Option<Instant>,
}

/// what the interface wants kept clear (cheap to repeat)
pub fn avoid(a: Vec<Avoid>) {
    static LAST: Mutex<Vec<Avoid>> = Mutex::new(vec![]);
    let mut last = LAST.lock().unwrap();
    if *last != a {
        last.clone_from(&a);
        send(Msg::Avoid(a));
    }
}

/// the video thread has a new frame from mpv
pub fn frame(n: u64) {
    send(Msg::Frame(n));
}

/// the window's size in pixels (cheap to repeat)
pub fn window(w: u32, h: u32) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let v = (w as u64) << 32 | h as u64;
    if LAST.swap(v, Ordering::Relaxed) != v {
        send(Msg::Window(w, h));
    }
}

/// mpv's osd-dimensions changed (see video::place)
pub fn placed() {
    send(Msg::Placed);
}

/// takes a property change if it's one this follows; gives back any other
pub fn changed(id: u64, value: PVal) -> Option<PVal> {
    match id.checked_sub(FIRST_ID).and_then(|i| PROPS.get(i as usize)) {
        Some(name) => {
            send(Msg::Prop(name, value));
            None
        }
        None => Some(value),
    }
}

/// starts following mpv's subtitles (before its events are read)
pub fn start(mpv: Handle) -> std::thread::JoinHandle<()> {
    let (tx, rx) = mpsc::channel();
    let _ = TO.set(Mutex::new(tx));
    let forced = matches!(mpv.get(FORCED), Ok(PVal::Bool(true)));
    USERS.store(forced, Ordering::Relaxed);
    for (i, name) in PROPS.iter().enumerate() {
        if let Err(e) = mpv.observe(FIRST_ID + i as u64, name) {
            eprintln!("[mps] subtitles: observing {name}: {e}");
        }
    }
    std::thread::Builder::new()
        .name("subtitles".into())
        .spawn(move || Subs::new(mpv, forced).run(rx))
        .unwrap()
}

pub fn quit() {
    send(Msg::Quit);
}

const FORCED: &str = "sub-forced-events-only";
/// what the user or a plugin wants it to be
static USERS: AtomicBool = AtomicBool::new(false);

/// a plugin sets a property: true if it's the one above, which is then followed here (mpv's
/// own may already be on, and a change to it wouldn't be one)
pub fn set(name: &str, v: &PVal) -> bool {
    let on = match v {
        PVal::Bool(b) => *b,
        PVal::Str(s) if s == "yes" => true,
        PVal::Str(s) if s == "no" => false,
        _ => return false,
    };
    if name != FORCED {
        return false;
    }
    USERS.store(on, Ordering::Relaxed);
    send(Msg::Forced(on));
    true
}

/// ... and reads one
pub fn get(name: &str) -> Option<PVal> {
    (name == FORCED).then(|| PVal::Bool(USERS.load(Ordering::Relaxed)))
}

/// whether mpv's own drawing is switched off
static HIDDEN: AtomicBool = AtomicBool::new(false);
/// which tracks are pictures (bit 0 the first, bit 1 the second), and which show some now
static PICTURE: AtomicU32 = AtomicU32::new(0);
static SHOWING: AtomicU32 = AtomicU32::new(0);
/// held while a track is off for a moment, to be chosen again
static CHOOSING: Mutex<()> = Mutex::new(());

/// sets mpv's option. `pictures` (see PICTURE): mpv has only looked at it as it decoded
/// those, so it's made to do that again, by choosing their track once more
fn forced_only(mpv: Handle, on: bool, pictures: u32) {
    let _ = mpv.set(FORCED, &PVal::Bool(on));
    if pictures == 0 {
        return;
    }
    let _choosing = CHOOSING.lock().unwrap();
    for prop in (0..2).filter(|i| pictures >> i & 1 != 0).map(|i| ID[i]) {
        if let Ok(id @ PVal::Int(_)) = mpv.get(prop) {
            let _ = mpv.set(prop, &PVal::Str("no".into()));
            let _ = mpv.set(prop, &id);
        }
    }
}

/// held from looking whether a screenshot is being taken until the option is set to match, so
/// the end of one can't switch mpv's copy off under the next
static SWITCHING: Mutex<()> = Mutex::new(());
/// screenshots being taken with it back on, and which of them answer later
static SHOTS: AtomicU32 = AtomicU32::new(0);
static LATER: Mutex<Vec<u64>> = Mutex::new(vec![]);

/// Before an mpv command: if it takes a screenshot, mpv's own subtitles are back until the
/// answer is dropped (they'd be missing from it otherwise).
pub fn shot(mpv: Handle, cmd: &PVal) -> Option<Shot> {
    let is = |v: &PVal| matches!(v, PVal::Str(s) if ["screenshot", "screenshot-to-file", "screenshot-raw"].contains(&s.as_str()));
    let takes = match cmd {
        // (the name can come after prefixes like "no-osd")
        PVal::List(l) => l.iter().any(is),
        PVal::Map(m) => m.iter().any(|(k, v)| k == "name" && is(v)),
        _ => false,
    };
    if !takes || !HIDDEN.load(Ordering::Relaxed) {
        return None;
    }
    let pictures = PICTURE.load(Ordering::Relaxed);
    {
        let _switching = SWITCHING.lock().unwrap();
        SHOTS.fetch_add(1, Ordering::SeqCst);
        forced_only(mpv, false, pictures);
    }
    // (it reads them anew: until it has the ones showing)
    let until = Instant::now() + Duration::from_millis(500);
    let showing = pictures & SHOWING.load(Ordering::Relaxed);
    while (0..2).any(|i| showing >> i & 1 != 0 && !matches!(mpv.get(START[i]), Ok(PVal::Num(_)))) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    Some(Shot)
}

pub struct Shot;

impl Shot {
    /// it's taken when mpv answers command `id` (see `replied`)
    pub fn until_reply(self, id: u64) {
        LATER.lock().unwrap().push(id);
        std::mem::forget(self);
    }
}

impl Drop for Shot {
    fn drop(&mut self) {
        SHOTS.fetch_sub(1, Ordering::SeqCst);
        send(Msg::ShotDone);
    }
}

/// mpv has answered a command
pub fn replied(id: u64) {
    let mut l = LATER.lock().unwrap();
    if let Some(i) = l.iter().position(|x| *x == id) {
        l.remove(i);
        drop(Shot);
    }
}
