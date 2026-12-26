//! A backdrop softened by as much as its panes ask for (`backdrop = { soft = ... }`), made small and once for all panes that
//! want the same: what's that soft has nothing fine left in it, so a shader reads it with one sample a pixel, where softening
//! it there takes nine or more from the backdrop's sizes.

use super::backdrop::BackdropTex;
use super::blit::Region;
use super::paint::{Purpose, Textures};
use wgpu::util::DeviceExt;

/// how many of its pixels a softened backdrop's deviation is at least: read smoothly, it can't be told from a full-size one
const FINE: f64 = 1.15;

// (the amounts are variances, in pixels squared of the backdrop's largest size: those add up)
const SOFTEN: &str = r#"
struct How { amount: f32, pixel: f32 }
@group(0) @binding(0) var backdrop: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;
@group(0) @binding(2) var<uniform> how: How;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
}
// what's round a point at one size, softened by `v` of its pixels squared: its nearest 10 by 10 pixels, four at a time
fn round(at: vec2f, level: f32, v: f32) -> vec4f {
    let q = at * exp2(-level) - 0.5;
    let i = floor(q);
    let f = q - i;
    let texel = 1.0 / vec2f(textureDimensions(backdrop, u32(level)));
    var sum = vec4f(0.0);
    var all = 0.0;
    for (var y = -4.0; y < 5.0; y += 2.0) {
        let wy = exp(-0.5 / v * vec2f((y - f.y) * (y - f.y), (y + 1.0 - f.y) * (y + 1.0 - f.y)));
        for (var x = -4.0; x < 5.0; x += 2.0) {
            let wx = exp(-0.5 / v * vec2f((x - f.x) * (x - f.x), (x + 1.0 - f.x) * (x + 1.0 - f.x)));
            let w = (wx.x + wx.y) * (wy.x + wy.y);
            let to = vec2f(x + wx.y / (wx.x + wx.y), y + wy.y / (wy.x + wy.y));
            sum += w * textureSampleLevel(backdrop, smp, (i + 0.5 + to) * texel, level);
            all += w;
        }
    }
    return sum / all;
}
@fragment fn fs(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let p = at.xy * how.pixel;
    // the smallest size that isn't too soft yet (halving adds 0.75 of its pixels squared each time: a quarter of one of the
    // last size's, together), and what's left to do there
    let top = f32(textureNumLevels(backdrop) - 1u);
    let level = clamp(floor(0.5 * log2((how.amount + 0.25) * 12.0 / 7.0)), 0.0, top);
    let left = max((how.amount + 0.25) * exp2(-2.0 * level) - 0.25, 0.05);
    if (left <= 2.1) { return round(p, level, left); }
    // (more than the smallest size gives: from four points round it)
    let d = sqrt(left - 2.1) * exp2(level);
    return 0.25 * (round(p + vec2f(d, d), level, 2.1) + round(p + vec2f(d, -d), level, 2.1) + round(p + vec2f(-d, d), level, 2.1) + round(p - vec2f(d, d), level, 2.1));
}
"#;

pub(super) struct Softener {
    format: wgpu::TextureFormat,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

impl Softener {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Softener {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("mps soften"), source: wgpu::ShaderSource::Wgsl(SOFTEN.into()) });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty, count: None };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mps soften"),
            entries: &[
                entry(0, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
                entry(1, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                entry(2, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("mps soften"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mps soften"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })] }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("mps soften"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Softener { format, pipeline, layout, sampler }
    }
}

/// one softened backdrop, ready to be drawn (again)
pub(super) struct Soft {
    group: wgpu::BindGroup,
    target: wgpu::TextureView,
    part: Region,
}

impl Textures {
    /// the `n`th softened texture of a list, made of the backdrop `t`: by a deviation of `sigma` of its pixels, where `part` of it
    /// is. What draws it, and what shaders read
    pub(super) fn soft(&mut self, (upper, n): (bool, usize), t: &BackdropTex, sigma: f64, part: Region, format: wgpu::TextureFormat) -> (Soft, (wgpu::TextureView, u64)) {
        let halved = (sigma / FINE).log2().floor().clamp(0.0, 5.0) as u32;
        let (w, h) = (t.tex.width().div_ceil(1 << halved), t.tex.height().div_ceil(1 << halved));
        let (view, id, _) = self.offscreen(Purpose::Soft(upper, n), w, h, format);
        // (reading between its pixels softens a little more: a sixth of a pixel squared)
        let pixel = (1u32 << halved) as f64;
        let amount = (sigma * sigma - if halved > 0 { pixel * pixel / 6.0 } else { 0.0 }).max(0.0);
        if self.softener.as_ref().is_none_or(|s| s.format != format) {
            self.softener = Some(Softener::new(&self.device, format));
        }
        let s = self.softener.as_ref().unwrap();
        let how: Vec<u8> = [amount as f32, pixel as f32, 0.0, 0.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let buffer = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("mps soften"), contents: &how, usage: wgpu::BufferUsages::UNIFORM });
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mps soften"),
            layout: &s.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&t.view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&s.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: buffer.as_entire_binding() },
            ],
        });
        // (and the pixels next to it, which are read with it)
        let (x, y) = ((part[0] >> halved).saturating_sub(1), (part[1] >> halved).saturating_sub(1));
        let (x1, y1) = (((part[0] + part[2]).div_ceil(1 << halved) + 1).min(w), ((part[1] + part[3]).div_ceil(1 << halved) + 1).min(h));
        let part = [x, y, x1.saturating_sub(x), y1.saturating_sub(y)];
        (Soft { group, target: view.clone(), part }, (view, id))
    }

    pub(super) fn soften(&mut self, soft: &Soft) {
        let s = self.softener.as_ref().expect("made with the first");
        let mut sends = self.sends.borrow_mut();
        {
            let mut pass = sends.encoder().begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mps soften"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &soft.target, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store } })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_scissor_rect(soft.part[0], soft.part[1], soft.part[2], soft.part[3]);
            pass.set_pipeline(&s.pipeline);
            pass.set_bind_group(0, &soft.group, &[]);
            pass.draw(0..3, 0..1);
        }
        sends.mark("soften");
    }
}
