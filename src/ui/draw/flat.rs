//! Draws a canvas (canvas.rs): rectangles, all of them in one pass, by one shader (flat.wgsl) that works out round corners,
//! borders, shadows and what cuts them off for each pixel. What needs more than that is drawn to a texture before, and is a
//! picture then. It's how interfaces are mostly drawn (Zed's GPUI, Qt Quick, Firefox's WebRender): there's next to nothing to work
//! out for the processor, and the graphics card is given a handful of draws.

use super::canvas::{Body, Canvas, Tex};
use super::paint::{options, Gpu};
use super::sheet::Sheets;
use std::collections::HashMap;
use vello_common::color::Srgb;
use vello_common::peniko::Gradient;
use vello_gpu::{Resources, TextureBinding, TextureBindings, TextureId};

/// a rectangle, as the shader has it (all in flat.wgsl's order)
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Quad {
    pub t: [f32; 4],
    pub at: [f32; 4],
    pub rect: [f32; 4],
    pub radii: [f32; 4],
    pub color: [f32; 4],
    pub map: [f32; 4],
    pub more: [f32; 4],
    pub clip: [f32; 4],
    pub round_t: [f32; 4],
    pub round_at: [f32; 4],
    pub round_radii: [f32; 4],
    pub fade: [f32; 4],
    pub size: [f32; 4],
}

const PARTS: usize = std::mem::size_of::<Quad>() / 16;

pub(super) mod kind {
    pub const BOX: f32 = 0.0;
    pub const BORDER: f32 = 1.0;
    pub const SHADOW: f32 = 2.0;
    pub const PICTURE: f32 = 3.0;
    pub const FINE: f32 = 4.0;
    pub const MASK: f32 = 5.0;
    pub const LINEAR: f32 = 6.0;
    pub const RADIAL: f32 = 7.0;
    pub const SWEEP: f32 = 8.0;
    pub const CRISP: f32 = 9.0;
}

/// the kinds that come as large areas, each with a pipeline of its own
pub(super) const SINGLE: [f32; 4] = [kind::BOX, kind::SHADOW, kind::PICTURE, kind::LINEAR];

/// a ramp's steps, and how many gradients there's room for
const STEPS: u32 = 1024;
const RAMPS: u32 = 256;

/// the gradients' colours, a row for each
struct Ramps {
    tex: wgpu::Texture,
    rows: HashMap<Vec<u32>, u32>,
}

/// a texture for a part that's drawn by itself, free again once it's in the picture
struct Spare {
    view: wgpu::TextureView,
    group: wgpu::BindGroup,
    size: (u32, u32),
    used: u64,
    busy: bool,
}

pub(super) struct Flat {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// for all kinds, and for each kind by itself (see `Run::only`)
    pipeline: wgpu::RenderPipeline,
    single: [wgpu::RenderPipeline; SINGLE.len()],
    layout: wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
    /// the ramps and the sampler
    common: wgpu::BindGroup,
    /// (for what has no texture)
    blank: wgpu::BindGroup,
    pub sheets: Sheets,
    ramps: Ramps,
    groups: HashMap<TextureId, wgpu::BindGroup>,
    spares: Vec<Spare>,
    /// the rectangles of this frame's canvases, one after another
    buffer: wgpu::Buffer,
    filled: u64,
    frame: u64,
}

pub(super) fn group(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, view: &wgpu::TextureView) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("mps flat"),
        layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) }],
    })
}

fn buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor { label: Some("mps flat"), size, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false })
}

