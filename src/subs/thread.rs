//! The subtitles thread: follows mpv's properties, and draws each track's lines for their frame.

use crate::mpv::{Handle, PVal};
use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, c_int, c_void, CString};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use super::color::{color_fix, Matrix};
use super::libass::{cstr, mps_sub_add_fonts, mps_sub_configure, mps_sub_events, mps_sub_header, mps_sub_matrix, mps_sub_new, mps_sub_open, mps_sub_render, CEvent, Conf, Script, Style};
use super::lines::{belongs, lines, stripped, CUT, Line};
use super::sheet::{add_piece, pack, Sheet};
use super::{forced_only, pics, send, Avoid, CHOOSING, DELAY, DRAWN, Drawing, FORCED, HIDDEN, Msg, OVERRIDE, PICTURE, POS, Picture, Piece, SCALE, SHOTS, SHOWING, SHOWN, SWITCHING, TEXT, TRACK, USERS, VISIBLE};

/// formats mpv turns into ASS without styles of their own, as FFmpeg names them
pub(super) const CONVERTED: &[&str] = &["subrip", "srt", "webvtt", "mov_text", "text", "subviewer", "subviewer1", "vplayer", "stl", "mpl2", "jacosub", "sami", "realtext", "pjs"];

/// formats that are pictures, and those of them drawn here
pub(super) const PICTURES: &[&str] = &["hdmv_pgs_subtitle", "dvd_subtitle", "dvb_subtitle", "xsub"];

pub(super) const READ: &[&str] = &["hdmv_pgs_subtitle", "dvd_subtitle"];

/// the header FFmpeg's converters give: only its size and style names matter (mpv's style
/// options replace the rest)
pub(super) const CONVERTED_HEADER: &str = "[Script Info]\nScriptType: v4.00+\nPlayResX: 384\nPlayResY: 288\nScaledBorderAndShadow: yes\nYCbCr Matrix: None\n\n\
[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: Default,Arial,16,&Hffffff,&Hffffff,&H0,&H0,0,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1\n\n\
[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

/// what a script is opened with: when any of it changes, it's opened again
#[derive(Clone, PartialEq)]
pub(super) struct Source {
    pub(super) track: String,
    pub(super) header: String,
    /// drawn in the user's style: not ASS itself, or without its styles (`strip`)
    pub(super) converted: bool,
    pub(super) strip: bool,
    /// files whose attached fonts it may use
    pub(super) files: Vec<String>,
    /// options that only apply when it's opened
    pub(super) hard: Vec<PVal>,
}

/// the same for picture subtitles
#[derive(Clone, PartialEq)]
pub(super) struct PicSource {
    pub(super) path: String,
    pub(super) index: i32,
    pub(super) codec: String,
    /// milliseconds (sub-fix-timing)
    pub(super) join: i32,
}

/// with no frame coming, how long until a change applies anyway (paused, or music)
pub(super) const NO_FRAME: Duration = Duration::from_millis(100);

/// a playback time this soon after a frame is that frame's
pub(super) const SAME_FRAME: Duration = Duration::from_millis(5);

/// a track: its id, file and stream
pub(super) type HeaderOf = (i64, String, i32);

/// one of the two tracks that can be on
#[derive(Default)]
pub(super) struct Slot {
    pub(super) script: Option<Script>,
    pub(super) source: Option<Source>,
    /// picture subtitles, and the file, stream and so on they're from
    pub(super) pics: Option<(PicSource, pics::Pictures)>,
    /// what the last drawing of them was: the event, and where
    pub(super) drawn: (u64, Vec<[i32; 4]>),
    pub(super) fix: Option<(Matrix, Matrix)>,
    /// the lines showing, and newer ones that are for the next frame
    pub(super) lines: Vec<Line>,
    pub(super) held: Option<Vec<Line>>,
    /// the boxes to avoid that the lines showing ran into and were moved for
    pub(super) cleared: Vec<[f32; 4]>,
    /// the lines libass has
    pub(super) given: Vec<Line>,
    /// to do: the lines have changed
    pub(super) relist: bool,
    pub(super) last: Option<Arc<Drawing>>,
}

pub(super) struct Subs {
    pub(super) mpv: Handle,
    pub(super) props: HashMap<&'static str, PVal>,
    /// the user's own sub-forced-events-only, and what it was last set to here
    pub(super) forced: bool,
    pub(super) set: bool,
    pub(super) slots: [Slot; 2],
    /// the second track's script header, if that's needed, and which track it's of
    pub(super) header: Option<(HeaderOf, Option<String>)>,
    pub(super) frame: u64,
    pub(super) frame_at: Instant,
    /// the frame's playback time in seconds
    pub(super) pts: Option<f64>,
    pub(super) due: Option<Instant>,
    pub(super) window: (u32, u32),
    /// what to make room for (as asked, and what of it still counts), and the next time one goes
    pub(super) avoid: Vec<Avoid>,
    pub(super) avoiding: Vec<[f32; 4]>,
    pub(super) release: Option<Instant>,
    /// to do: the source may have changed, the options have, the room to make has, draw
    pub(super) look: bool,
    pub(super) configure: bool,
    pub(super) recheck: bool,
    pub(super) render: bool,
    pub(super) next_id: u64,
    pub(super) complained: HashSet<String>,
    /// with MPS_STATS: drawings, new ones, late ones, the slowest
    pub(super) stats: Option<(u32, u32, u32, Duration)>,
}

