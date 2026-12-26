//! A/V sync: the delay between mpv's target time and the real present time of each new video frame,
//! smoothed and added to mpv's `audio-delay`.

use crate::mpv;
use std::time::Duration;

/// mpv's last seek: when it had found the place (None inside: it's still on its way)
pub(in crate) static SOUGHT: std::sync::Mutex<Option<Option<std::time::Instant>>> = std::sync::Mutex::new(None);

/// how long after a seek frames may still be late because of it
pub(in crate) const AFTER_SEEK: Duration = Duration::from_millis(300);

/// keeping the audio with the picture: frames reach the screen a little after the time mpv
/// meant them for (the interface puts them on screen with everything else). That delay is
/// measured from the compositor's presentation times, smoothed, and given to mpv as
/// audio-delay, changed only when it drifts by 3 ms or more.
#[derive(Default)]
pub(in crate) struct AvSync {
    pub(in crate) smoothed: Option<f64>,
    pub(in crate) samples: u32,
    /// what mps added to audio-delay, in ms
    pub(in crate) applied: f64,
    pub(in crate) discarded: u32,
}

impl AvSync {
    pub(in crate) fn sample(&mut self, mpv: mpv::Handle, late_ms: f64) {
        // (a frame hours late is a stall or a seek, not the pipeline's delay)
        if !(-50.0..=250.0).contains(&late_ms) {
            return;
        }
        // (nor are the first frames of a seek, which come when mpv has found them)
        if SOUGHT.lock().unwrap().is_some_and(|at| at.is_none_or(|t| t.elapsed() < AFTER_SEEK)) {
            return;
        }
        let s = match self.smoothed {
            Some(v) => v + (late_ms - v) * 0.05,
            None => late_ms,
        };
        self.smoothed = Some(s);
        self.samples += 1;
        if self.samples % 50 == 1 && std::env::var_os("MPS_STATS").is_some() {
            println!("[mps] frames reach the screen {late_ms:.1} ms after mpv's target (smoothed {s:.1} ms, {} frames)", self.samples);
        }
        if self.samples < 30 {
            return;
        }
        let want = s.round();
        if (want - self.applied).abs() < 3.0 {
            return;
        }
        // (added to what it is, the user's own included, and without waiting for mpv: this thread
        // has the pointer to follow)
        mpv.command_async(&["no-osd", "add", "audio-delay", &format!("{:.3}", (want - self.applied) / 1000.0)]);
        eprintln!("[mps] frames reach the screen {want:.0} ms after mpv's target: the audio is delayed {want:.0} ms to match");
        self.applied = want;
    }
}
