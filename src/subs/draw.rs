//! Draws a subtitle picture into a texture of the window's size: each of libass's pieces
//! is a rectangle of one colour, as see-through as the sheet says; those of picture
//! subtitles have their own colours, and are scaled (linearly, as mpv does).

use super::Drawing;

const SHADER: &str = r#"
struct Piece {
    @location(0) rect: vec4f,     // x, y, width, height in the window
    @location(1) at: vec4f,       // its place in the sheet, the same
    @location(2) color: vec4f,
}
struct Out {
    @builtin(position) pos: vec4f,
    @location(0) at: vec2f,
    @location(1) @interpolate(flat) color: vec4f,
}
@group(0) @binding(0) var sheet: texture_2d<f32>;
@group(0) @binding(1) var<uniform> size: vec4f;       // the window; z: 1 for colours in the sheet
@group(0) @binding(2) var linear: sampler;

@vertex fn vertex(@builtin(vertex_index) i: u32, p: Piece) -> Out {
    let corner = vec2f(f32(i & 1u), f32(i >> 1u));
    let q = (p.rect.xy + corner * p.rect.zw) / size.xy;
    return Out(vec4f(q.x * 2.0 - 1.0, 1.0 - q.y * 2.0, 0.0, 1.0), p.at.xy + corner * p.at.zw, p.color);
}
@fragment fn fragment(o: Out) -> @location(0) vec4f {
    if size.z > 0.0 {
        return textureSampleLevel(sheet, linear, o.at / vec2f(textureDimensions(sheet)), 0.0);
    }
    let a = textureLoad(sheet, vec2i(o.at), 0).r * o.color.a;
    return vec4f(o.color.rgb * a, a);
}
"#;

pub struct Painter {
    device: wgpu::Device,
    queue: wgpu::Queue,
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    largest: u32,
}

impl Painter {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, format: wgpu::TextureFormat) -> Painter {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mps subtitles"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("mps subtitles"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("mps subtitles"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let attributes = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Unorm8x4];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mps subtitles"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vertex"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout { array_stride: 36, step_mode: wgpu::VertexStepMode::Instance, attributes: &attributes })],
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fragment"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let largest = device.limits().max_texture_dimension_2d;
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("mps subtitles"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() });
        Painter { device, queue, layout, pipeline, sampler, largest }
    }

    /// draws a track's subtitles over nothing, into `view` (of their window size)
    pub fn draw(&self, d: &Drawing, view: &wgpu::TextureView) {
        let drawn = self.prepare(d);
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("mps subtitles") });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mps subtitles"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let Some((pieces, group, n)) = &drawn {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, group, &[]);
                pass.set_vertex_buffer(0, pieces.slice(..));
                pass.draw(0..4, 0..*n);
            }
        }
        self.queue.submit([enc.finish()]);
    }

    /// its pieces and sheet on the card, and how many pieces
    fn prepare(&self, p: &Drawing) -> Option<(wgpu::Buffer, wgpu::BindGroup, u32)> {
        let size = wgpu::Extent3d { width: p.sheet.0, height: p.sheet.1, depth_or_array_layers: 1 };
        // (a sheet past the card's limit: thousands of pieces at once. Nothing is better
        // than a crash)
        if size.width > self.largest || size.height > self.largest {
            return None;
        }
        let mut data = Vec::with_capacity(p.pieces.len() * 36);
        for q in &p.pieces {
            for f in [q.x as f32, q.y as f32, q.w as f32, q.h as f32, q.u as f32, q.v as f32, q.sw as f32, q.sh as f32] {
                data.extend_from_slice(&f.to_ne_bytes());
            }
            data.extend_from_slice(&q.color);
        }
        let sheet = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mps subtitles"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: if p.colors { wgpu::TextureFormat::Rgba8Unorm } else { wgpu::TextureFormat::R8Unorm },
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &sheet, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &p.data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(p.sheet.0 * if p.colors { 4 } else { 1 }), rows_per_image: Some(p.sheet.1) },
            size,
        );
        let buffer = |label, bytes: &[u8], usage| {
            let b = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: bytes.len() as u64, usage: usage | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            self.queue.write_buffer(&b, 0, bytes);
            b
        };
        let window: Vec<u8> = [p.size.0 as f32, p.size.1 as f32, p.colors as u32 as f32, 0.0].iter().flat_map(|f| f.to_ne_bytes()).collect();
        let uniform = buffer("mps subtitles window", &window, wgpu::BufferUsages::UNIFORM);
        let pieces = buffer("mps subtitles pieces", &data, wgpu::BufferUsages::VERTEX);
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mps subtitles"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&sheet.create_view(&wgpu::TextureViewDescriptor::default())) },
                wgpu::BindGroupEntry { binding: 1, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        Some((pieces, group, p.pieces.len() as u32))
    }
}