impl Subs {
    pub(super) fn new(mpv: Handle, forced: bool) -> Subs {
        Subs {
            mpv,
            props: HashMap::new(),
            forced,
            set: forced,
            slots: Default::default(),
            header: None,
            frame: 0,
            frame_at: Instant::now(),
            pts: None,
            due: None,
            window: (0, 0),
            avoid: vec![],
            avoiding: vec![],
            release: None,
            look: true,
            configure: true,
            recheck: false,
            render: false,
            next_id: 1,
            complained: HashSet::new(),
            stats: std::env::var_os("MPS_STATS").map(|_| Default::default()),
        }
    }

    pub(super) fn run(mut self, rx: Receiver<Msg>) {
        loop {
            let m = match self.due.into_iter().chain(self.release).min() {
                Some(t) => rx.recv_timeout(t.saturating_duration_since(Instant::now())),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match m {
                Ok(Msg::Quit) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(m) => self.take(m),
                Err(RecvTimeoutError::Timeout) if self.release.is_some_and(|t| t <= Instant::now()) => self.room(),
                Err(RecvTimeoutError::Timeout) => {
                    // (no frame came: what was for it applies to the one on screen)
                    self.due = None;
                    self.pts = self.num("time-pos").or(self.pts);
                    self.use_held();
                    self.render = true;
                }
            }
            while let Ok(m) = rx.try_recv() {
                if matches!(m, Msg::Quit) {
                    return;
                }
                // (a frame is drawn before the next one's news is taken in)
                if matches!(m, Msg::Frame(_)) && self.render {
                    self.work();
                }
                self.take(m);
            }
            self.work();
        }
    }

    pub(super) fn take(&mut self, m: Msg) {
        match m {
            Msg::Prop(name, v) => self.prop(name, v),
            Msg::Frame(n) => {
                self.frame = n;
                self.frame_at = Instant::now();
                self.pts = self.num("time-pos").or(self.pts);
                self.due = None;
                self.use_held();
                self.render = true;
            }
            Msg::Window(w, h) => {
                self.window = (w, h);
                self.configure = true;
            }
            Msg::Placed => self.configure = true,
            Msg::Pictures => {
                self.look = true;
                self.render = true;
            }
            Msg::Avoid(a) => {
                self.avoid = a;
                self.room();
            }
            Msg::Forced(on) => {
                self.forced = on;
                self.look = true;
                self.render = true;
            }
            Msg::ShotDone => {
                let _switching = SWITCHING.lock().unwrap();
                if SHOTS.load(Ordering::SeqCst) == 0 {
                    forced_only(self.mpv, self.set, self.pictures());
                }
                self.look = true;
            }
            Msg::Quit => {}
        }
    }

    pub(super) fn prop(&mut self, name: &'static str, mut v: PVal) {
        if v == PVal::Nil && name.starts_with("current-tracks/") {
            // (really off, or only being chosen again?)
            let _choosing = CHOOSING.lock().unwrap();
            v = self.mpv.get(name).unwrap_or(PVal::Nil);
        }
        match name {
            "time-pos" => {
                let soon = self.frame_at.elapsed() < SAME_FRAME;
                let gone = matches!(v, PVal::Nil);
                self.props.insert(name, v);
                if soon && !gone {
                    self.pts = self.num("time-pos");
                    self.render = true;
                } else if !gone {
                    self.due = Some(Instant::now() + NO_FRAME);
                }
                return;
            }
            _ if TEXT.contains(&name) => {
                let i = (name == TEXT[1]) as usize;
                // (none while seeking: the old picture stays until the next frame)
                let PVal::Str(t) = v else {
                    self.slots[i].held = Some(vec![]);
                    return;
                };
                let new = lines(&t);
                let now = self.pts.is_some_and(|p| belongs(&new, &self.slots[i].lines, self.ms(i, p), self.slack(i)));
                let slot = &mut self.slots[i];
                if now {
                    slot.held = None;
                    slot.lines = new;
                    slot.relist = true;
                } else {
                    slot.held = Some(new);
                    self.due = Some(Instant::now() + NO_FRAME);
                }
                return;
            }
            FORCED => {
                let now = matches!(v, PVal::Bool(true));
                if now != self.set && SHOTS.load(Ordering::SeqCst) == 0 {
                    // (changed by the user or a plugin: what they want from now on)
                    self.forced = now;
                    self.set = now;
                    USERS.store(now, Ordering::Relaxed);
                }
                self.look = true;
            }
            _ if VISIBLE.contains(&name) => self.render = true,
            _ => {
                self.look = true;
                self.configure = true;
            }
        }
        self.props.insert(name, v);
    }

    /// which of the boxes to avoid still count
    pub(super) fn room(&mut self) {
        let now = Instant::now();
        self.avoid.retain(|a| a.until.is_none_or(|u| u > now));
        self.release = self.avoid.iter().filter_map(|a| a.until).min();
        let rects: Vec<[f32; 4]> = self.avoid.iter().map(|a| a.rect).collect();
        if rects != self.avoiding {
            self.avoiding = rects;
            // (from where they'd be with nothing in the way)
            for slot in &mut self.slots {
                slot.cleared.clear();
                slot.relist = true;
            }
            self.recheck = true;
        }
    }

    pub(super) fn use_held(&mut self) {
        for slot in &mut self.slots {
            if let Some(l) = slot.held.take().filter(|l| *l != slot.lines) {
                slot.lines = l;
                slot.relist = true;
            }
        }
    }

    pub(super) fn num(&self, name: &str) -> Option<f64> {
        match self.props.get(name)? {
            PVal::Num(n) => Some(*n),
            PVal::Int(i) => Some(*i as f64),
            PVal::Str(s) => s.parse().ok(),
            _ => None,
        }
    }
    pub(super) fn int(&self, name: &str) -> c_int {
        self.num(name).unwrap_or(0.0) as c_int
    }
    pub(super) fn on(&self, name: &str) -> bool {
        matches!(self.props.get(name), Some(PVal::Bool(true)))
    }
    pub(super) fn text(&self, name: &str) -> &str {
        match self.props.get(name) {
            Some(PVal::Str(s)) => s,
            // (mpv gives the yes and no of an option with more choices as true and false)
            Some(PVal::Bool(true)) => "yes",
            Some(PVal::Bool(false)) => "no",
            _ => "",
        }
    }
    pub(super) fn field<'a>(&'a self, map: &str, key: &str) -> Option<&'a PVal> {
        match self.props.get(map)? {
            PVal::Map(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub(super) fn video(&self, key: &str) -> f64 {
        match self.field("video-params", key) {
            Some(PVal::Int(i)) => *i as f64,
            Some(PVal::Num(n)) => *n,
            _ => 0.0,
        }
    }
    /// #AARRGGBB as libass has colours
    pub(super) fn color(&self, name: &str) -> u32 {
        let t = self.text(name).trim_start_matches('#');
        let v = u32::from_str_radix(t, 16).unwrap_or(0xffff_ffff);
        let v = if t.len() == 6 { v | 0xff00_0000 } else { v };
        (v << 8) | (255 - (v >> 24))
    }
    pub(super) fn override_mode(&self, i: usize) -> c_int {
        match self.text(OVERRIDE[i]) {
            "no" => 0,
            // (strip: the styles are the user's then, see Source.converted)
            "yes" | "strip" => 1,
            "force" => 3,
            _ => 2,
        }
    }
    /// whether a track is drawn as plain text
    pub(super) fn strip(&self, i: usize) -> bool {
        !self.on("sub-ass") || self.text(OVERRIDE[i]) == "strip"
    }
    pub(super) fn codec(&self, i: usize) -> Option<&str> {
        match self.field(TRACK[i], "codec") {
            Some(PVal::Str(c)) => Some(c),
            _ => None,
        }
    }

    /// a playback time in the subtitles' own time
    pub(super) fn seconds(&self, i: usize, pts: f64) -> f64 {
        let mut speed = self.num("sub-speed").unwrap_or(1.0);
        let (fps, video) = (self.num("sub-fps").unwrap_or(0.0), self.num("container-fps").unwrap_or(0.0));
        if fps > 0.0 && video > 0.0 {
            speed *= fps / video;
        }
        (pts - self.num(DELAY[i]).unwrap_or(0.0)) / speed
    }
    pub(super) fn ms(&self, i: usize, pts: f64) -> i64 {
        (self.seconds(i, pts) * 1000.0 + 1e-6).floor() as i64
    }
    /// how far mpv may stretch a line over a gap (sub-fix-timing)
    pub(super) fn slack(&self, i: usize) -> i64 {
        if self.on("sub-fix-timing") && self.override_mode(i) != 0 {
            self.int("sub-fix-timing-threshold") as i64
        } else {
            0
        }
    }

    /// why mpv has to draw the subtitles that are on, if it does (empty: it isn't clear yet)
    pub(super) fn not_ours(&self) -> Option<String> {
        let why: Vec<String> = (0..2).filter_map(|i| self.track_not_ours(i)).collect();
        why.iter().find(|w| !w.is_empty()).or(why.first()).cloned()
    }

    pub(super) fn track_not_ours(&self, i: usize) -> Option<String> {
        let codec = self.codec(i)?;
        let pictures = READ.contains(&codec);
        if codec != "ass" && !CONVERTED.contains(&codec) && !pictures {
            return Some(format!("{codec} subtitles"));
        }
        if pictures {
            return self.pictures_not_ours(i);
        }
        if matches!(self.text("play-direction"), "-" | "backward") {
            return Some("subtitles played backwards".into());
        }
        if i == 1 && codec == "ass" && !self.strip(i) {
            // (mpv only gives the first track's header)
            if self.text("path").is_empty() || self.text("current-demuxer").is_empty() {
                return Some(String::new());
            }
            if !matches!(&self.header, Some((_, Some(_)))) {
                return Some("a second subtitle track whose styles can't be read from a local file".into());
            }
        }
        None
    }

    /// the same for a picture track
    pub(super) fn pictures_not_ours(&self, i: usize) -> Option<String> {
        if self.num("sub-gauss").unwrap_or(0.0) != 0.0 || self.on("sub-gray") {
            return Some("picture subtitles with sub-gauss or sub-gray".into());
        }
        // (their colours are the video's, and would need its tone mapping)
        if matches!(self.field("video-params", "gamma"), Some(PVal::Str(g)) if g == "pq" || g == "hlg") {
            return Some("picture subtitles over HDR video".into());
        }
        if matches!(self.text("play-direction"), "-" | "backward") {
            return Some("subtitles played backwards".into());
        }
        // (mpv's properties come one by one)
        if self.text("path").is_empty() || self.text("current-demuxer").is_empty() {
            return Some(String::new());
        }
        let Some(src) = self.wanted_pictures(i) else {
            return Some("picture subtitles that aren't in a local file".into());
        };
        match &self.slots[i].pics {
            Some((s, p)) if *s == src => match p.ready() {
                Some(Err(e)) => Some(format!("picture subtitles FFmpeg can't read here ({e})")),
                _ => None,
            },
            _ => None,
        }
    }

    /// the local file and stream a track can be read from
    pub(super) fn place_of(&self, i: usize) -> Option<(String, i32)> {
        let path = match self.field(TRACK[i], "external-filename") {
            Some(PVal::Str(f)) => f.as_str(),
            // (anything else is put together from several parts, with times of its own)
            _ if matches!(self.text("current-demuxer"), "mkv" | "lavf") => self.text("path"),
            _ => return None,
        };
        let Some(PVal::Int(index)) = self.field(TRACK[i], "ff-index") else { return None };
        (!path.is_empty() && !path.contains("://")).then(|| (path.to_string(), *index as i32))
    }

    /// the picture track that's on, if it can be read
    pub(super) fn wanted_pictures(&self, i: usize) -> Option<PicSource> {
        let codec = self.codec(i).filter(|c| READ.contains(c))?.to_string();
        let (path, index) = self.place_of(i)?;
        let join = if self.on("sub-fix-timing") { self.int("sub-fix-timing-threshold") } else { -1 };
        Some(PicSource { path, index, codec, join })
    }

    pub(super) fn id(&self, i: usize) -> Option<i64> {
        match self.field(TRACK[i], "id") {
            Some(PVal::Int(id)) => Some(*id),
            _ => None,
        }
    }

    /// reads the second track's header, if it's needed and wasn't read yet
    pub(super) fn find_header(&mut self) {
        let of = match (self.codec(1), self.strip(1), self.id(1), self.place_of(1)) {
            (Some("ass"), false, Some(id), Some((path, index))) => (id, path, index),
            _ => return self.header = None,
        };
        if self.header.as_ref().is_some_and(|h| h.0 == of) {
            return;
        }
        unsafe extern "C" fn got(ctx: *mut c_void, data: *const u8, len: c_int) {
            *(ctx as *mut Vec<u8>) = std::slice::from_raw_parts(data, len as usize).to_vec();
        }
        let mut data: Vec<u8> = vec![];
        unsafe { mps_sub_header(cstr(&of.1).as_ptr(), of.2, got, &mut data as *mut Vec<u8> as *mut c_void) };
        // (in another encoding, it's mpv that knows how to convert it)
        self.header = Some((of, String::from_utf8(data).ok().filter(|h| !h.is_empty())));
    }

    /// a playback time in the picture track's file
    pub(super) fn file_time(&self, i: usize, pts: f64) -> f64 {
        // (mpv starts the main file's times at 0, but not those of a subtitle file)
        let own = self.field(TRACK[i], "external-filename").is_some();
        let start = if own || !self.on("rebase-start-time") { 0.0 } else { self.num("demuxer-start-time").unwrap_or(0.0) };
        self.seconds(i, pts) + start
    }

    /// which tracks are pictures (see PICTURE)
    pub(super) fn pictures(&self) -> u32 {
        (0..2).map(|i| (self.codec(i).is_some_and(|c| PICTURES.contains(&c)) as u32) << i).sum()
    }

    /// the script that should be open
    pub(super) fn wanted(&self, i: usize) -> Option<Source> {
        let codec = self.codec(i).filter(|c| !PICTURES.contains(c))?;
        let strip = self.strip(i);
        let converted = codec != "ass" || strip;
        let header = match (codec, &self.header) {
            _ if strip => "",
            ("ass", _) if i == 0 => self.text("sub-ass-extradata"),
            ("ass", Some((_, Some(h)))) => h,
            ("ass", _) => "",
            _ => CONVERTED_HEADER,
        };
        if header.is_empty() && !strip {
            return None;
        }
        let mut files = vec![];
        if self.on("embeddedfonts") && self.on("sub-ass") {
            let mut add = |f: &str| {
                // (local files only: a stream would have to be opened a second time)
                if !f.is_empty() && !f.contains("://") && !files.iter().any(|x| x == f) {
                    files.push(f.to_string());
                }
            };
            add(self.text("path"));
            if let Some(PVal::List(l)) = self.props.get("track-list") {
                for t in l {
                    if let PVal::Map(m) = t {
                        if let Some((_, PVal::Str(f))) = m.iter().find(|(k, _)| k == "external-filename") {
                            add(f);
                        }
                    }
                }
            }
        }
        let hard = [OVERRIDE[i], "sub-ass-style-overrides", "sub-ass-styles", "embeddedfonts", "sub-fonts-dir", "sub-font-provider", "sub-glyph-limit", "sub-bitmap-max-size"];
        Some(Source {
            track: format!("{:?}", self.id(i)),
            header: header.to_string(),
            converted,
            strip,
            files,
            hard: hard.iter().map(|n| self.props.get(n).cloned().unwrap_or(PVal::Nil)).collect(),
        })
    }

    /// a path option's path, as mpv expands it ("~~/..." and the like)
    pub(super) fn path(&self, name: &str) -> Option<CString> {
        let p = self.text(name);
        if p.is_empty() {
            return None;
        }
        match self.mpv.command_node(&PVal::List(vec![PVal::Str("expand-path".into()), PVal::Str(p.into())])) {
            Ok(PVal::Str(s)) => Some(cstr(&s)),
            _ => Some(cstr(p)),
        }
    }

    pub(super) fn style(&self, font: &CString) -> Style {
        let side = |name: &str| match self.text(name) {
            "left" | "top" => -1,
            "right" | "bottom" => 1,
            _ => 0,
        };
        let n = |name: &str| self.num(name).unwrap_or(0.0);
        Style {
            font: font.as_ptr(),
            font_size: n("sub-font-size"),
            outline_size: n("sub-outline-size"),
            shadow_offset: n("sub-shadow-offset"),
            spacing: n("sub-spacing"),
            blur: n("sub-blur"),
            color: self.color("sub-color"),
            outline_color: self.color("sub-outline-color"),
            back_color: self.color("sub-back-color"),
            border_style: match self.text("sub-border-style") {
                "opaque-box" => 3,
                "background-box" => 4,
                _ => 1,
            },
            margin_x: self.int("sub-margin-x"),
            margin_y: self.int("sub-margin-y") + self.int("sub-margin-y-offset"),
            align_x: side("sub-align-x"),
            align_y: side("sub-align-y"),
            justify: match self.text("sub-justify") {
                "left" => 1,
                "center" => 2,
                "right" => 3,
                _ => 0,
            },
            bold: self.on("sub-bold") as c_int,
            italic: self.on("sub-italic") as c_int,
        }
    }

    pub(super) fn overrides(&self) -> Vec<String> {
        match self.props.get("sub-ass-style-overrides") {
            Some(PVal::List(l)) => l.iter().filter_map(|v| if let PVal::Str(s) = v { Some(s.clone()) } else { None }).collect(),
            _ => vec![],
        }
    }

    pub(super) fn open(&mut self, i: usize, src: &Source) -> Option<Script> {
        let dir = self.path("sub-fonts-dir");
        let p = unsafe { mps_sub_new(dir.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()), self.on("embeddedfonts") as c_int) };
        if p.is_null() {
            return None;
        }
        let s = Script(p);
        for f in &src.files {
            let r = unsafe { mps_sub_add_fonts(s.0, cstr(f).as_ptr()) };
            // (a file FFmpeg can't open has no fonts for us; mpv may still play it)
            if r < 0 && self.complained.insert(f.clone()) {
                eprintln!("[mps] subtitles: no embedded fonts from {f} (FFmpeg error {r})");
            }
        }
        let font = cstr(self.text("sub-font"));
        let over: Vec<CString> = self.overrides().iter().map(|o| cstr(o)).collect();
        let mut list: Vec<*const c_char> = over.iter().map(|o| o.as_ptr()).collect();
        list.push(std::ptr::null());
        let styles = self.path("sub-ass-styles");
        let provider = match self.text("sub-font-provider") {
            "none" => 1,
            "fontconfig" => 2,
            _ => 0,
        };
        let ok = unsafe {
            mps_sub_open(s.0, src.header.as_ptr() as *const c_char, src.header.len() as c_int, list.as_ptr(), styles.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()), &self.style(&font), self.override_mode(i), provider, self.int("sub-glyph-limit"), self.int("sub-bitmap-max-size"))
        };
        (ok != 0).then_some(s)
    }

