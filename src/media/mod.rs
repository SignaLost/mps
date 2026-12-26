//! What's in a media file (length, tags, tracks, chapters) and pictures from it (a frame, the
//! cover), read beside mpv with FFmpeg. read.c does the reading.

pub mod kept;
pub mod sounds;

use crate::ui::{Id, Pixels};
use std::collections::BTreeMap;
use std::ffi::{c_char, c_double, c_int, c_void, CStr};
use std::os::fd::IntoRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// seconds a file may take to open, and a picture to be found (a network disk can hang)
const PATIENCE: f64 = 15.0;
/// files are kept open this long for the next picture, and so many of them
const KEPT: Duration = Duration::from_secs(10);
const MOST_KEPT: usize = 4;
/// pictures read at the same time
const THREADS: usize = 2;

#[repr(C)]
struct RawTrack {
    kind: c_int,
    is_default: c_int,
    forced: c_int,
    cover: c_int,
    w: c_int,
    h: c_int,
    fps: c_double,
    channels: c_int,
    samplerate: c_int,
    codec: *const c_char,
}

#[repr(C)]
struct RawFrame {
    w: c_int,
    h: c_int,
    turn: c_int,
    time: c_double,
    rgba: *const u8,
}

#[repr(C)]
struct RawView {
    x: c_int,
    y: c_int,
    w: c_int,
    h: c_int,
    aspect: c_double,
    turn: c_int,
}

type TagFn = extern "C" fn(*mut c_void, *const c_char, *const c_char);

extern "C" {
    fn mps_media_open(fd: c_int, seconds: c_double, why: *mut c_char, why_size: c_int) -> *mut c_void;
    fn mps_media_free(m: *mut c_void);
    fn mps_media_duration(m: *mut c_void) -> c_double;
    fn mps_media_format(m: *mut c_void) -> *const c_char;
    fn mps_media_tracks(m: *mut c_void) -> c_int;
    fn mps_media_chapters(m: *mut c_void) -> c_int;
    fn mps_media_chapter(m: *mut c_void, i: c_int) -> c_double;
    fn mps_media_track(m: *mut c_void, i: c_int, t: *mut RawTrack);
    fn mps_media_tags(m: *mut c_void, f: TagFn, ctx: *mut c_void);
    fn mps_media_track_tags(m: *mut c_void, i: c_int, f: TagFn, ctx: *mut c_void);
    fn mps_media_chapter_tags(m: *mut c_void, i: c_int, f: TagFn, ctx: *mut c_void);
    fn mps_media_cover(m: *mut c_void, size: *mut c_int) -> *const u8;
    fn mps_media_has_video(m: *mut c_void) -> c_int;
    fn mps_media_frame(m: *mut c_void, t: c_double, exact: c_int, max: c_int, view: *const RawView, seconds: c_double, out: *mut RawFrame, why: *mut c_char, why_size: c_int) -> c_int;
    fn mps_media_times(m: *mut c_void, from: c_double, to: c_double, keyframes: c_int, seconds: c_double, f: TimeFn, ctx: *mut c_void, why: *mut c_char, why_size: c_int) -> c_int;
}

type TimeFn = extern "C" fn(*mut c_void, c_double);

extern "C" fn take_time(ctx: *mut c_void, t: c_double) {
    // Safety: `ctx` is the list given along
    unsafe { (*(ctx as *mut Vec<f64>)).push(t) }
}

extern "C" {
    fn mps_media_webp(rgba: *const u8, w: c_int, h: c_int, quality: c_int, out: *mut *mut u8) -> c_int;
    fn mps_media_bytes_free(p: *mut c_void);
    fn mps_media_sound(m: *mut c_void, rate: c_int, most: c_double, seconds: c_double, out: *mut *const f32, channels: *mut c_int, why: *mut c_char, why_size: c_int) -> c_int;
    fn mps_media_hear(m: *mut c_void, rate: c_int, from: c_double, seconds: c_double, why: *mut c_char, why_size: c_int) -> c_int;
    fn mps_media_hear_more(m: *mut c_void, seconds: c_double, again: c_int, out: *mut *const f32, channels: *mut c_int, why: *mut c_char, why_size: c_int) -> c_int;
}

