//! Sounds of any length: music, a storm outside. They're read from their files while they play and mixed on a thread of their own, a
//! fifth of a second ahead: far less often woken than the short ones, which must be quick. As it's all one stream, one
//! can take another's place to the sample: over it, right at its end, or on its next bar. At volume 0 they stand still.

use super::pulse::{Lib, Stream};
use super::{gain, new_id, RATE};
use crate::media::Hearing;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;

/// mixed and written at a time (50 ms), and how many of those wait at the server
const PIECE: usize = RATE as usize / 20;
const AHEAD: usize = 4;
/// a new volume of all sounds is reached in this many seconds, so it doesn't crackle
const SOFTLY: f32 = 0.05;
const NOWHERE: u64 = u64::MAX;

pub struct Long {
    id: u64,
    path: PathBuf,
    /// what the file says
    pub seconds: Option<f64>,
    /// where it is, in thousandths of a second
    place: AtomicU64,
}

impl Long {
    pub fn new(path: &Path) -> Result<Long, String> {
        let seconds = Hearing::open(path, RATE, 0.0)?.seconds();
        Ok(Long { id: new_id(), path: path.into(), seconds, place: AtomicU64::new(NOWHERE) })
    }
    /// in seconds; None: it doesn't play
    pub fn place(&self) -> Option<f64> {
        Some(self.place.load(Ordering::Relaxed)).filter(|p| *p != NOWHERE).map(|p| p as f64 / 1000.0)
    }
}

/// how one plays from now on
pub struct Go {
    pub volume: f32,
    /// seconds until it's there, and what it replaces is gone
    pub fade: f32,
    /// from the start again at the end
    pub again: bool,
    /// called when it has played to its end
    pub done: Option<Box<dyn FnOnce() + Send>>,
    // (the rest only counts when it starts)
    pub pitch: f64,
    pub at: At,
    pub replaces: Option<Arc<Long>>,
    pub when: When,
}

/// where it starts
#[derive(Clone, Copy, PartialEq)]
pub enum At {
    Seconds(f64),
    /// where what it replaces is by then
    Same,
}

/// when it takes the other's place
#[derive(Clone, Copy, PartialEq)]
pub enum When {
    Now,
    /// so that both are through with the fade at the other's end
    End,
    /// at its next multiple of so many seconds
    Bar(f64),
}

pub enum Do {
    /// starts one, or if it plays already, goes on with it so
    Play(usize, Arc<Long>, Go),
    /// `1`: seconds
    Stop(u64, f32),
    /// a plugin is gone, and its music with it
    Forget(usize),
    Volume(f32),
    Device(Option<String>),
}

impl Do {
    pub fn stop(sound: &Long, fade: f32) -> Do {
        Do::Stop(sound.id, fade)
    }
}

/// a number on its way to another
struct Way {
    at: f32,
    to: f32,
    /// samples until it's there
    left: usize,
}

impl Way {
    fn new(at: f32) -> Way {
        Way { at, to: at, left: 0 }
    }
    fn go(&mut self, to: f32, samples: usize) {
        (self.to, self.left) = (to, samples);
        if samples == 0 {
            self.at = to;
        }
    }
    fn next(&mut self) -> f32 {
        if self.left > 0 {
            self.at += (self.to - self.at) / self.left as f32;
            self.left -= 1;
        }
        self.at
    }
}

fn samples(seconds: f64) -> usize {
    (seconds * RATE as f64).round() as usize
}

/// where a track's sound comes from
trait Source {
    /// adds some to `to`; false: there's no more. `again`: it starts over then
    fn more(&mut self, again: bool, to: &mut VecDeque<[f32; 2]>) -> Result<bool, String>;
}

struct FromFile(Hearing, Vec<[f32; 2]>);

impl Source for FromFile {
    fn more(&mut self, again: bool, to: &mut VecDeque<[f32; 2]>) -> Result<bool, String> {
        self.1.clear();
        let more = self.0.more(again, &mut self.1)?;
        to.extend(&self.1);
        Ok(more)
    }
}