impl Flat {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, format: wgpu::TextureFormat) -> Flat {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("mps flat"), source: wgpu::ShaderSource::Wgsl(include_str!("flat.wgsl").into()) });
        let texture = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let layout_of = |entries: &[wgpu::BindGroupLayoutEntry]| device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("mps flat"), entries });
        let sampler = wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None };
        let (first, layout) = (layout_of(&[texture, sampler]), layout_of(&[texture]));
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("mps flat"), bind_group_layouts: &[Some(&first), Some(&layout)], immediate_size: 0 });
        let attributes: [wgpu::VertexAttribute; PARTS] = std::array::from_fn(|i| wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: i as u64 * 16, shader_location: i as u32 });
        let pipeline_for = |only: f64| device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mps flat"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<Quad>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &attributes })],
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions { constants: &[("ONLY", only)], ..Default::default() },
                targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let ramps = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mps gradients"),
            size: wgpu::Extent3d { width: STEPS, height: RAMPS, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = ramps.create_view(&Default::default());
        let smooth = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("mps flat"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() });
        let common = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mps flat"),
            layout: &first,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&smooth) }],
        });
        let blank = group(&device, &layout, &view);
        Flat {
            pipeline: pipeline_for(-1.0),
            single: SINGLE.map(|k| pipeline_for(k as f64)),
            common,
            blank,
            sheets: Sheets::new(device.clone(), layout.clone(), format),
            ramps: Ramps { tex: ramps, rows: HashMap::new() },
            groups: HashMap::new(),
            spares: vec![],
            buffer: buffer(&device, 256 << 10),
            filled: 0,
            frame: 0,
            layout,
            format,
            device,
            queue,
        }
    }

    /// before a frame. True: what canvases of earlier frames show may not be there any more
    pub fn begin_frame(&mut self, bindings: &TextureBindings) -> bool {
        self.filled = 0;
        self.frame += 1;
        let frame = self.frame;
        self.groups.retain(|id, _| bindings.contains(*id));
        self.spares.retain(|s| frame - s.used < 120);
        let full = self.ramps.rows.len() as u32 > RAMPS * 3 / 4;
        if full {
            self.ramps.rows.clear();
        }
        self.sheets.renew() | full
    }

    /// a gradient's row (None: there's no room left in this frame)
    pub fn ramp(&mut self, g: &Gradient) -> Option<f32> {
        let stops: Vec<(f32, [f32; 4])> = g.stops.iter().map(|s| (s.offset, s.color.to_alpha_color::<Srgb>().components)).collect();
        let key: Vec<u32> = stops.iter().flat_map(|(o, c)| [*o, c[0], c[1], c[2], c[3]]).map(f32::to_bits).collect();
        if let Some(r) = self.ramps.rows.get(&key) {
            return Some(*r as f32);
        }
        let row = self.ramps.rows.len() as u32;
        if row >= RAMPS || stops.is_empty() {
            return None;
        }
        let texels = steps(&stops);
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &self.ramps.tex, mip_level: 0, origin: wgpu::Origin3d { x: 0, y: row, z: 0 }, aspect: wgpu::TextureAspect::All },
            &texels,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(STEPS * 4), rows_per_image: Some(1) },
            wgpu::Extent3d { width: STEPS, height: 1, depth_or_array_layers: 1 },
        );
        self.ramps.rows.insert(key, row);
        Some(row as f32)
    }

    fn spare(&mut self, size: (u32, u32)) -> usize {
        let i = self.spares.iter().position(|s| !s.busy && s.size == size).unwrap_or_else(|| {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("mps part"),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            let group = group(&self.device, &self.layout, &view);
            self.spares.push(Spare { view, group, size, used: 0, busy: false });
            self.spares.len() - 1
        });
        self.spares[i].used = self.frame;
        self.spares[i].busy = true;
        i
    }

    /// draws a canvas into a texture of its size (`over`: over what's in it)
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, gpu: &mut Gpu, res: &mut Resources, bindings: &TextureBindings, canvas: &Canvas, view: &wgpu::TextureView, over: bool, step: &str) -> Result<(), String> {
        self.sheets.draw(gpu, res, bindings);
        // (each part's texture, in the order they're drawn: what a part shows comes before it)
        let mut made: Vec<usize> = Vec::with_capacity(canvas.parts.len());
        for part in &canvas.parts {
            let i = self.spare(part.size);
            let view = self.spares[i].view.clone();
            self.body(gpu, res, bindings, &part.body, &view, false, &made)?;
            made.push(i);
        }
        gpu.sends.borrow_mut().mark("parts");
        self.body(gpu, res, bindings, canvas.main(), view, over, &made)?;
        gpu.sends.borrow_mut().mark(step);
        for i in made {
            self.spares[i].busy = false;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn body(&mut self, gpu: &mut Gpu, res: &mut Resources, bindings: &TextureBindings, body: &Body, view: &wgpu::TextureView, over: bool, made: &[usize]) -> Result<(), String> {
        let (quads, runs) = match body {
            Body::Vello(scene) => {
                let target = vello_gpu::RenderTarget { view, depth_view: None };
                let mut sends = gpu.sends.borrow_mut();
                return gpu.renderer.render(scene, res, sends.scene(), target, bindings, options(over)).map_err(|e| format!("{e:?}"));
            }
            Body::Flat { quads, runs } => (quads, runs),
        };
        if quads.is_empty() && over {
            return Ok(());
        }
        // SAFETY: a Quad is 52 floats and nothing else
        let bytes = unsafe { std::slice::from_raw_parts(quads.as_ptr().cast::<u8>(), std::mem::size_of_val(&quads[..])) };
        let len = bytes.len() as u64;
        if self.filled + len > self.buffer.size() {
            // (passes that read the old one keep it)
            self.buffer = buffer(&self.device, (len * 2).max(self.buffer.size() * 2));
            self.filled = 0;
        }
        let from = self.filled;
        if len > 0 {
            self.queue.write_buffer(&self.buffer, from, bytes);
        }
        self.filled += len;
        for r in runs {
            if let Tex::Id(id) = r.tex {
                if !self.groups.contains_key(&id) {
                    if let Some(TextureBinding::TextureView(view)) = bindings.get(id) {
                        self.groups.insert(id, group(&self.device, &self.layout, view));
                    }
                }
            }
        }
        let mut sends = gpu.sends.borrow_mut();
        let load = if over { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) };
        let mut pass = sends.encoder().begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mps flat"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load, store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if len == 0 {
            return Ok(());
        }
        pass.set_bind_group(0, &self.common, &[]);
        pass.set_vertex_buffer(0, self.buffer.slice(from..from + len));
        for r in runs {
            let group = match r.tex {
                Tex::None => &self.blank,
                Tex::Id(id) => match self.groups.get(&id) {
                    Some(g) => g,
                    None => continue,
                },
                Tex::Sheet(n) => self.sheets.group(n),
                Tex::Part(n) => &self.spares[made[n]].group,
            };
            pass.set_pipeline(r.only.map_or(&self.pipeline, |n| &self.single[n]));
            pass.set_bind_group(1, group, &[]);
            pass.draw(0..4, r.from as u32..r.to as u32);
        }
        Ok(())
    }
}