/// as a WebP with losses (`rgba` not multiplied by its alpha); None: this FFmpeg can't
pub fn webp(rgba: &[u8], width: u32, height: u32, quality: i32) -> Option<Vec<u8>> {
    assert!(rgba.len() == width as usize * height as usize * 4);
    let mut p = std::ptr::null_mut();
    // Safety: the picture is as large as it says; what comes back is ours to free
    unsafe {
        let n = mps_media_webp(rgba.as_ptr(), width as c_int, height as c_int, quality, &mut p);
        let bytes = (n > 0).then(|| std::slice::from_raw_parts(p, n as usize).to_vec());
        mps_media_bytes_free(p as *mut c_void);
        bytes
    }
}

/// names in lower case
pub type Tags = BTreeMap<String, String>;

pub struct Track {
    /// mpv's words: "video", "audio", "sub"
    pub kind: &'static str,
    /// counted as mpv does, for each kind from 1
    pub id: u32,
    pub codec: String,
    pub default: bool,
    pub forced: bool,
    /// a picture that comes with the file, not a video
    pub cover: bool,
    pub size: Option<(i32, i32)>,
    pub fps: Option<f64>,
    pub channels: Option<i32>,
    pub samplerate: Option<i32>,
    pub tags: Tags,
}

pub struct Info {
    pub format: String,
    pub duration: Option<f64>,
    pub tags: Tags,
    pub tracks: Vec<Track>,
    /// seconds and title
    pub chapters: Vec<(f64, Option<String>)>,
    pub cover: bool,
}

extern "C" fn take_tag(ctx: *mut c_void, key: *const c_char, value: *const c_char) {
    // Safety: `ctx` is the map given along; both texts are FFmpeg's, and end in a 0
    let (map, k, v) = unsafe { (&mut *(ctx as *mut Tags), CStr::from_ptr(key), CStr::from_ptr(value)) };
    map.insert(k.to_string_lossy().to_lowercase(), v.to_string_lossy().into_owned());
}

/// an open file
struct File(*mut c_void);

// Safety: nothing in it belongs to a thread; one uses it at a time
unsafe impl Send for File {}

impl Drop for File {
    fn drop(&mut self) {
        // Safety: opened by `open`, freed once
        unsafe { mps_media_free(self.0) }
    }
}

fn said(why: &[c_char]) -> String {
    // Safety: av_strerror always ends it in a 0, and it starts as zeros
    unsafe { CStr::from_ptr(why.as_ptr()) }.to_string_lossy().into_owned()
}

impl File {
    fn open(path: &Path) -> Result<File, String> {
        // (opening a pipe would wait for the other end)
        let f = crate::host::trust::held::open(path, libc::O_RDONLY | libc::O_NONBLOCK).map_err(|e| e.to_string())?;
        if !f.metadata().map_err(|e| e.to_string())?.is_file() {
            return Err("not a file".into());
        }
        let mut why = [0 as c_char; 128];
        // Safety: the C side owns the descriptor from here
        let m = unsafe { mps_media_open(f.into_raw_fd(), PATIENCE, why.as_mut_ptr(), why.len() as c_int) };
        if m.is_null() { Err(said(&why)) } else { Ok(File(m)) }
    }

    fn tags(&self, read: impl FnOnce(*mut c_void, TagFn, *mut c_void)) -> Tags {
        let mut t = Tags::new();
        read(self.0, take_tag, &mut t as *mut Tags as *mut c_void);
        t
    }