struct Track {
    /// each time a sound is started is another
    turn: u64,
    plugin: usize,
    sound: Arc<Long>,
    from: Box<dyn Source>,
    /// read, and not played yet
    waiting: VecDeque<[f32; 2]>,
    /// there's no more to read
    over: bool,
    /// samples played, those before where it started included
    at: u64,
    pitch: f64,
    volume: Way,
    /// how much of it is there: 0 to 1, by a curve that keeps two that cross as loud as one
    there: Way,
    /// (that goes for two different ones. The same music in another arrangement adds up as it is)
    straight: bool,
    leaves: bool,
    again: bool,
    done: Option<Box<dyn FnOnce() + Send>>,
}

impl Track {
    /// reads until there are `n` samples, or no more
    fn fill(&mut self, n: usize) {
        while self.waiting.len() < n && !self.over {
            match self.from.more(self.again, &mut self.waiting) {
                Ok(more) => self.over = !more,
                Err(e) => {
                    eprintln!("[mps] {}: {e}", self.sound.path.display());
                    (self.over, self.done) = (true, None);
                }
            }
        }
    }

    fn leave(&mut self, samples: usize) {
        // (asked twice, it isn't slower)
        if !self.leaves || samples < self.there.left {
            self.there.go(0.0, samples);
        }
        self.leaves = true;
    }

    /// seconds into the file; it goes round
    fn place(&self) -> f64 {
        let t = self.at as f64 * self.pitch / RATE as f64;
        self.sound.seconds.filter(|d| *d > 0.0).map_or(t, |d| t % d)
    }

    fn mix(&mut self, out: &mut [[f32; 2]]) {
        self.fill(out.len());
        for o in out {
            if self.leaves && self.there.left == 0 {
                break;
            }
            let Some(s) = self.waiting.pop_front() else { break };
            let there = self.there.next();
            let g = gain(self.volume.next()) * if self.straight { there } else { (there * std::f32::consts::FRAC_PI_2).sin() };
            o[0] += s[0] * g;
            o[1] += s[1] * g;
            self.at += 1;
        }
    }

    fn gone(&self) -> bool {
        self.ended() || (self.leaves && self.there.left == 0)
    }
    fn ended(&self) -> bool {
        self.over && self.waiting.is_empty()
    }
}

/// one that waits for its time to take another's place
struct Next {
    turn: u64,
    plugin: usize,
    sound: Arc<Long>,
    go: Go,
    /// whose place: that very one's, which may be waiting itself
    of: Option<u64>,
}

/// opens what a track reads: from `at` seconds on, at that pitch
type Open = fn(&Long, f64, f64) -> Result<Box<dyn Source>, String>;

fn open(sound: &Long, at: f64, pitch: f64) -> Result<Box<dyn Source>, String> {
    // (a rate of its own: what's read at half the rate and played at the whole is an octave higher)
    Ok(Box::new(FromFile(Hearing::open(&sound.path, (RATE as f64 / pitch).round() as u32, at)?, vec![])))
}

struct Mixer {
    open: Open,
    tracks: Vec<Track>,
    next: Vec<Next>,
    turns: u64,
    all: Way,
    /// what's to be told once so many more pieces were written: they've been heard then
    told: Vec<(usize, Box<dyn FnOnce() + Send>)>,
}

impl Mixer {
    fn new(open: Open) -> Mixer {
        Mixer { open, tracks: vec![], next: vec![], turns: 0, all: Way::new(1.0), told: vec![] }
    }
    /// (one that leaves may still be heard while the same sound plays anew)
    fn track(&mut self, id: u64) -> Option<&mut Track> {
        let i = self.tracks.iter().position(|t| t.sound.id == id && !t.leaves).or_else(|| self.tracks.iter().position(|t| t.sound.id == id))?;
        Some(&mut self.tracks[i])
    }
    /// that one, unless it's leaving or gone
    fn turn(&mut self, of: Option<u64>) -> Option<&mut Track> {
        self.tracks.iter_mut().find(|t| Some(t.turn) == of && !t.leaves)
    }
    fn idle(&self) -> bool {
        self.tracks.is_empty() && self.next.is_empty()
    }
    /// nobody hears any of it, nor will: it waits then, and what leaves is gone
    fn rests(&mut self) -> bool {
        let rests = self.all.at == 0.0 && self.all.left == 0;
        if rests {
            self.tracks.retain(|t| {
                if t.leaves {
                    t.sound.place.store(NOWHERE, Ordering::Relaxed);
                }
                !t.leaves
            });
            self.places();
        }
        rests
    }

