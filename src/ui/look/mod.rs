//! How an element looks: its visual properties, and how they move (transitions, animations).

pub mod anim;
pub mod color;
pub mod moves;
pub mod size;

use crate::ui::look::anim::{Anim, Motion};
use crate::ui::look::color::ColorSpec;
use crate::ui::Rgba;
use std::collections::HashMap;
use std::time::Instant;
use taffy::prelude::*;

/// a gradient, in the element's own box
#[derive(Clone, Debug, PartialEq)]
pub enum GradientKind {
    /// angle in degrees, as in CSS: 0 runs upwards, 90 to the right
    Linear { angle: f32 },
    /// centre as fractions of the box; radius as a fraction of its longer side
    Radial { cx: f32, cy: f32, radius: f32 },
    /// centre as fractions of the box; starts at `start` degrees (0 is up), clockwise
    Sweep { cx: f32, cy: f32, start: f32 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct GradientSpec {
    pub kind: GradientKind,
    pub stops: Vec<(f32, ColorSpec)>,
}

/// what a box (or shape) is filled with
#[derive(Clone, Debug, PartialEq)]
pub enum FillSpec {
    Color(ColorSpec),
    Gradient(GradientSpec),
}

/// a soft shadow under the element's box
#[derive(Clone, Debug, PartialEq)]
pub struct ShadowSpec {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: ColorSpec,
}

/// a line along a shape's path
#[derive(Clone, Debug, PartialEq)]
pub struct StrokeSpec {
    pub width: f32,
    pub color: ColorSpec,
    /// 0 butt, 1 round, 2 square
    pub cap: u8,
    /// 0 miter, 1 round, 2 bevel
    pub join: u8,
    pub dash: Vec<f32>,
}

/// the properties that can animate; each element has a base set, and hover and
/// pressed sets that override parts of it while those states last
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Visual {
    pub opacity: Option<f32>,
    pub fill: Option<FillSpec>,
    pub border_color: Option<ColorSpec>,
    pub color: Option<ColorSpec>,
    /// of the corners: top left, top right, bottom right, bottom left
    pub radius: Option<[f32; 4]>,
    pub offset_x: Option<f32>,
    pub offset_y: Option<f32>,
    /// across and down
    pub scale: Option<[f32; 2]>,
    pub rotate: Option<f32>,
    pub shadow: Option<ShadowSpec>,
    /// blur along x and y (the same for a plain number)
    pub blur: Option<[f32; 2]>,
    /// a shadow shaped like what the element draws (text, icons, shapes, pictures)
    pub drop_shadow: Option<ShadowSpec>,
    /// how much of the line under text is there, from its left (0 to 1)
    pub underline: Option<f32>,
    /// width and height (only in a state: an element's own are in its style)
    pub size: [Option<Dimension>; 2],
}

pub const VISUAL: [&str; 15] = ["width", "height", "opacity", "fill", "border_color", "color", "radius", "offset_x", "offset_y", "scale", "rotate", "shadow", "blur", "drop_shadow", "underline"];

impl Visual {
    pub fn over(&mut self, o: &Visual) {
        macro_rules! m { ($($f:ident),*) => { $( if o.$f.is_some() { self.$f = o.$f.clone(); } )* }; }
        m!(opacity, fill, border_color, color, radius, offset_x, offset_y, scale, rotate, shadow, blur, drop_shadow, underline);
        self.size = [o.size[0].or(self.size[0]), o.size[1].or(self.size[1])];
    }
}

/// how each property moves when it changes (None: at once)
#[derive(Clone, Default, Debug)]
pub struct Transitions {
    pub all: Option<Motion>,
    pub each: HashMap<String, Option<Motion>>,
    /// how much moves here, whatever shell.ui.motion says (the element's `motion`)
    pub amount: Option<anim::Amount>,
}

impl Transitions {
    pub fn amount(&self) -> anim::Amount {
        self.amount.unwrap_or_else(anim::Amount::now)
    }

    pub fn get(&self, prop: &str) -> Option<Motion> {
        let m = match self.each.get(prop) {
            Some(m) => *m,
            None => self.all,
        };
        self.amount().of(m)
    }

    /// one of the insets (`left`, ...): its own, or `inset`'s; `all` leaves them out, as what
    /// follows the pointer would lag
    pub fn inset(&self, side: &str) -> Option<Motion> {
        let m = self.each.get(side).or_else(|| self.each.get("inset")).copied().flatten();
        self.amount().of(m)
    }

    /// its place in the layout: only if it's said (`all` leaves it out, as it does the insets)
    pub fn place(&self) -> Option<Motion> {
        self.amount().of(self.each.get("place").copied().flatten())
    }
}

/// the animated values an element is drawn with
#[derive(Clone, Debug)]
pub struct Animated {
    pub opacity: Anim<f32>,
    pub fill: Anim<Rgba>,
    pub border_color: Anim<Rgba>,
    pub color: Anim<Rgba>,
    pub radius: Anim<[f32; 4]>,
    pub offset_x: Anim<f32>,
    pub offset_y: Anim<f32>,
    /// x, y (in the first two)
    pub scale: Anim<[f32; 4]>,
    pub rotate: Anim<f32>,
    /// x, y, blur, spread
    pub shadow: Anim<[f32; 4]>,
    pub shadow_color: Anim<Rgba>,
    /// x, y (in the first two)
    pub blur: Anim<[f32; 4]>,
    /// x, y, blur (spread unused)
    pub drop: Anim<[f32; 4]>,
    pub drop_color: Anim<Rgba>,
    pub underline: Anim<f32>,
    /// how far it still is from where layout put it, and from the size it has there: x, y, width, height
    pub place: Anim<[f32; 4]>,
}

impl Animated {
    /// whether anything moves, and if not, when something goes on that rests just now
    pub fn moving(&self, now: Instant) -> (bool, Option<Instant>) {
        let mut next: Option<Instant> = None;
        macro_rules! m {
            ($($f:ident),*) => {
                $(if !self.$f.done(now) {
                    match self.$f.paused(now) {
                        Some(t) => next = Some(next.map_or(t, |n| n.min(t))),
                        None => return (true, None),
                    }
                })*
            };
        }
        m!(opacity, fill, border_color, color, radius, offset_x, offset_y, scale, rotate, shadow, shadow_color, blur, drop, drop_color, underline, place);
        (false, next)
    }

    /// has everything that's on its way start later
    pub fn delay(&mut self, by: std::time::Duration, now: Instant) {
        macro_rules! m { ($($f:ident),*) => { $( self.$f.delay(by, now); )* }; }
        m!(opacity, fill, border_color, color, radius, offset_x, offset_y, scale, rotate, shadow, shadow_color, blur, drop, drop_color, underline);
    }

    /// where an element of that rectangle is drawn, and how large (before it's scaled and turned)
    pub fn at(&self, rect: &[f32; 4], now: Instant) -> [f32; 4] {
        let p = self.place.value(now);
        [rect[0] + self.offset_x.value(now) + p[0], rect[1] + self.offset_y.value(now) + p[1], (rect[2] + p[2]).max(0.0), (rect[3] + p[3]).max(0.0)]
    }
}
