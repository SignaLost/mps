//! Where the video goes in the window. mpv draws a frame for one window size, its bars
//! included; while the window is being resized, the newest frame is often one for another
//! size. It's then drawn moved and scaled, the same amount both ways, so that the video
//! in it lands where mpv would put it at the window's size.

use crate::mpv::PVal;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use vello_common::kurbo::{Affine, Rect};

/// mps's own property observers (plugins' count up from the other end)
pub const OBSERVE_OSD: u64 = u64::MAX;
pub const OBSERVE_KEEPASPECT: u64 = u64::MAX - 1;

/// mpv's osd-dimensions: the window size it last drew for, and the space around the video
/// there (negative where the video reaches past the window: panscan, zoom)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub w: f64,
    pub h: f64,
    pub left: f64,
    pub right: f64,
    pub top: f64,
    pub bottom: f64,
}

static PLACE: Mutex<Option<Place>> = Mutex::new(None);
/// mpv's keepaspect: off, the video is meant to be stretched to the window
static KEEPASPECT: AtomicBool = AtomicBool::new(true);

/// takes a property change if it's one of mps's own; true if it was
pub fn changed(id: u64, value: &PVal) -> bool {
    match id {
        OBSERVE_OSD => {
            let PVal::Map(m) = value else { return true };
            let n = |k: &str| {
                m.iter().find(|(name, _)| name == k).and_then(|(_, v)| match v {
                    PVal::Int(i) => Some(*i as f64),
                    PVal::Num(f) => Some(*f),
                    _ => None,
                })
            };
            if let (Some(w), Some(h), Some(left), Some(right), Some(top), Some(bottom)) = (n("w"), n("h"), n("ml"), n("mr"), n("mt"), n("mb")) {
                // (all zero while there's no video)
                if w - left - right >= 1.0 && h - top - bottom >= 1.0 {
                    *PLACE.lock().unwrap() = Some(Place { w, h, left, right, top, bottom });
                    crate::subs::placed();
                }
            }
            true
        }
        OBSERVE_KEEPASPECT => {
            if let PVal::Bool(b) = value {
                KEEPASPECT.store(*b, Ordering::Relaxed);
            }
            true
        }
        _ => false,
    }
}

impl Place {
    /// the video's rectangle in a window of `w` x `h`: at the size mpv drew for, exactly
    /// its own; at another, the same shape, zoom and alignment
    fn rect(&self, w: f64, h: f64) -> Rect {
        let (vw, vh) = (self.w - self.left - self.right, self.h - self.top - self.bottom);
        if (w, h) == (self.w, self.h) {
            return Rect::new(self.left, self.top, self.left + vw, self.top + vh);
        }
        // (1 when the video just fits; more with panscan or zoom)
        let zoom = (vw / self.w).max(vh / self.h);
        let k = (w / vw).min(h / vh) * zoom;
        let (nw, nh) = (vw * k, vh * k);
        // how the free space is shared out (half and half unless mpv aligns the video)
        let share = |a: f64, b: f64| if (a + b).abs() < 2.0 { 0.5 } else { (a / (a + b)).clamp(0.0, 1.0) };
        let (x, y) = ((w - nw) * share(self.left, self.right), (h - nh) * share(self.top, self.bottom));
        Rect::new(x, y, x + nw, y + nh)
    }
}

/// the space around the video in a window of `w` x `h`: left, right, top, bottom, in whole
/// pixels as mpv has them
pub fn space(w: u32, h: u32) -> [i32; 4] {
    let Some(p) = *PLACE.lock().unwrap() else { return [0; 4] };
    let (w, h) = (w as f64, h as f64);
    let r = p.rect(w, h);
    let (x, y) = (r.x0.trunc(), r.y0.trunc());
    [x as i32, (w - x - r.width().round()) as i32, y as i32, (h - y - r.height().round()) as i32]
}