    fn play(&mut self, plugin: usize, sound: Arc<Long>, go: Go) {
        let fade = samples(go.fade as f64);
        // (the one that's to come last, if it's to come more than once)
        let other = go.replaces.as_ref().map(|o| o.id);
        let of = self.next.iter().rev().find(|n| Some(n.sound.id) == other).map(|n| n.turn).or_else(|| self.tracks.iter().find(|t| Some(t.sound.id) == other && !t.leaves).map(|t| t.turn));
        // (asked again, it isn't there twice; and now is instead of later)
        self.next.retain(|n| n.sound.id != sound.id || (go.when != When::Now && n.of != of));
        if go.when == When::Now {
            self.next.retain(|n| Some(n.turn) != of);
        }
        let itself = go.replaces.as_ref().is_some_and(|o| o.id == sound.id);
        if let Some(t) = self.track(sound.id).filter(|_| go.when == When::Now && !itself) {
            t.volume.go(go.volume, if t.leaves { 0 } else { fade });
            if t.leaves {
                t.there.go(1.0, fade);
            }
            t.leaves = false;
            t.again = go.again;
            if let Some(o) = self.turn(of) {
                o.leave(fade);
            }
            self.track(sound.id).unwrap().done = go.done;
            return;
        }
        if go.when == When::End {
            if let Some(o) = self.turn(of) {
                o.again = false;
            }
        }
        self.turns += 1;
        self.next.push(Next { turn: self.turns, plugin, sound, go, of });
    }

    fn stop(&mut self, id: u64, fade: f32) {
        self.next.retain(|n| n.sound.id != id);
        for t in self.tracks.iter_mut().filter(|t| t.sound.id == id) {
            t.leave(samples(fade as f64));
        }
    }

    /// in how many samples it's due, if that's in this piece, and how long the fade is then
    fn due(&mut self, n: &Next) -> Option<(usize, usize)> {
        let fade = samples(n.go.fade as f64);
        // (it's gone: nothing to wait for)
        let Some(o) = self.turn(n.of) else { return Some((0, fade)) };
        match n.go.when {
            When::Now => Some((0, fade)),
            When::End => {
                o.fill(fade + PIECE);
                let left = o.waiting.len();
                (o.over && left <= fade + PIECE).then(|| (left.saturating_sub(fade), fade.min(left)))
            }
            When::Bar(seconds) => {
                let bar = (seconds * RATE as f64 / o.pitch).max(1.0);
                let into = o.at as f64 % bar;
                let wait = if into < 0.5 { 0 } else { (bar - into).round() as usize };
                (wait < PIECE).then_some((wait, fade))
            }
        }
    }

    /// the next piece of all of them; false: there's nothing
    fn piece(&mut self, out: &mut [[f32; 2]]) {
        out.fill([0.0; 2]);
        let mut starts = vec![];
        let waiting: Vec<u64> = self.next.iter().map(|n| n.turn).collect();
        for n in std::mem::take(&mut self.next) {
            // (one after another that hasn't begun)
            let due = if n.of.is_some_and(|o| waiting.contains(&o)) { None } else { self.due(&n) };
            match due {
                Some((wait, fade)) => starts.push((wait, fade, n)),
                None => self.next.push(n),
            }
        }
        starts.sort_by_key(|s| s.0);
        let mut done = 0;
        for (wait, fade, n) in starts {
            self.mix(&mut out[done..wait]);
            done = wait;
            self.start(n, fade);
        }
        self.mix(&mut out[done..]);
        for s in out.iter_mut() {
            let g = gain(self.all.next());
            *s = s.map(|x| (x * g).clamp(-1.0, 1.0));
        }
        self.places();
    }

    fn places(&self) {
        for leaves in [true, false] {
            for t in self.tracks.iter().filter(|t| t.leaves == leaves) {
                t.sound.place.store((t.place() * 1000.0) as u64, Ordering::Relaxed);
            }
        }
    }