/// a gradient's colours, step by step, times their alpha
fn steps(stops: &[(f32, [f32; 4])]) -> Vec<u8> {
    let pre = |c: [f32; 4]| [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
    let mut out = Vec::with_capacity(STEPS as usize * 4);
    let mut n = 0;
    for i in 0..STEPS {
        let t = i as f32 / (STEPS - 1) as f32;
        while n < stops.len() && stops[n].0 <= t {
            n += 1;
        }
        let c = match (n.checked_sub(1).map(|b| stops[b]), stops.get(n)) {
            (Some((from, a)), Some((to, b))) => {
                let (p, a, b) = ((t - from) / (to - from).max(1e-9), pre(a), pre(*b));
                std::array::from_fn(|k| a[k] + (b[k] - a[k]) * p)
            }
            (Some((_, c)), None) => pre(c),
            (None, Some((_, c))) => pre(*c),
            (None, None) => [0.0; 4],
        };
        out.extend(c.map(|v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quad_is_what_the_shader_reads() {
        assert_eq!(std::mem::size_of::<Quad>(), PARTS * 16);
        assert_eq!(PARTS, 13);
    }

    #[test]
    fn ramps_go_from_stop_to_stop() {
        let s = steps(&[(0.0, [1.0, 0.0, 0.0, 1.0]), (0.5, [0.0, 1.0, 0.0, 1.0]), (1.0, [0.0, 0.0, 1.0, 0.0])]);
        assert_eq!(s[..4], [255, 0, 0, 255]);
        assert_eq!(s[s.len() - 4..], [0, 0, 0, 0]);
        let middle = 512 * 4;
        assert!(s[middle + 1] > 253 && s[middle] < 2, "{:?}", &s[middle..middle + 4]);
    }
}