    pub(super) fn configure(&mut self, i: usize) {
        let (Some(script), Some(src)) = (&self.slots[i].script, &self.slots[i].source) else { return };
        let (w, h) = self.window;
        let [left, right, top, bottom] = crate::video::place::space(w, h);
        let font = cstr(self.text("sub-font"));
        let n = |name: &str| self.num(name).unwrap_or(0.0);
        let c = Conf {
            w: w as c_int,
            h: h as c_int,
            left,
            right,
            top,
            bottom,
            video_w: self.video("w") as c_int,
            video_h: self.video("h") as c_int,
            video_par: self.video("par"),
            aspect_override: n("sub-ass-video-aspect-override"),
            pos: self.num(POS[i]).unwrap_or(100.0),
            scale: self.num(SCALE[i]).unwrap_or(1.0),
            line_spacing: n("sub-line-spacing"),
            converted: src.converted as c_int,
            style_override: self.override_mode(i),
            scale_with_window: self.on("sub-scale-with-window") as c_int,
            ass_scale_with_window: self.on("sub-ass-scale-with-window") as c_int,
            use_margins: self.on("sub-use-margins") as c_int,
            ass_use_margins: self.on("sub-ass-force-margins") as c_int,
            scale_by_window: self.on("sub-scale-by-window") as c_int,
            scale_signs: self.on("sub-scale-signs") as c_int,
            ass_justify: self.on("sub-ass-justify") as c_int,
            bidi_compat: self.on("sub-vsfilter-bidi-compat") as c_int,
            use_video_data: match self.text("sub-ass-use-video-data") {
                "none" => 0,
                "aspect-ratio" => 1,
                _ => 2,
            },
            hinting: match self.text("sub-hinting") {
                "light" => 1,
                "normal" => 2,
                "native" => 3,
                _ => 0,
            },
            shaper: (self.text("sub-shaper") != "simple") as c_int,
            own_playres: self.overrides().iter().any(|o| o.contains("PlayResX")) as c_int,
            style: self.style(&font),
        };
        unsafe { mps_sub_configure(script.0, &c) };
        let video = match self.field("video-params", "colormatrix") {
            Some(PVal::Str(s)) => s.as_str(),
            _ => "",
        };
        let full = matches!(self.field("video-params", "colorlevels"), Some(PVal::Str(s)) if s == "full");
        self.slots[i].fix = if src.converted { None } else { color_fix(self.text("sub-ass-vsfilter-color-compat"), unsafe { mps_sub_matrix(script.0) }, video, full) };
    }