    fn start(&mut self, n: Next, fade: usize) {
        let Next { turn, plugin, sound, go, of } = n;
        let mut place = 0.0;
        if let Some(o) = self.turn(of) {
            place = o.place();
            o.straight = go.at == At::Same;
            // (without a fade it plays to its end by itself)
            if go.when != When::End || fade > 0 {
                o.leave(fade);
            }
        }
        let at = match go.at {
            At::Seconds(s) => s,
            At::Same => place,
        };
        let at = sound.seconds.filter(|d| *d > 0.0).map_or(at, |d| at % d);
        let from = match (self.open)(&sound, at, go.pitch) {
            Ok(f) => f,
            Err(e) => return eprintln!("[mps] {}: {e}", sound.path.display()),
        };
        let mut there = Way::new(0.0);
        there.go(1.0, fade);
        self.tracks.push(Track {
            turn,
            plugin,
            from,
            waiting: VecDeque::new(),
            over: false,
            at: (at / go.pitch * RATE as f64).round() as u64,
            pitch: go.pitch,
            volume: Way::new(go.volume),
            there,
            straight: go.at == At::Same,
            leaves: false,
            // (unless something waits for its end)
            again: go.again && !self.next.iter().any(|n| n.of == Some(turn) && n.go.when == When::End),
            done: go.done,
            sound,
        });
    }

    fn mix(&mut self, out: &mut [[f32; 2]]) {
        for t in &mut self.tracks {
            t.mix(out);
        }
        let told = &mut self.told;
        self.tracks.retain_mut(|t| {
            let gone = t.gone();
            if gone {
                t.sound.place.store(NOWHERE, Ordering::Relaxed);
                told.extend(t.done.take().filter(|_| t.ended()).map(|f| (AHEAD, f)));
            }
            !gone
        });
    }

    /// `n` pieces more were heard
    fn heard(&mut self, n: usize) {
        for (left, f) in std::mem::take(&mut self.told) {
            if left <= n { f() } else { self.told.push((left - n, f)) }
        }
    }

    /// silence, at once
    fn clear(&mut self) {
        for t in self.tracks.drain(..) {
            t.sound.place.store(NOWHERE, Ordering::Relaxed);
        }
        self.next.clear();
        self.told.clear();
    }
}