/// how a frame drawn for a window of size `from` is drawn in one of size `to`
pub fn transform(from: (u32, u32), to: (u32, u32)) -> Affine {
    map(*PLACE.lock().unwrap(), KEEPASPECT.load(Ordering::Relaxed), from, to)
}

fn map(place: Option<Place>, keepaspect: bool, from: (u32, u32), to: (u32, u32)) -> Affine {
    if from == to {
        return Affine::IDENTITY;
    }
    let (fw, fh, w, h) = (from.0.max(1) as f64, from.1.max(1) as f64, to.0 as f64, to.1 as f64);
    if !keepaspect {
        return Affine::scale_non_uniform(w / fw, h / fh);
    }
    let (src, dst) = match place {
        Some(p) => (p.rect(fw, fh), p.rect(w, h)),
        // (not known yet: the whole frame, as large as fits)
        None => {
            let k = (w / fw).min(h / fh);
            (Rect::new(0.0, 0.0, fw, fh), Rect::new((w - fw * k) / 2.0, (h - fh * k) / 2.0, (w + fw * k) / 2.0, (h + fh * k) / 2.0))
        }
    };
    // (the longer side: less off by mpv's rounding to whole pixels)
    let k = if src.width() >= src.height() { dst.width() / src.width() } else { dst.height() / src.height() };
    Affine::translate(dst.center().to_vec2()) * Affine::scale(k) * Affine::translate(-src.center().to_vec2())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(w: f64, h: f64, left: f64, right: f64, top: f64, bottom: f64) -> Place {
        Place { w, h, left, right, top, bottom }
    }
    /// where the video's rectangle in a frame for `from` ends up in a window of `to`
    fn lands(p: Place, from: (u32, u32), to: (u32, u32)) -> Rect {
        map(Some(p), true, from, to).transform_rect_bbox(p.rect(from.0 as f64, from.1 as f64))
    }
    fn close(a: Rect, b: Rect) {
        let d = [a.x0 - b.x0, a.y0 - b.y0, a.x1 - b.x1, a.y1 - b.y1];
        assert!(d.iter().all(|v| v.abs() < 0.01), "{a:?} is not {b:?}");
    }

    #[test]
    fn video_fits_the_new_window() {
        // a 4:3 video filling 1440x1080, shown in a wide window, then a tall one
        let full = place(1440.0, 1080.0, 0.0, 0.0, 0.0, 0.0);
        close(lands(full, (1440, 1080), (1600, 600)), Rect::new(400.0, 0.0, 1200.0, 600.0));
        close(lands(full, (1440, 1080), (800, 1000)), Rect::new(0.0, 200.0, 800.0, 800.0));
        // from a window with bars at the sides to one the video fills
        let bars = place(1600.0, 600.0, 400.0, 400.0, 0.0, 0.0);
        close(lands(bars, (1600, 600), (1440, 1080)), Rect::new(0.0, 0.0, 1440.0, 1080.0));
        // a frame for a size mpv has since moved on from
        close(lands(full, (800, 1000), (1600, 600)), Rect::new(400.0, 0.0, 1200.0, 600.0));
    }

    #[test]
    fn zoom_and_alignment_are_kept() {
        // twice the size that fits, centred
        close(lands(place(800.0, 600.0, -400.0, -400.0, -300.0, -300.0), (800, 600), (400, 300)), Rect::new(-200.0, -150.0, 600.0, 450.0));
        // at the left edge
        close(lands(place(1600.0, 600.0, 0.0, 800.0, 0.0, 0.0), (1600, 600), (1200, 600)), Rect::new(0.0, 0.0, 800.0, 600.0));
    }

    #[test]
    fn same_size_unknown_and_stretched() {
        assert_eq!(map(None, true, (640, 480), (640, 480)), Affine::IDENTITY);
        let k = map(None, true, (640, 480), (1280, 480)).as_coeffs();
        assert_eq!((k[0], k[3]), (1.0, 1.0));
        let k = map(None, false, (640, 480), (1280, 480)).as_coeffs();
        assert_eq!((k[0], k[3]), (2.0, 1.0));
    }
}
