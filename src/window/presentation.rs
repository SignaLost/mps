//! When frames reach the screen (wp_presentation): what A/V sync goes by.

use crate::mpv;
use crate::window::App;
use wayland_client::{Connection, QueueHandle};
use wayland_protocols::wp::presentation_time::client::wp_presentation::{self, WpPresentation};
use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::{self, WpPresentationFeedback};

impl wayland_client::Dispatch<WpPresentation, ()> for App {
    fn event(app: &mut Self, _: &WpPresentation, event: wp_presentation::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            app.clock_id = clk_id;
        }
    }
}

/// a frame with a new video frame in it reached the screen (or was dropped): `target` is
/// when mpv meant it to be shown (mpv's clock, nanoseconds)
impl wayland_client::Dispatch<WpPresentationFeedback, i64> for App {
    fn event(app: &mut Self, _: &WpPresentationFeedback, event: wp_presentation_feedback::Event, target: &i64, _: &Connection, _: &QueueHandle<Self>) {
        if matches!(event, wp_presentation_feedback::Event::Discarded) && std::env::var_os("MPS_STATS").is_some() {
            app.av.discarded += 1;
            if app.av.discarded % 50 == 1 {
                println!("[mps] {} frames with video in them never reached the screen (discarded)", app.av.discarded);
            }
        }
        if let wp_presentation_feedback::Event::Presented { tv_sec_hi, tv_sec_lo, tv_nsec, .. } = event {
            let shown = ((((tv_sec_hi as u64) << 32) | tv_sec_lo as u64) as i128) * 1_000_000_000 + tv_nsec as i128;
            // (the compositor's clock and mpv's differ: both read now, to line them up)
            let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            unsafe { libc::clock_gettime(app.clock_id as libc::clockid_t, &mut ts) };
            let now_clock = ts.tv_sec as i128 * 1_000_000_000 + ts.tv_nsec as i128;
            let now_mpv = unsafe { mpv::mpv_get_time_ns(app.mpv.0) } as i128;
            let shown_mpv = shown - now_clock + now_mpv;
            // (target_time is in mp_time_ns units: vo.h's vo_frame.pts, which vo_libmpv.c
            // passes on, though render.h says microseconds)
            let late_ms = (shown_mpv - *target as i128) as f64 / 1e6;
            let mpv = app.mpv;
            app.av.sample(mpv, late_ms);
        }
    }
}