    fn info(&self) -> Info {
        let m = self.0;
        // Safety: the indices are in range, and FFmpeg's texts last as long as the file
        unsafe {
            let format = CStr::from_ptr(mps_media_format(m)).to_string_lossy().into_owned();
            let mut tags = self.tags(|m, f, c| mps_media_tags(m, f, c));
            let (mut tracks, mut counts) = (vec![], [0u32; 3]);
            for i in 0..mps_media_tracks(m) {
                let mut t: RawTrack = std::mem::zeroed();
                mps_media_track(m, i, &mut t);
                let Some(kind) = usize::try_from(t.kind).ok().filter(|k| *k < 3) else { continue };
                counts[kind] += 1;
                let some = |n: c_int| (n > 0).then_some(n);
                tracks.push(Track {
                    kind: ["video", "audio", "sub"][kind],
                    id: counts[kind],
                    codec: CStr::from_ptr(t.codec).to_string_lossy().into_owned(),
                    default: t.is_default != 0,
                    forced: t.forced != 0,
                    cover: t.cover != 0,
                    size: (kind == 0 && t.w > 0 && t.h > 0).then_some((t.w, t.h)),
                    fps: (kind == 0 && t.cover == 0 && t.fps > 0.0).then_some(t.fps),
                    channels: some(t.channels),
                    samplerate: some(t.samplerate),
                    tags: self.tags(|m, f, c| mps_media_track_tags(m, i, f, c)),
                });
            }
            // (Ogg has an album's tags on the sound, not on the file)
            if format == "ogg" {
                if let Some(a) = tracks.iter().find(|t| t.kind == "audio") {
                    for (k, v) in &a.tags {
                        tags.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
            }
            let chapters = (0..mps_media_chapters(m))
                .map(|i| (mps_media_chapter(m, i).max(0.0), self.tags(|m, f, c| mps_media_chapter_tags(m, i, f, c)).remove("title")))
                .collect();
            let d = mps_media_duration(m);
            Info { format, duration: (d >= 0.0).then_some(d), tags, tracks, chapters, cover: !mps_media_cover(m, &mut 0).is_null() }
        }
    }

    fn cover(&self) -> Option<&[u8]> {
        let mut n = 0;
        // Safety: the picture lasts as long as the file
        unsafe {
            let p = mps_media_cover(self.0, &mut n);
            (!p.is_null()).then(|| std::slice::from_raw_parts(p, n as usize))
        }
    }

    fn frame(&self, at: At, exact: bool, max: u32, view: &View) -> Result<Pixels, String> {
        // Safety: as above; the pixels are copied before the file is used again
        unsafe {
            if mps_media_has_video(self.0) == 0 {
                return Err("there's no video in it".into());
            }
            let t = match at {
                At::Seconds(t) => t,
                At::Percent(p) => match mps_media_duration(self.0) {
                    d if d >= 0.0 => d * p / 100.0,
                    _ => return Err("its length isn't known, so a percentage of it isn't either".into()),
                },
            };
            let (mut f, mut why): (RawFrame, _) = (std::mem::zeroed(), [0 as c_char; 128]);
            let [x, y, w, h] = view.crop.unwrap_or_default();
            let view = RawView { x, y, w, h, aspect: view.aspect.unwrap_or(0.0), turn: view.rotate.map_or(-1, c_int::from) };
            if mps_media_frame(self.0, t, exact as c_int, max as c_int, &view, PATIENCE, &mut f, why.as_mut_ptr(), why.len() as c_int) < 0 {
                return Err(said(&why));
            }
            let (w, h) = (f.w as u32, f.h as u32);
            let rgba = std::slice::from_raw_parts(f.rgba, w as usize * h as usize * 4).to_vec();
            let img = image::RgbaImage::from_raw(w, h, rgba).ok_or("a picture of an odd size")?;
            Ok(Pixels::new(match f.turn {
                90 => image::imageops::rotate90(&img),
                180 => image::imageops::rotate180(&img),
                270 => image::imageops::rotate270(&img),
                _ => img,
            }))
        }
    }

    /// the times of the frames, or only the keyframes, from `from` to `to`, in order
    fn times(&self, from: f64, to: f64, keyframes: bool) -> Result<Vec<f64>, String> {
        let (mut times, mut why) = (Vec::new(), [0 as c_char; 128]);
        // Safety: the list outlives the call, which is all that uses it
        let r = unsafe {
            if mps_media_has_video(self.0) == 0 {
                return Err("there's no video in it".into());
            }
            mps_media_times(self.0, from, to, keyframes.into(), PATIENCE, take_time, &mut times as *mut Vec<f64> as *mut c_void, why.as_mut_ptr(), why.len() as c_int)
        };
        if r < 0 {
            return Err(said(&why));
        }
        // (shown in another order than read, with B-frames)
        times.sort_by(f64::total_cmp);
        times.dedup();
        Ok(times)
    }

    fn picture(&self, p: &Picture) -> Result<Pixels, String> {
        match p.what {
            What::Cover => crate::ui::decode_image(self.cover().ok_or("there's no cover in it")?, p.max),
            What::Frame { at, exact } => self.frame(at, exact, p.max, &p.view),
        }
    }
}

/// all of a file's sound at once, left and right by turns, `rate` of them a second; `most`: seconds
pub fn sound(path: &Path, rate: u32, most: f64) -> Result<Vec<[f32; 2]>, String> {
    let f = File::open(path)?;
    let (mut p, mut channels, mut why) = (std::ptr::null(), 0, [0 as c_char; 128]);
    // Safety: what comes back is as long as it says, and there as long as the file
    unsafe {
        let n = mps_media_sound(f.0, rate as c_int, most, 4.0, &mut p, &mut channels, why.as_mut_ptr(), why.len() as c_int);
        if n < 0 {
            return Err(said(&why));
        }
        Ok(both(p, n, channels).collect())
    }
}

/// left and right of `n` samples with that many channels.
/// Safety: they're there
unsafe fn both<'a>(p: *const f32, n: c_int, channels: c_int) -> impl Iterator<Item = [f32; 2]> + 'a {
    let all = if n == 0 { &[][..] } else { std::slice::from_raw_parts(p, n as usize * channels as usize) };
    all.chunks_exact(channels.max(1) as usize).map(|c| [c[0], c[c.len() - 1]])
}

/// a file's sound, read as it's needed
pub struct Hearing(File);

impl Hearing {
    /// from `from` seconds on
    pub fn open(path: &Path, rate: u32, from: f64) -> Result<Hearing, String> {
        let f = File::open(path)?;
        let mut why = [0 as c_char; 128];
        // Safety: it's open
        if unsafe { mps_media_hear(f.0, rate as c_int, from, PATIENCE, why.as_mut_ptr(), why.len() as c_int) } < 0 { Err(said(&why)) } else { Ok(Hearing(f)) }
    }
    /// how long the file says it is
    pub fn seconds(&self) -> Option<f64> {
        // Safety: as above
        let d = unsafe { mps_media_duration(self.0 .0) };
        (d >= 0.0).then_some(d)
    }
    /// adds the next piece to `to`; false: there's no more. `again`: it starts over then
    pub fn more(&mut self, again: bool, to: &mut Vec<[f32; 2]>) -> Result<bool, String> {
        let (mut p, mut channels, mut why) = (std::ptr::null(), 0, [0 as c_char; 128]);
        // Safety: what comes back is copied before the next call
        unsafe {
            let n = mps_media_hear_more(self.0 .0, PATIENCE, again as c_int, &mut p, &mut channels, why.as_mut_ptr(), why.len() as c_int);
            if n < 0 {
                return Err(said(&why));
            }
            to.extend(both(p, n, channels));
            Ok(n > 0)
        }
    }
}

pub fn info(path: &Path) -> Result<Info, String> {
    File::open(path).map(|f| f.info()).map_err(|e| format!("{}: {e}", path.display()))
}

/// the times of its video's frames, or only the keyframes, from `from` to `to` seconds
pub fn times(path: &Path, from: f64, to: f64, keyframes: bool) -> Result<Vec<f64>, String> {
    File::open(path).and_then(|f| f.times(from, to, keyframes)).map_err(|e| format!("{}: {e}", path.display()))
}

/// How many frames a second its video really has about `at` seconds, from when they're shown. What the file says of
/// itself (`Info::fps`) is one number for all of it, and some change on the way: 25.42 is what 23.976 and 29.97 made together
pub fn frame_rate(path: &Path, at: f64) -> Result<f64, String> {
    const AROUND: f64 = 5.0;
    let f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let said = f.info().tracks.iter().find_map(|t| t.fps);
    let times = f.times((at - AROUND).max(0.0), at + AROUND, false).map_err(|e| format!("{}: {e}", path.display()))?;
    rate_of(&times, said).or(said).ok_or_else(|| format!("{}: its frame rate can't be told", path.display()))
}

/// the rate of frames shown at `times`; `said`: what the file says. None: too few to tell
fn rate_of(times: &[f64], said: Option<f64>) -> Option<f64> {
    const USUAL: [f64; 11] = [24000.0 / 1001.0, 24.0, 25.0, 30000.0 / 1001.0, 30.0, 48.0, 50.0, 60000.0 / 1001.0, 60.0, 120000.0 / 1001.0, 120.0];
    let mut gaps: Vec<f64> = times.windows(2).map(|w| w[1] - w[0]).collect();
    if gaps.len() < 10 {
        return None;
    }
    // (frames left out or shown for longer don't count, nor those of another rate: only what a whole millisecond rounds away)
    gaps.sort_by(f64::total_cmp);
    let middle = gaps[gaps.len() / 2];
    let alike: Vec<f64> = gaps.into_iter().filter(|g| (g - middle).abs() < middle * 0.1 + 0.001).collect();
    let rate = alike.len() as f64 / alike.iter().sum::<f64>();
    // (times are often whole milliseconds, which would add up over an hour of frames: what it's meant to be)
    Some(said.into_iter().chain(USUAL).find(|r| (rate / r - 1.0).abs() < 0.0003).unwrap_or(rate))
}

// ---------------------------------------------------------------- pictures

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum At {
    Seconds(f64),
    Percent(f64),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum What {
    Cover,
    /// `exact`: not the keyframe before it
    Frame { at: At, exact: bool },
}

/// how a frame is taken; what's None is as the file says
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct View {
    /// x, y, width and height, in the video's own pixels, before the rest
    pub crop: Option<[i32; 4]>,
    /// width through height of what's left, before it's turned
    pub aspect: Option<f64>,
    /// degrees clockwise: 0, 90, 180 or 270
    pub rotate: Option<u16>,
}

/// a picture in a media file: which, not its pixels
#[derive(Clone, PartialEq, Debug)]
pub struct Picture {
    /// as the plugin gave it; where it's asked for, it's a path that was checked
    pub path: PathBuf,
    pub what: What,
    pub view: View,
    /// the longest side it may have
    pub max: u32,
    /// on disk, for the next time (kept.rs)
    pub keep: bool,
}

impl Picture {
    /// the file encoded as `to`'s name says
    pub fn encoded(&self, to: &Path) -> Result<Vec<u8>, String> {
        let ext = to.extension().unwrap_or_default().to_string_lossy().to_lowercase();
        if !["jpg", "jpeg", "png", "webp"].contains(&ext.as_str()) {
            return Err(format!("{}: pictures are saved as .jpg, .png or .webp", to.display()));
        }
        let p = File::open(&self.path).and_then(|f| f.picture(self)).map_err(|e| format!("{}: {e}", self.path.display()))?;
        p.encode(&ext)
    }
}

/// which picture of the interface it's for: an image, or a shader's input
pub type For = (Id, Option<usize>);
pub type Tell = Box<dyn FnOnce(Result<Arc<Pixels>, String>) + Send>;

struct Want {
    who: For,
    picture: Picture,
    tell: Tell,
}

/// a file kept open, and which it was when it was opened
struct Kept {
    path: PathBuf,
    was: (u64, u64, i64, i64),
    file: File,
    since: Instant,
}

#[derive(Default)]
struct Shelf {
    wants: Vec<Want>,
    kept: Vec<Kept>,
    threads: usize,
}

/// reads pictures in the background. What's asked for last comes first (a list that's scrolled
/// shows what's in sight now), and an element's newer wish replaces one that still waits
#[derive(Clone, Default)]
pub struct Pictures(Arc<(Mutex<Shelf>, Condvar)>);

fn identity(path: &Path) -> (u64, u64, i64, i64) {
    std::fs::metadata(path).map(|m| (m.dev(), m.ino(), m.mtime(), m.mtime_nsec())).unwrap_or_default()
}

impl Pictures {
    pub fn want(&self, who: For, picture: Picture, tell: Tell) {
        let (shelf, bell) = &*self.0;
        let mut s = shelf.lock().unwrap();
        s.wants.retain(|w| w.who != who);
        s.wants.push(Want { who, picture, tell });
        if s.threads < THREADS {
            let me = self.clone();
            if std::thread::Builder::new().name("pictures".into()).spawn(move || me.work()).is_ok() {
                s.threads += 1;
            }
        }
        bell.notify_one();
    }

    /// drops the wishes of elements that are gone, if they still wait
    pub fn forget(&self, gone: &[Id]) {
        if gone.is_empty() {
            return;
        }
        self.0.0.lock().unwrap().wants.retain(|w| !gone.contains(&w.who.0));
    }

    fn work(&self) {
        let mut store: Option<Option<kept::Store>> = None;
        // playing comes first (a thread's own on Linux, and that of those it starts: FFmpeg's)
        // Safety: a plain call; 0 is this thread
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) };
        let (shelf, bell) = &*self.0;
        loop {
            let (want, kept) = {
                let mut s = shelf.lock().unwrap();
                loop {
                    if let Some(w) = s.wants.pop() {
                        let k = s.kept.iter().position(|k| k.path == w.picture.path).map(|i| s.kept.remove(i));
                        break (w, k);
                    }
                    let old: Vec<Kept> = { s.kept.extract_if(.., |k| k.since.elapsed() >= KEPT).collect() };
                    if !old.is_empty() {
                        // (closing them without holding anyone up)
                        drop(s);
                        drop(old);
                        s = shelf.lock().unwrap();
                        continue;
                    }
                    s = if s.kept.is_empty() { bell.wait(s).unwrap() } else { bell.wait_timeout(s, KEPT / 4).unwrap().0 };
                }
            };
            let path = want.picture.path.clone();
            let name = |e: String| format!("{}: {e}", path.display());
            let was = identity(&path);
            let store = if want.picture.keep { store.get_or_insert_with(kept::Store::open).as_ref() } else { None };
            let place = store.and_then(|s| Some((s, kept::key(&std::fs::metadata(&path).ok()?, want.picture.what, &want.picture.view))));
            if let Some(p) = place.as_ref().and_then(|(s, k)| crate::ui::decode_image(&s.get(k, want.picture.max)?, want.picture.max).ok()) {
                (want.tell)(Ok(Arc::new(p)));
                if let Some(k) = kept {
                    shelf.lock().unwrap().kept.push(k);
                }
                continue;
            }
            let file = match kept.filter(|k| k.was == was) {
                Some(k) => k.file,
                None => match File::open(&path) {
                    Ok(f) => f,
                    Err(e) => {
                        (want.tell)(Err(name(e)));
                        continue;
                    }
                },
            };
            let picture = match &place {
                None => file.picture(&want.picture),
                // a larger one is kept, and this one made from it
                Some((s, k)) => file.picture(&Picture { max: want.picture.max.max(kept::SIDE), ..want.picture.clone() }).map(|large| {
                    let side = want.picture.max.max(kept::SIDE);
                    if let Ok(bytes) = large.encode_small(kept::QUALITY) {
                        s.put(k, side, large.width.max(large.height) < side, &bytes);
                    }
                    if large.width.max(large.height) > want.picture.max { large.smaller(want.picture.max) } else { large }
                }),
            };
            (want.tell)(picture.map(Arc::new).map_err(name));
            let mut s = shelf.lock().unwrap();
            s.kept.push(Kept { path, was, file, since: Instant::now() });
            let gone = if s.kept.len() > MOST_KEPT { Some(s.kept.remove(0)) } else { None };
            drop(s);
            drop(gone);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_rate_is_the_frames_not_what_the_file_says() {
        // (whole milliseconds, as Matroska has them; from late in the file)
        let at = |fps: f64, n: usize| (0..n).map(|i| ((i as f64 / fps + 1300.0) * 1000.0).round() / 1000.0).collect::<Vec<_>>();
        assert_eq!(super::rate_of(&at(24000.0 / 1001.0, 240), Some(25.42)), Some(24000.0 / 1001.0));
        assert_eq!(super::rate_of(&at(24.0, 240), Some(23.976)), Some(24.0));
        // (an unusual one that's right stays as it's said)
        assert_eq!(super::rate_of(&at(18.5, 180), Some(18.5)), Some(18.5));
        // (frames left out)
        let mut gone = at(25.0, 250);
        gone.drain(60..90);
        assert_eq!(super::rate_of(&gone, None), Some(25.0));
        assert_eq!(super::rate_of(&at(25.0, 5), Some(25.0)), None);
        assert_eq!(super::rate_of(&at(120.0, 600), None), Some(120.0));
        // (it changes on the way: that of most)
        let (mut both, then) = (at(30000.0 / 1001.0, 60), at(24000.0 / 1001.0, 200));
        let end = both[59] - then[0] + 0.033;
        both.extend(then.iter().map(|t| t + end));
        assert_eq!(super::rate_of(&both, Some(25.42)), Some(24000.0 / 1001.0));
    }


    #[test]
    fn what_is_no_media() {
        let e = |p: &str| info(Path::new(p)).err().unwrap();
        assert!(e("/proc").contains("not a file"));
        assert!(e("/nowhere/x.mkv").contains("No such file"));
        assert!(e(concat!(env!("CARGO_MANIFEST_DIR"), "/src/media/mod.rs")).contains("Invalid data"));
    }
}
