//! Short sounds over whatever plays: buttons, notices. Kept decoded, mixed on a thread of their own and sent to the sound
//! server beside mpv's, whose sound, volume and timing they leave alone.
//!
//! Without a sound server there's silence, and mps runs all the same. The stream is there only around sounds, so the
//! sound card can sleep. Long ones, such as music, have a thread and a stream of their own (long.rs).

mod long;
mod pulse;

pub use long::{At, Do as DoLong, Go, Long, When};
use pulse::{Lib, Stream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

pub const RATE: u32 = 48000;
/// the longest a sound can be, in seconds
pub const MOST: f64 = 30.0;
/// mixed and written at a time (5.3 ms)
const PIECE: usize = 256;
/// how many pieces wait at the server: how late a sound is at the most, and how long the mixing may be held up
const AHEAD: usize = 4;
/// sounds at the same time; with more, the oldest stop
const VOICES: usize = 32;
/// how long the stream stays after the last sound: opening it takes longer than going on
const LINGER: Duration = Duration::from_secs(5);

fn new_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub struct Sound {
    id: u64,
    frames: Vec<[f32; 2]>,
}

impl Sound {
    pub fn new(frames: Vec<[f32; 2]>) -> Sound {
        Sound { id: new_id(), frames }
    }
    pub fn seconds(&self) -> f64 {
        self.frames.len() as f64 / RATE as f64
    }
}

enum Do {
    Play(Voice),
    Stop(u64),
    Volume(f32),
    Device(Option<String>),
}

struct Voice {
    sound: Arc<Sound>,
    at: f64,
    /// samples of the sound for each one heard
    step: f64,
    volume: f32,
}

/// how loud 0 to 1 is: as mpv's volume and the desktop's, so a half sounds about half as loud
fn gain(volume: f32) -> f32 {
    volume.clamp(0.0, 1.0).powi(3)
}

/// adds the voices up into `out`, and forgets those that are over
fn mix(voices: &mut Vec<Voice>, volume: f32, out: &mut [[f32; 2]]) {
    out.fill([0.0; 2]);
    voices.retain_mut(|v| {
        let f = &v.sound.frames;
        let g = gain(v.volume) * volume;
        for o in out.iter_mut() {
            let i = v.at as usize;
            let Some(a) = f.get(i) else { return false };
            let b = f.get(i + 1).unwrap_or(&[0.0; 2]);
            let t = v.at.fract() as f32;
            for c in 0..2 {
                o[c] += (a[c] + (b[c] - a[c]) * t) * g;
            }
            v.at += v.step;
        }
        true
    });
    for o in out.iter_mut() {
        *o = o.map(|x| x.clamp(-1.0, 1.0));
    }
}

/// where sounds are sent to be played
#[derive(Default)]
pub struct Player {
    to: Option<Sender<Do>>,
    volume: Option<f32>,
    /// long ones'
    music: Option<f32>,
    device: Option<String>,
    long: Option<Sender<long::Do>>,
}

impl Player {
    fn tell(&mut self, d: Do) {
        if let Some(to) = &self.to {
            let _ = to.send(d);
        }
    }
    /// `pitch`: 2 is an octave higher, and half as long
    pub fn play(&mut self, sound: &Arc<Sound>, volume: f32, pitch: f64) {
        if self.to.is_none() {
            let (to, from) = channel();
            let _ = to.send(Do::Volume(self.volume.unwrap_or(1.0)));
            let _ = to.send(Do::Device(self.device.clone()));
            if std::thread::Builder::new().name("sounds".into()).spawn(move || run(from)).is_err() {
                return;
            }
            self.to = Some(to);
        }
        self.tell(Do::Play(Voice { sound: sound.clone(), at: 0.0, step: pitch, volume }));
    }
    pub fn stop(&mut self, sound: &Sound) {
        self.tell(Do::Stop(sound.id));
    }
    /// what's to happen to a long one
    pub fn long(&mut self, d: long::Do) {
        let to = self.long.get_or_insert_with(|| {
            let (to, from) = channel();
            let (volume, device) = (self.music.unwrap_or(1.0), self.device.clone());
            // (if there's no thread to be had, there's no music)
            let _ = std::thread::Builder::new().name("music".into()).spawn(move || long::run(from, volume, device));
            to
        });
        let _ = to.send(d);
    }
    fn tell_long(&mut self, d: long::Do) {
        if self.long.is_some() {
            self.long(d);
        }
    }
    pub fn forget(&mut self, plugin: usize) {
        self.tell_long(long::Do::Forget(plugin));
    }
    /// of all long ones, 0 to 1
    pub fn set_music(&mut self, volume: f32) {
        self.music = Some(volume);
        self.tell_long(long::Do::Volume(volume));
    }
    /// of all short ones, 0 to 1
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = Some(volume);
        self.tell(Do::Volume(volume));
    }
    /// mpv's `audio-device`: sounds come from where the video's do
    pub fn set_device(&mut self, name: &str) {
        // (PipeWire's names are the same in its PulseAudio part; ALSA's and JACK's mean nothing there)
        self.device = name.strip_prefix("pulse/").or_else(|| name.strip_prefix("pipewire/")).map(String::from);
        self.tell(Do::Device(self.device.clone()));
        self.tell_long(long::Do::Device(self.device.clone()));
    }
}