    /// the part of the window that's clear of what the lines were moved for: left, top, right,
    /// bottom. Something wide is passed above or below, something tall at its side.
    pub(super) fn clear(&self, i: usize) -> Option<[f64; 4]> {
        let (w, h) = (self.window.0 as f64, self.window.1 as f64);
        let mut c = [0.0, 0.0, w, h];
        for r in &self.slots[i].cleared {
            let r = [r[0] as f64 * w, r[1] as f64 * h, r[2] as f64 * w, r[3] as f64 * h];
            let (across, after) = if r[2] - r[0] >= r[3] - r[1] { (1, r[1] + r[3] > h) } else { (0, r[0] + r[2] > w) };
            if after {
                c[across + 2] = c[across + 2].min(r[across]);
            } else {
                c[across] = c[across].max(r[across + 2]);
            }
        }
        (!self.slots[i].cleared.is_empty()).then_some(c)
    }

    /// boxes these pieces run into that the lines haven't been moved for
    pub(super) fn hits(&self, i: usize, pieces: &[Piece]) -> Vec<[f32; 4]> {
        let (w, h) = (self.window.0 as f32, self.window.1 as f32);
        let over = |r: &[f32; 4], p: &Piece| (p.x as f32) < r[2] * w && (p.x + p.w as i32) as f32 > r[0] * w && (p.y as f32) < r[3] * h && (p.y + p.h as i32) as f32 > r[1] * h;
        self.avoiding.iter().filter(|r| !self.slots[i].cleared.contains(r) && pieces.iter().any(|p| over(r, p))).copied().collect()
    }

