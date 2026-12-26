//! Clearing a picture and drawing another over it, as it is or scaled: the background and the video, by themselves. In
//! one of Vello's scenes that takes several times as long, as every pixel goes through all it can do (measured on a small chip:
//! most of the time a frame took).

use super::sends::Shared;
use crate::ui::Rgba;
use vello_common::kurbo::Rect;

const CODE: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;
struct Out { @builtin(position) at: vec4f, @location(0) uv: vec2f }
@vertex fn vs(@builtin(vertex_index) i: u32) -> Out {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return Out(vec4f(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0), p);
}
@fragment fn exact(v: Out) -> @location(0) vec4f { return textureLoad(src, vec2i(v.at.xy), 0); }
@fragment fn scaled(v: Out) -> @location(0) vec4f { return textureSampleLevel(src, smp, v.uv, 0.0); }
"#;

pub struct Blits {
    device: wgpu::Device,
    sends: Shared,
    exact: wgpu::RenderPipeline,
    scaled: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

/// a picture and where it goes in the target (in its pixels; it may reach past it)
pub struct Placed<'a> {
    pub view: &'a wgpu::TextureView,
    pub size: (u32, u32),
    pub at: Rect,
}

/// a part of a picture, in pixels: x, y, width, height
pub type Region = [u32; 4];

/// a rectangle's pixels in a picture of `size`: all it touches
pub fn region(r: Rect, size: (u32, u32)) -> Region {
    let cut = |v: f64, to: u32| v.clamp(0.0, to as f64) as u32;
    let (x0, y0) = (cut(r.x0.floor(), size.0), cut(r.y0.floor(), size.1));
    let (x1, y1) = (cut(r.x1.ceil(), size.0), cut(r.y1.ceil(), size.1));
    [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
}

impl Blits {
    pub fn new(device: wgpu::Device, sends: Shared, format: wgpu::TextureFormat) -> Blits {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("mps blit"), source: wgpu::ShaderSource::Wgsl(CODE.into()) });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty, count: None };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mps blit"),
            entries: &[
                entry(0, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
                entry(1, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("mps blit"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = |entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("mps blit"),
                layout: Some(&pl),
                vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("mps blit"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Blits { exact: pipeline("exact"), scaled: pipeline("scaled"), layout, sampler, device, sends }
    }

    /// fills the target with a colour (None: what's in it stays), then draws a picture over it, within `part` of it
    pub fn draw(&self, target: &wgpu::TextureView, size: (u32, u32), clear: Option<Rgba>, picture: Option<Placed>, part: Region) {
        // (nothing of it in there)
        let picture = picture.filter(|p| part[2] > 0 && part[3] > 0 && p.at.width() > 0.0 && p.at.height() > 0.0);
        if clear.is_none() && picture.is_none() {
            return;
        }
        let load = match clear {
            // (as Vello has them: colours times their alpha)
            Some([r, g, b, a]) => wgpu::LoadOp::Clear(wgpu::Color { r: (r * a) as f64, g: (g * a) as f64, b: (b * a) as f64, a: a as f64 }),
            None => wgpu::LoadOp::Load,
        };
        let group = picture.as_ref().map(|p| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("mps blit"),
                layout: &self.layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(p.view) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) }],
            })
        });
        let mut sends = self.sends.borrow_mut();
        let mut pass = sends.encoder().begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mps blit"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: target, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load, store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if let Some(p) = picture {
            let same = p.size == size && p.at == Rect::new(0.0, 0.0, size.0 as f64, size.1 as f64);
            pass.set_pipeline(if same { &self.exact } else { &self.scaled });
            pass.set_bind_group(0, &group.unwrap(), &[]);
            pass.set_viewport(p.at.x0 as f32, p.at.y0 as f32, p.at.width() as f32, p.at.height() as f32, 0.0, 1.0);
            pass.set_scissor_rect(part[0], part[1], part[2], part[3]);
            pass.draw(0..3, 0..1);
        }
        drop(pass);
        sends.mark("video");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_stay_inside() {
        assert_eq!(region(Rect::new(-5.0, 2.5, 10.2, 7.0), (100, 50)), [0, 2, 11, 5]);
        assert_eq!(region(Rect::new(90.0, 40.0, 300.0, 300.0), (100, 50)), [90, 40, 10, 10]);
        assert_eq!(region(Rect::new(200.0, 0.0, 300.0, 10.0), (100, 50))[2], 0);
    }
}