pub(super) fn run(from: Receiver<Do>, volume: f32, mut device: Option<String>) {
    let mut m = Mixer::new(open);
    m.all = Way::new(volume);
    let (mut lib, mut stream): (Option<Lib>, Option<Stream>) = (None, None);
    let mut piece = vec![[0.0f32; 2]; PIECE];
    // (said once, not for every track; and the server may have been started again: then it's tried once more)
    let (mut told, mut failed) = (false, false);
    loop {
        let next = if m.rests() || m.idle() {
            if let Some(mut s) = stream.take() {
                s.drain();
            }
            m.heard(AHEAD);
            match from.recv() {
                Ok(d) => Some(d),
                Err(_) => return,
            }
        } else {
            match from.try_recv() {
                Ok(d) => Some(d),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return,
            }
        };
        match next {
            Some(Do::Play(plugin, sound, go)) => m.play(plugin, sound, go),
            Some(Do::Stop(id, fade)) => m.stop(id, fade),
            Some(Do::Forget(plugin)) => {
                m.next.retain(|n| n.plugin != plugin);
                for t in m.tracks.iter_mut().filter(|t| t.plugin == plugin) {
                    t.leave(samples(0.2));
                    t.done = None;
                }
            }
            Some(Do::Volume(v)) => m.all.go(v, samples(SOFTLY as f64)),
            Some(Do::Device(d)) => {
                if d != device {
                    (device, stream) = (d, None);
                }
            }
            None => {
                if stream.is_none() {
                    let opened = match &lib {
                        Some(l) => l.open(device.as_deref(), c"Music", PIECE, AHEAD),
                        None => Lib::load().and_then(|l| lib.insert(l).open(device.as_deref(), c"Music", PIECE, AHEAD)),
                    };
                    match opened {
                        Ok(s) => stream = Some(s),
                        Err(e) => {
                            if !std::mem::replace(&mut told, true) {
                                eprintln!("[mps] music can't be played: {e}");
                            }
                            m.clear();
                            continue;
                        }
                    }
                }
                m.piece(&mut piece);
                // (waits until there's room: that's what keeps the time)
                match stream.as_mut().unwrap().write(&piece) {
                    Ok(()) => failed = false,
                    Err(e) => {
                        stream = None;
                        if std::mem::replace(&mut failed, true) {
                            eprintln!("[mps] playing music stopped: {e}");
                            m.clear();
                        }
                    }
                }
                m.heard(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// counts up from where it starts, so each sample says where in the file it's from: as many as the sound has seconds
    struct Count(u64, u64);

    impl Source for Count {
        fn more(&mut self, again: bool, to: &mut VecDeque<[f32; 2]>) -> Result<bool, String> {
            if self.0 >= self.1 {
                if !again {
                    return Ok(false);
                }
                self.0 = 0;
            }
            let end = (self.0 + 1000).min(self.1);
            to.extend((self.0..end).map(|i| [i as f32 / 1e6; 2]));
            self.0 = end;
            Ok(true)
        }
    }

    fn count(sound: &Long, at: f64, _pitch: f64) -> Result<Box<dyn Source>, String> {
        Ok(Box::new(Count(samples(at) as u64, samples(sound.seconds.unwrap()) as u64)))
    }

    fn long(id: u64, seconds: f64) -> Arc<Long> {
        Arc::new(Long { id: u64::MAX - id, path: "a".into(), seconds: Some(seconds), place: AtomicU64::new(NOWHERE) })
    }

    fn go(replaces: Option<&Arc<Long>>, when: When) -> Go {
        Go { volume: 1.0, fade: 0.0, again: false, done: None, pitch: 1.0, at: At::Seconds(0.0), replaces: replaces.cloned(), when }
    }

    /// what's heard for so many pieces: the samples' numbers
    fn hear(m: &mut Mixer, pieces: usize) -> Vec<i64> {
        let mut all = vec![];
        let mut out = vec![[0.0; 2]; PIECE];
        for _ in 0..pieces {
            m.piece(&mut out);
            m.heard(1);
            all.extend(out.iter().map(|s| (s[0] as f64 * 1e6).round() as i64));
        }
        all
    }

    #[test]
    fn volumes_get_there_in_time() {
        let mut w = Way::new(0.0);
        w.go(1.0, 4);
        assert_eq!([w.next(), w.next(), w.next(), w.next(), w.next()], [0.25, 0.5, 0.75, 1.0, 1.0]);
        // (turning round on the way)
        w.go(0.0, 2);
        assert_eq!(w.next(), 0.5);
        w.go(1.0, 0);
        assert_eq!(w.next(), 1.0);
    }

    #[test]
    fn one_after_the_other_without_a_gap() {
        let mut m = Mixer::new(count);
        let (a, b) = (long(1, 0.13), long(2, 1.0));
        let n = samples(0.13);
        m.play(0, a.clone(), Go { again: true, ..go(None, When::Now) });
        hear(&mut m, 1);
        // (it goes round until something is to follow)
        m.play(0, b, go(Some(&a), When::End));
        let h = hear(&mut m, 3);
        let end = n - PIECE;
        assert_eq!((h[end - 1], h[end], h[end + 1]), (n as i64 - 1, 0, 1));
        assert_eq!(m.tracks.len(), 1);
    }

    #[test]
    fn on_the_next_bar_at_the_same_place() {
        let mut m = Mixer::new(count);
        let (a, b) = (long(1, 2.0), long(2, 2.0));
        m.play(0, a.clone(), go(None, When::Now));
        hear(&mut m, 1);
        m.play(0, b.clone(), Go { at: At::Same, ..go(Some(&a), When::Bar(0.12)) });
        let h = hear(&mut m, 3);
        // (both count the same there: nothing's left out or heard twice)
        assert!(h.iter().enumerate().all(|(i, s)| *s == (PIECE + i) as i64));
        assert!(m.tracks.len() == 1 && m.tracks[0].sound.id == b.id);
        assert_eq!(b.place(), Some(0.2));
        assert_eq!(a.place(), None);
    }

    #[test]
    fn two_that_cross_are_as_loud_as_one() {
        let mut m = Mixer::new(count);
        let (a, b) = (long(1, 9.0), long(2, 9.0));
        m.play(0, a.clone(), go(None, When::Now));
        hear(&mut m, 1);
        m.play(0, b, Go { fade: 1.0, ..go(Some(&a), When::Now) });
        hear(&mut m, 10);
        let power: f32 = m.tracks.iter().map(|t| (t.there.at * std::f32::consts::FRAC_PI_2).sin().powi(2)).sum();
        assert!(m.tracks.len() == 2 && (power - 1.0).abs() < 1e-3, "{power}");
        hear(&mut m, 10);
        assert_eq!(m.tracks.len(), 1);
    }

    #[test]
    fn it_can_follow_itself() {
        let mut m = Mixer::new(count);
        let a = long(1, 0.2);
        m.play(0, a.clone(), go(None, When::Now));
        hear(&mut m, 1);
        m.play(0, a.clone(), Go { fade: 0.1, ..go(Some(&a), When::End) });
        hear(&mut m, 2);
        assert!(m.tracks.len() == 2 && a.place() == Some(0.05));
        // (the new one again, while the old one still fades)
        m.play(0, a.clone(), Go { volume: 0.5, ..go(None, When::Now) });
        assert_eq!(m.tracks.iter().map(|t| (t.leaves, t.volume.at)).collect::<Vec<_>>(), [(true, 1.0), (false, 0.5)]);
        hear(&mut m, 1);
        assert!(m.tracks.len() == 1 && a.place() == Some(0.1));
        m.stop(a.id, 0.0);
        hear(&mut m, 1);
        assert!(m.idle() && a.place().is_none());
    }

    #[test]
    fn they_can_be_lined_up() {
        let mut m = Mixer::new(count);
        let (a, b, n) = (long(1, 0.06), long(2, 0.07), samples(0.06) as i64);
        // (a, b, a, b: each waits for the one before, and the loop ends for what follows)
        m.play(0, a.clone(), go(None, When::Now));
        m.play(0, b.clone(), go(Some(&a), When::End));
        m.play(0, a.clone(), Go { again: true, ..go(Some(&b), When::End) });
        m.play(0, b.clone(), go(Some(&a), When::End));
        m.play(0, b.clone(), go(Some(&a), When::End));
        let h = hear(&mut m, 6);
        let k = samples(0.07) as i64;
        let want: Vec<i64> = (0..n).chain(0..k).chain(0..n).chain(0..k).collect();
        assert!(h[..want.len()] == want[..] && h[want.len()..].iter().all(|s| *s == 0));
    }

    #[test]
    fn at_volume_0_it_waits() {
        let mut m = Mixer::new(count);
        let (a, b) = (long(1, 9.0), long(2, 9.0));
        m.play(0, a, go(None, When::Now));
        m.play(0, b.clone(), go(None, When::Now));
        hear(&mut m, 1);
        assert!(!m.rests());
        m.all.go(0.0, PIECE);
        assert!(!m.rests());
        hear(&mut m, 1);
        m.stop(b.id, 2.0);
        assert!(m.rests() && m.tracks.len() == 1 && b.place().is_none());
    }

    #[test]
    fn it_tells_of_its_end_but_not_when_stopped() {
        let (tx, rx) = std::sync::mpsc::channel();
        let told = |n: i32| {
            let tx = tx.clone();
            Some(Box::new(move || tx.send(n).unwrap()) as Box<dyn FnOnce() + Send>)
        };
        let mut m = Mixer::new(count);
        let (a, b) = (long(1, 0.06), long(2, 9.0));
        m.play(0, a, Go { done: told(1), ..go(None, When::Now) });
        m.play(0, b.clone(), Go { done: told(2), ..go(None, When::Now) });
        hear(&mut m, 3);
        // (it's still on its way to the ear)
        assert!(rx.try_recv().is_err());
        hear(&mut m, 4);
        assert_eq!(rx.try_recv(), Ok(1));
        m.stop(b.id, 0.1);
        hear(&mut m, 9);
        assert!(m.idle() && rx.try_recv().is_err());
    }
}