    pub(super) fn give_events(&mut self, i: usize) {
        let slot = &mut self.slots[i];
        // (all new lines: they're placed afresh. One that stays keeps them where they are)
        if !slot.lines.iter().any(|l| slot.given.contains(l)) {
            slot.cleared.clear();
        }
        slot.given.clone_from(&slot.lines);
        let slot = &self.slots[i];
        let (Some(script), Some(src)) = (&slot.script, &slot.source) else { return };
        let lines = if src.strip { stripped(&slot.lines) } else { slot.lines.clone() };
        let text: Vec<[CString; 4]> = lines.iter().map(|l| [cstr(&l.style), cstr(&l.name), cstr(&l.effect), cstr(&l.text)]).collect();
        let mut ev: Vec<CEvent> = lines
            .iter()
            .zip(&text)
            .map(|(l, t)| CEvent {
                start: l.start,
                duration: l.end - l.start,
                layer: l.layer,
                margin_l: l.margins[0],
                margin_r: l.margins[1],
                margin_v: l.margins[2],
                style: t[0].as_ptr(),
                name: t[1].as_ptr(),
                effect: t[2].as_ptr(),
                text: t[3].as_ptr(),
            })
            .collect();
        let clear = self.clear(i);
        unsafe { mps_sub_events(script.0, ev.as_mut_ptr(), ev.len() as c_int, clear.as_ref().map_or(std::ptr::null(), |c| c.as_ptr())) };
    }

