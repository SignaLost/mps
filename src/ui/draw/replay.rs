//! Drawing the same interface over the video's next frame. Working out a display list (its letters' outlines above all)
//! is most of what a picture takes of the processor, and while a video plays under an interface that stands still, only the video
//! is different. So the steps that went into a picture's textures are kept, and done again with the new frame.

use super::backdrop::BackdropTex;
use super::blit::{Placed, Region};
use super::paint::{run_shader, Gpu, Inputs, Textures, VideoFrame};
use crate::ui::{Frame, Item, Rgba};
use std::sync::Arc;
use std::time::Instant;
use vello_common::kurbo::{Affine, Rect};
use super::canvas::Canvas;
use vello_gpu::{Resources, TextureId};

/// where a shader runs: its item in the list above the video (`upper`) or the one under it, its element's transform and
/// corners, and the size of the picture it's drawn in, with what takes that to the window's pixels
#[derive(Clone)]
pub(super) struct Spot {
    pub upper: bool,
    pub item: usize,
    pub t: Affine,
    pub radius: [f64; 4],
    pub size: (f64, f64),
    pub grow: Affine,
}

/// a picture that's drawn as it is: the video's frame (there may be a new one the next time), or a texture
pub(super) enum Shown {
    Video(Affine),
    Texture(wgpu::TextureView, (u32, u32), Rect),
}

pub(super) enum Step {
    Shader(Spot, Option<TextureId>),
    Canvas { canvas: Box<Canvas>, target: wgpu::TextureView, over: bool },
    Blit { target: wgpu::TextureView, size: (u32, u32), clear: Option<Rgba>, shown: Option<Shown>, part: Region },
    Halve(BackdropTex, Region),
    Soften(super::soften::Soft),
}

/// what a picture was made from: the same again, but for the video's frame, needs no working out
#[derive(Clone)]
pub struct Made {
    pub frame: Option<Arc<Frame>>,
    pub size: (u32, u32, u32),
    /// the video's size and place
    pub video: Option<((u32, u32), Affine)>,
    /// the subtitles' textures and pictures
    pub subtitles: [Option<(u64, u64)>; 2],
}

impl Made {
    /// the same but for the interface
    pub(super) fn but_for_frame(&self, o: &Made) -> bool {
        (self.size, self.video, self.subtitles) == (o.size, o.video, o.subtitles)
    }
}

impl PartialEq for Made {
    fn eq(&self, o: &Made) -> bool {
        let same = match (&self.frame, &o.frame) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        same && self.but_for_frame(o)
    }
}

impl Textures {
    /// does a step, and keeps it for the next frame
    pub(super) fn step(&mut self, gpu: &mut Gpu, res: &mut Resources, video: Option<&VideoFrame>, step: Step) {
        self.play(gpu, res, video, &step);
        self.steps.push(std::rc::Rc::new(step));
    }

    fn play(&mut self, gpu: &mut Gpu, res: &mut Resources, video: Option<&VideoFrame>, step: &Step) {
        match step {
            Step::Shader(..) => {}
            Step::Canvas { canvas, target, over } => self.draw_into(gpu, res, canvas, target, *over),
            Step::Blit { target, size, clear, shown, part } => {
                let shown = match shown {
                    Some(Shown::Video(at)) => video.map(|v| v.placed(*at)),
                    Some(Shown::Texture(view, size, at)) => Some(Placed { view, size: *size, at: *at }),
                    None => None,
                };
                self.blits(gpu.format).draw(target, *size, *clear, shown, *part);
            }
            Step::Halve(t, part) => self.mipmaps(t, *part),
            Step::Soften(s) => self.soften(s),
        }
    }

    /// does the last picture's steps again. False: a shader's texture isn't the same any more, and the picture has to be
    /// worked out anew
    #[allow(clippy::too_many_arguments)]
    pub fn replay(&mut self, gpu: &mut Gpu, res: &mut Resources, inputs: &Inputs, frame: &Frame, video: Option<&VideoFrame>, display_scale: f64, pointer: Option<(f64, f64)>, now: Instant) -> bool {
        if self.renewed {
            return false;
        }
        let steps = std::mem::take(&mut self.steps);
        let ok = steps.iter().all(|step| {
            if let Step::Shader(spot, gave) = &**step {
                let list: &[Item] = if spot.upper { &frame.items } else { &frame.below };
                return run_shader(self, inputs, &list[spot.item], spot, display_scale, pointer, now) == *gave;
            }
            self.play(gpu, res, video, step);
            true
        });
        if ok {
            self.steps = steps;
            self.source_is_now(video.map_or(0, |v| v.serial));
            self.keep_all();
        }
        ok
    }

    /// (a new picture's steps follow)
    pub fn forget_steps(&mut self) {
        self.steps.clear();
    }
}