fn run(from: Receiver<Do>) {
    let (mut voices, mut volume, mut device): (Vec<Voice>, f32, Option<String>) = (vec![], 1.0, None);
    let (mut lib, mut stream): (Option<Lib>, Option<Stream>) = (None, None);
    let mut piece = [[0.0f32; 2]; PIECE];
    // (said once, not for every click)
    let mut told = false;
    loop {
        let next = if !voices.is_empty() {
            match from.try_recv() {
                Ok(d) => Some(d),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return,
            }
        } else if stream.is_some() {
            match from.recv_timeout(LINGER) {
                Ok(d) => Some(d),
                Err(RecvTimeoutError::Timeout) => {
                    stream = None;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match from.recv() {
                Ok(d) => Some(d),
                Err(_) => return,
            }
        };
        match next {
            Some(Do::Play(v)) => {
                if volume > 0.0 && v.volume > 0.0 {
                    if voices.len() >= VOICES {
                        voices.remove(0);
                    }
                    voices.push(v);
                }
                continue;
            }
            Some(Do::Stop(id)) => {
                voices.retain(|v| v.sound.id != id);
                continue;
            }
            Some(Do::Volume(v)) => {
                volume = gain(v);
                continue;
            }
            Some(Do::Device(d)) => {
                if d != device {
                    device = d;
                    stream = None;
                }
                continue;
            }
            None => {}
        }
        if stream.is_none() {
            let opened = match &lib {
                Some(l) => l.open(device.as_deref(), c"Interface sounds", PIECE, AHEAD),
                None => Lib::load().and_then(|l| lib.insert(l).open(device.as_deref(), c"Interface sounds", PIECE, AHEAD)),
            };
            match opened {
                Ok(s) => stream = Some(s),
                Err(e) => {
                    if !std::mem::replace(&mut told, true) {
                        eprintln!("[mps] sounds can't be played: {e}");
                    }
                    voices.clear();
                    continue;
                }
            }
        }
        mix(&mut voices, volume, &mut piece);
        // (waits until there's room: that's what keeps the time)
        if let Err(e) = stream.as_mut().unwrap().write(&piece) {
            // (the server was started again, or the device is gone: the next sound opens it anew)
            eprintln!("[mps] playing sounds stopped: {e}");
            stream = None;
            voices.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voice(frames: Vec<[f32; 2]>, step: f64, volume: f32) -> Voice {
        Voice { sound: Arc::new(Sound::new(frames)), at: 0.0, step, volume }
    }

    #[test]
    fn sounds_add_up_and_end() {
        let mut v = vec![voice(vec![[0.25, -0.25]; 6], 1.0, 1.0), voice(vec![[0.5, 0.5]; 2], 1.0, 1.0)];
        let mut out = [[9.0; 2]; 4];
        mix(&mut v, 1.0, &mut out);
        assert_eq!(out, [[0.75, 0.25], [0.75, 0.25], [0.25, -0.25], [0.25, -0.25]]);
        // (the short one is over)
        assert_eq!(v.len(), 1);
        mix(&mut v, 1.0, &mut out);
        assert_eq!(out, [[0.25, -0.25], [0.25, -0.25], [0.0; 2], [0.0; 2]]);
        assert!(v.is_empty());
    }

    #[test]
    fn too_loud_is_cut_off() {
        let mut v = vec![voice(vec![[0.9, -0.9]; 4], 1.0, 1.0), voice(vec![[0.9, -0.9]; 4], 1.0, 1.0)];
        let mut out = [[0.0; 2]; 2];
        mix(&mut v, 1.0, &mut out);
        assert_eq!(out, [[1.0, -1.0]; 2]);
    }

    #[test]
    fn pitch_takes_it_faster_or_slower() {
        let ramp: Vec<[f32; 2]> = (0..8).map(|i| [i as f32 / 10.0; 2]).collect();
        let mut out = [[0.0; 2]; 4];
        mix(&mut vec![voice(ramp.clone(), 2.0, 1.0)], 1.0, &mut out);
        assert_eq!(out.map(|o| o[0]), [0.0, 0.2, 0.4, 0.6]);
        mix(&mut vec![voice(ramp, 0.5, 1.0)], 1.0, &mut out);
        assert!(out.iter().zip([0.0, 0.05, 0.1, 0.15]).all(|(o, w)| (o[0] - w).abs() < 1e-6));
    }

    #[test]
    fn half_the_volume_is_an_eighth() {
        let mut out = [[0.0; 2]; 1];
        mix(&mut vec![voice(vec![[0.8; 2]; 4], 1.0, 0.5)], 1.0, &mut out);
        assert!((out[0][0] - 0.1).abs() < 1e-6);
    }
}