    pub(super) fn work(&mut self) {
        if std::mem::take(&mut self.look) {
            self.find_header();
            let others = self.not_ours();
            if let Some(why) = &others {
                if !why.is_empty() && self.complained.insert(why.clone()) {
                    println!("[mps] mpv draws {why} itself, as part of the video");
                }
            }
            let mut hide = others.is_none() && (0..2).any(|i| self.codec(i).is_some());
            let mut opening = false;
            for i in 0..2 {
                let src = self.wanted_pictures(i);
                let pics = self.slots[i].pics.as_ref();
                let same = src.is_some() && pics.map(|p| &p.0) == src.as_ref();
                // (one that can't be read stays, to be remembered)
                if !(same && (hide || pics.is_some_and(|(_, p)| matches!(p.ready(), Some(Err(_)))))) {
                    let new = src.filter(|_| hide).map(|w| {
                        let at = self.file_time(i, self.pts.or(self.num("time-pos")).unwrap_or(0.0));
                        let p = pics::Pictures::open(cstr(&w.path), w.index, cstr(&w.codec), at, w.join as f64 / 1000.0, || send(Msg::Pictures));
                        (w, p)
                    });
                    self.slots[i].pics = new;
                    self.slots[i].drawn = (0, vec![]);
                }
                opening |= self.slots[i].pics.as_ref().is_some_and(|(_, p)| p.ready().is_none());
            }
            // (until it's clear whether they can be read here, mpv's drawing stays as it is)
            if hide && opening {
                hide = self.set && !self.forced;
            }
            HIDDEN.store(hide && !self.forced, Ordering::Relaxed);
            let pictures = self.pictures();
            PICTURE.store(pictures, Ordering::Relaxed);
            let want = hide || self.forced;
            let switching = SWITCHING.lock().unwrap();
            if self.set != want && SHOTS.load(Ordering::SeqCst) == 0 {
                self.set = want;
                // (on: what it has decoded by now it draws to its end)
                forced_only(self.mpv, want, if want { 0 } else { pictures });
            }
            drop(switching);
            for (i, text) in TEXT.into_iter().enumerate() {
                let wanted = if hide { self.wanted(i) } else { None };
                if wanted == self.slots[i].source {
                    continue;
                }
                self.slots[i].script = None;
                self.slots[i].script = wanted.as_ref().and_then(|w| self.open(i, w));
                let before = std::mem::replace(&mut self.slots[i].source, wanted);
                let slot = &mut self.slots[i];
                if before.map(|s| s.track) != slot.source.as_ref().map(|s| s.track.clone()) {
                    // (the lines here may still be the other track's)
                    slot.held = None;
                    slot.lines = match self.mpv.get(text) {
                        Ok(PVal::Str(t)) => lines(&t),
                        _ => vec![],
                    };
                }
                slot.relist = true;
                self.configure = true;
            }
        }
        if self.window.0 == 0 || self.window.1 == 0 {
            return;
        }
        let mut fresh = false;
        if std::mem::take(&mut self.configure) {
            (fresh, self.render) = (true, true);
            for i in 0..2 {
                self.configure(i);
                // (the room to make is in the script's units, which just changed)
                self.slots[i].relist |= !self.slots[i].cleared.is_empty();
            }
        }
        for i in 0..2 {
            if std::mem::take(&mut self.slots[i].relist) {
                self.give_events(i);
                self.render = true;
            }
        }
        fresh |= std::mem::take(&mut self.recheck);
        if std::mem::take(&mut self.render) {
            self.draw(fresh);
        }
    }

