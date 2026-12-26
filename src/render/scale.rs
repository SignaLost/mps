//! Display scaling. Sizes from the compositor are logical; a surface draws at the
//! logical size times its scale and says so, either with a viewport
//! (fractional-scale-v1: "the buffer size is calculated by multiplying the surface size
//! by the intended scale", destination = the logical size, buffer scale stays 1) or,
//! where the compositor has no viewporter, with a whole-number buffer scale.

use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;

/// a logical length in pixels at a scale given in 120ths (150% = 180)
/// ("rounded halfway away from zero")
pub fn physical(logical: u32, scale120: u32) -> u32 {
    ((logical as u64 * scale120 as u64 + 60) / 120).max(1) as u32
}

/// One surface's link to the compositor's scaling. Each drawing thread owns the one
/// for its surface and applies it just before the commit that carries the matching
/// buffer, so size and scale always change together.
pub struct SurfaceScale {
    pub surface: WlSurface,
    pub viewport: Option<WpViewport>,
}

/// the scale a surface can actually use (whole numbers only without a viewport)
pub fn usable(scale120: u32, viewport: bool) -> u32 {
    if viewport {
        scale120.max(120)
    } else {
        scale120.max(120).div_ceil(120) * 120
    }
}

impl SurfaceScale {
    /// the scale this surface can actually use (whole numbers only without a viewport)
    pub fn usable(&self, scale120: u32) -> u32 {
        usable(scale120, self.viewport.is_some())
    }
    /// state for the next commit: a buffer of `physical(w), physical(h)` shown as w x h
    pub fn apply(&self, w: u32, h: u32, scale120: u32) {
        match &self.viewport {
            Some(v) => v.set_destination(w as i32, h as i32),
            None => self.surface.set_buffer_scale((self.usable(scale120) / 120) as i32),
        }
    }
}