    /// the pictures showing at `pts`, placed in the window (the same drawing as last time if
    /// nothing changed)
    pub(super) fn draw_pictures(&mut self, i: usize, pts: f64) -> Option<Arc<Drawing>> {
        let t = self.file_time(i, pts);
        let (id, size, all) = self.slots[i].pics.as_ref()?.1.at(t)?;
        // (mpv draws forced ones: see the top)
        let pics: Vec<&pics::Pic> = all.iter().filter(|p| !p.forced).collect();
        let (w, h) = (self.window.0 as i32, self.window.1 as i32);
        let styled = self.override_mode(i) != 0;
        let placing = pics::Placing {
            window: (w, h),
            space: crate::video::place::space(self.window.0, self.window.1),
            video: (self.video("w") as i32, self.video("h") as i32),
            video_par: self.video("par"),
            dvd: self.slots[i].pics.as_ref()?.0.codec == "dvd_subtitle",
            stretch_dvd: self.on("stretch-dvd-subs"),
            stretch: self.on("stretch-image-subs-to-screen"),
            video_res: self.on("image-subs-video-resolution"),
            pos: if styled { self.num(POS[i]).unwrap_or(100.0) as f32 } else { 100.0 },
            scale: if styled { self.num(SCALE[i]).unwrap_or(1.0) as f32 } else { 1.0 },
        };
        let rects: Vec<_> = pics.iter().map(|p| (p.x, p.y, p.w as i32, p.h as i32)).collect();
        let mut at = pics::place(&placing, size, &rects);
        let boxes: Vec<[f32; 4]> = self.avoiding.iter().map(|r| [r[0] * w as f32, r[1] * h as f32, r[2] * w as f32, r[3] * h as f32]).collect();
        pics::make_room(&mut at, &boxes, (w, h));
        let at: Vec<[i32; 4]> = at.into_iter().map(|a| a.0).filter(|r| r[2] > 0 && r[3] > 0).collect();
        if at.len() != pics.len() || at.is_empty() {
            return None;
        }
        let slot = &self.slots[i];
        if let Some(last) = slot.last.as_ref().filter(|l| l.size == self.window && slot.drawn.0 == id && slot.drawn.1 == at) {
            return Some(last.clone());
        }
        // (a see-through pixel around each, which its edges fade into)
        let (sheet, places) = pack(&pics.iter().map(|p| (p.w + 2, p.h + 2)).collect::<Vec<_>>());
        let mut data = vec![0u8; sheet.0 as usize * sheet.1 as usize * 4];
        let mut pieces = vec![];
        for ((p, r), (u, v)) in pics.iter().zip(&at).zip(places) {
            let (u, v) = (u + 1, v + 1);
            let row = p.w as usize * 4;
            for y in 0..p.h as usize {
                let to = ((v as usize + y) * sheet.0 as usize + u as usize) * 4;
                data[to..to + row].copy_from_slice(&p.rgba[y * row..(y + 1) * row]);
            }
            pieces.push(Piece { x: r[0], y: r[1], w: r[2] as u32, h: r[3] as u32, u, v, sw: p.w, sh: p.h, color: [255; 4] });
        }
        self.slots[i].drawn = (id, at);
        self.next_id += 1;
        Some(Arc::new(Drawing { id: self.next_id, size: self.window, sheet, colors: true, data, pieces }))
    }

    /// one track's subtitles now (the same drawing as last time if nothing changed)
    pub(super) fn draw_track(&mut self, i: usize, fresh: bool) -> Option<Arc<Drawing>> {
        let pts = self.pts.filter(|_| self.on(VISIBLE[i]))?;
        let slot = &self.slots[i];
        let Some(script) = slot.script.as_ref().map(|s| s.0) else {
            return if slot.pics.is_some() && HIDDEN.load(Ordering::Relaxed) { self.draw_pictures(i, pts) } else { None };
        };
        if self.forced || slot.lines.is_empty() {
            return None;
        }
        let mut ms = self.ms(i, pts);
        // (a line mpv still reports after its end: its time was cut short, or mpv
        // stretches it over a gap)
        let slack = self.slack(i);
        for l in &slot.lines {
            if l.end <= ms && ms < l.end + CUT + slack {
                ms = l.end - 1;
            }
        }
        let fix = slot.fix;
        let mut sheet = Sheet { fix, ..Default::default() };
        let drew = unsafe { mps_sub_render(script, ms, (fresh || slot.last.is_none()) as c_int, add_piece, &mut sheet as *mut Sheet as *mut c_void) } != 0;
        // (moved out of one box, they may run into the next)
        loop {
            let hits = self.hits(i, &sheet.pieces);
            if hits.is_empty() {
                break;
            }
            self.slots[i].cleared.extend(hits);
            self.give_events(i);
            sheet = Sheet { fix, ..Default::default() };
            unsafe { mps_sub_render(script, ms, 1, add_piece, &mut sheet as *mut Sheet as *mut c_void) };
        }
        if !drew {
            return self.slots[i].last.clone();
        }
        if sheet.pieces.is_empty() {
            return None;
        }
        self.next_id += 1;
        let (size, data) = sheet.finish();
        Some(Arc::new(Drawing { id: self.next_id, size: self.window, sheet: size, colors: false, data, pieces: sheet.pieces }))
    }

    pub(super) fn draw(&mut self, fresh: bool) {
        let began = Instant::now();
        let mut showing = 0;
        for i in 0..2 {
            let drawing = self.draw_track(i, fresh);
            showing |= ((self.slots[i].pics.is_some() && drawing.is_some()) as u32) << i;
            self.slots[i].last = drawing;
        }
        SHOWING.store(showing, Ordering::Relaxed);
        let pic: Picture = std::array::from_fn(|i| self.slots[i].last.clone());
        let ids = |p: &Picture| p.each_ref().map(|d| d.as_ref().map(|d| d.id));
        let frame = self.frame;
        let news = {
            let mut d = DRAWN.lock().unwrap();
            let before = d.back().map(|(_, p)| ids(p));
            let now = ids(&pic);
            match d.back_mut() {
                Some(b) if b.0 == frame => b.1 = pic,
                _ => d.push_back((frame, pic)),
            }
            while d.len() > 8 {
                d.pop_front();
            }
            before != Some(now)
        };
        // (subtitles for a frame that isn't up yet are shown with it)
        let late = news && SHOWN.load(Ordering::Relaxed) >= frame;
        if late {
            crate::render::invalidate();
        }
        if let Some(s) = &mut self.stats {
            s.0 += 1;
            s.1 += news as u32;
            // (while frames keep coming: paused, changes have no frame to make)
            s.2 += (late && self.frame_at.elapsed() < NO_FRAME && frame > 1) as u32;
            s.3 = s.3.max(began.elapsed());
            if s.0 % 100 == 0 {
                println!("[mps] subtitles: {} of {} drawings were new, {} came after their frame was up, slowest {:.1} ms", s.1, s.0, s.2, s.3.as_secs_f64() * 1000.0);
            }
        }
    }
}
