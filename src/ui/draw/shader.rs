//! Interface shaders: a plugin's WGSL drawn into a texture, which the element shows.
//!
//! The plugin writes `fn shade(p: vec2f) -> vec4f`: `p` is a point in the element's content
//! box (units, from its top left corner, at a pixel's centre) and the result is a colour
//! (straight alpha, sRGB values as in `#rrggbb`). mps adds its own declarations after the
//! plugin's code, so line numbers in errors stay the plugin's:
//!
//! - `mps.size`, `mps.pointer`, `mps.time`, `mps.scale`, `mps.texel` (see `PRELUDE`)
//! - `input0` to `input3`: pictures (`texture_2d<f32>`, premultiplied), with `mps_sampler`
//! - `params`: when the plugin declares `struct Params { ... }`, a uniform of that type,
//!   filled by name from Lua (f32, i32, u32 and vectors of them)

use crate::ui::{ColorSpec, Rgba};
use std::collections::{BTreeMap, HashMap};
use wgpu::naga;

/// the largest side of a shader's texture, in device pixels
pub const MAX_SIDE: u32 = 4096;
/// how many pictures a shader can read
pub const INPUTS: usize = 4;
/// how many layers a shader can read
pub const LAYERS: usize = 4;
/// textures besides the pictures: layer0 to layer3, backdrop, content, backdrop_soft
pub const EXTRA: usize = LAYERS + 3;

const PRELUDE: &str = r#"

// ---- declared by mps
struct MpsInfo {
    size: vec2f,
    pointer: vec2f,
    time: f32,
    scale: f32,
    texel: vec2f,
    budget: u32,
    soft: f32,
    screen: mat3x2f,
    radius: vec4f,
}
@group(0) @binding(0) var<uniform> mps: MpsInfo;
@group(0) @binding(1) var mps_sampler: sampler;
@group(0) @binding(2) var input0: texture_2d<f32>;
@group(0) @binding(3) var input1: texture_2d<f32>;
@group(0) @binding(4) var input2: texture_2d<f32>;
@group(0) @binding(5) var input3: texture_2d<f32>;
@group(0) @binding(7) var layer0: texture_2d<f32>;
@group(0) @binding(8) var layer1: texture_2d<f32>;
@group(0) @binding(9) var layer2: texture_2d<f32>;
@group(0) @binding(10) var layer3: texture_2d<f32>;
@group(0) @binding(11) var backdrop: texture_2d<f32>;
@group(0) @binding(12) var content: texture_2d<f32>;
@group(0) @binding(13) var backdrop_soft: texture_2d<f32>;
fn mps_screen_uv(p: vec2f) -> vec2f { return mps.screen * vec3f(p, 1.0); }
@vertex fn mps_vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
}
@fragment fn mps_fragment(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let c = shade(at.xy * mps.texel);
    let a = clamp(c.a, 0.0, 1.0);
    return vec4f(clamp(c.rgb, vec3f(0.0), vec3f(1.0)) * a, a);
}
"#;
const PARAMS_DECL: &str = "@group(0) @binding(6) var<uniform> params: Params;\n";

/// the names mps declares (a plugin's shader can't use them for its own things)
pub const RESERVED: &str = "mps, MpsInfo, mps_sampler, input0 to input3, layer0 to layer3, backdrop, backdrop_soft, content, mps_screen_uv, params, mps_vertex, mps_fragment, mps_loops";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Lane {
    F32,
    I32,
    U32,
}

/// one member of the plugin's `Params`
#[derive(Clone, Debug)]
pub struct Field {
    pub name: String,
    /// offset in 4-byte words
    pub word: usize,
    pub lane: Lane,
    /// 1 for a scalar, 2 to 4 for a vector
    pub count: usize,
    /// whether the shader reads it
    pub read: bool,
}

/// What a shader reads of what it's given. What it doesn't is left out, so it doesn't run again when only that changes. All of it is
/// read by its name, so a name that isn't in the code isn't read (one that means something else there counts all the same).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reads {
    pub pointer: bool,
    pub time: bool,
    pub scale: bool,
    pub screen: bool,
    pub radius: bool,
    pub inputs: [bool; INPUTS],
    pub layers: bool,
    pub backdrop: bool,
    pub soft: bool,
}

/// how often each word is in a shader's code, comments left out
fn words(code: &str) -> HashMap<&str, usize> {
    let mut out: HashMap<&str, usize> = HashMap::new();
    let mut rest = code;
    while let Some(c) = rest.chars().next() {
        let len = if rest.starts_with("//") {
            rest.find(['\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}']).unwrap_or(rest.len())
        } else if rest.starts_with("/*") {
            // (they can hold others)
            let (mut depth, mut at) = (1, 2);
            while depth > 0 && at < rest.len() {
                let two = &rest.as_bytes()[at..rest.len().min(at + 2)];
                let way = if two == b"/*" { 1 } else if two == b"*/" { -1 } else { 0 };
                depth += way;
                at += if way == 0 { 1 } else { 2 };
            }
            at
        } else if c.is_alphanumeric() || c == '_' {
            let len = rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len());
            *out.entry(&rest[..len]).or_default() += 1;
            len
        } else {
            c.len_utf8()
        };
        rest = &rest[len..];
    }
    out
}

impl Reads {
    fn of(words: &HashMap<&str, usize>) -> Reads {
        let has = |w: &str| words.contains_key(w);
        Reads {
            pointer: has("pointer"),
            time: has("time"),
            scale: has("scale"),
            screen: has("screen") || has("mps_screen_uv"),
            radius: has("radius"),
            inputs: std::array::from_fn(|n| has(["input0", "input1", "input2", "input3"][n])),
            layers: ["layer0", "layer1", "layer2", "layer3"].iter().any(|l| has(l)),
            backdrop: ["backdrop", "backdrop_soft", "soft"].iter().any(|w| has(w)),
            soft: has("backdrop_soft") || has("soft"),
        }
    }
}

/// a checked shader, ready for the interface layer to build
pub struct Program {
    /// tells programs apart (a hash of the full code)
    pub key: u64,
    /// its file's name, for the log
    pub name: String,
    /// the members of `Params` and its size in words (none: the shader has no `Params`)
    pub params: Option<(Vec<Field>, usize)>,
    pub reads: Reads,
    /// the checked module, with its loops held to `mps.budget` (what the card runs)
    pub module: std::sync::Arc<naga::Module>,
}

/// the loop iterations a shader may run per pixel, all loops together, unless the
/// element says otherwise (`loop_budget`)
pub const DEFAULT_BUDGET: u32 = 4096;

/// Holds every loop to one budget per pixel: each pass through any loop counts, and once
/// the count passes `mps.budget` every loop stops. WGSL has no recursion, so loops are the
/// only way a shader can run without end: with this, every pixel finishes.
fn add_loop_budget(m: &mut naga::Module) -> Result<(), String> {
    use naga::{Expression as E, Span, Statement as S};
    let sp = Span::UNDEFINED;
    let info = m.global_variables.iter().find(|(_, g)| g.name.as_deref() == Some("mps")).map(|(h, _)| h).ok_or("mps: not found")?;
    let naga::TypeInner::Struct { members, .. } = &m.types[m.global_variables[info].ty].inner else { return Err("MpsInfo: not a struct".into()) };
    let field = members.iter().position(|x| x.name.as_deref() == Some("budget")).ok_or("MpsInfo.budget: not found")? as u32;
    let u32_ty = m.types.insert(naga::Type { name: None, inner: naga::TypeInner::Scalar(naga::Scalar::U32) }, sp);
    let zero = m.global_expressions.append(E::Literal(naga::Literal::U32(0)), sp);
    let counter = m.global_variables.append(
        naga::GlobalVariable { name: Some("mps_loops".into()), space: naga::AddressSpace::Private, binding: None, ty: u32_ty, init: Some(zero), memory_decorations: Default::default() },
        sp,
    );
    fn patch(block: &mut naga::Block, ex: &mut naga::Arena<naga::Expression>, counter: naga::Handle<naga::GlobalVariable>, info: naga::Handle<naga::GlobalVariable>, field: u32) {
        let sp = Span::UNDEFINED;
        for st in block.iter_mut() {
            match st {
                S::Block(b) => patch(b, ex, counter, info, field),
                S::If { accept, reject, .. } => {
                    patch(accept, ex, counter, info, field);
                    patch(reject, ex, counter, info, field);
                }
                S::Switch { cases, .. } => {
                    for c in cases.iter_mut() {
                        patch(&mut c.body, ex, counter, info, field);
                    }
                }
                S::Loop { body, continuing, .. } => {
                    patch(body, ex, counter, info, field);
                    patch(continuing, ex, counter, info, field);
                    let ptr = ex.append(E::GlobalVariable(counter), sp);
                    let one = ex.append(E::Literal(naga::Literal::U32(1)), sp);
                    let info_ptr = ex.append(E::GlobalVariable(info), sp);
                    let load = ex.append(E::Load { pointer: ptr }, sp);
                    let add = ex.append(E::Binary { op: naga::BinaryOperator::Add, left: load, right: one }, sp);
                    let lim_ptr = ex.append(E::AccessIndex { base: info_ptr, index: field }, sp);
                    let lim = ex.append(E::Load { pointer: lim_ptr }, sp);
                    let over = ex.append(E::Binary { op: naga::BinaryOperator::Greater, left: add, right: lim }, sp);
                    let mut stop = naga::Block::new();
                    stop.push(S::Break, sp);
                    let mut head = naga::Block::new();
                    head.push(S::Emit(naga::Range::new_from_bounds(load, over)), sp);
                    head.push(S::Store { pointer: ptr, value: add }, sp);
                    head.push(S::If { condition: over, accept: stop, reject: naga::Block::new() }, sp);
                    body.splice(0..0, head);
                }
                _ => {}
            }
        }
    }
    for (_, f) in m.functions.iter_mut() {
        patch(&mut f.body, &mut f.expressions, counter, info, field);
    }
    for ep in m.entry_points.iter_mut() {
        patch(&mut ep.function.body, &mut ep.function.expressions, counter, info, field);
    }
    Ok(())
}

/// a value for one member of `Params`, as the plugin gave it
#[derive(Clone, Debug)]
pub enum ParamVal {
    Nums(Vec<f64>),
    Color(ColorSpec),
}

fn compose(user: &str, with_params: bool) -> String {
    let mut s = String::with_capacity(user.len() + PRELUDE.len() + PARAMS_DECL.len());
    s.push_str(user);
    s.push_str(PRELUDE);
    if with_params {
        s.push_str(PARAMS_DECL);
    }
    s
}

/// checks a plugin's shader and works out its `Params`; `origin` names it in errors
pub fn compile(user: &str, origin: &str) -> Result<Program, String> {
    if user.len() > 1 << 20 {
        return Err(format!("{origin}: a shader can be at most 1 MiB"));
    }
    // With `params` declared first: when the plugin has no `Params`, the only complaint is
    // about that name in mps's own part, and it's parsed again without it.
    let mut code = compose(user, true);
    let mut with_params = true;
    let module = match naga::front::wgsl::parse_str(&code) {
        Ok(m) => m,
        Err(e) => {
            let ours = e.labels().any(|(span, _)| span.to_range().is_some_and(|r| r.start >= user.len() && code.get(r) == Some("Params")));
            if !ours {
                return Err(explain(&e.emit_to_string_with_path(&code, origin), e.labels().any(|(s, _)| s.to_range().is_some_and(|r| r.start >= user.len()))));
            }
            code = compose(user, false);
            with_params = false;
            naga::front::wgsl::parse_str(&code).map_err(|e| {
                explain(&e.emit_to_string_with_path(&code, origin), e.labels().any(|(s, _)| s.to_range().is_some_and(|r| r.start >= user.len())))
            })?
        }
    };
    let mut module = module;
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty())
        .validate(&module)
        .map_err(|e| explain(&e.emit_to_string_with_path(&code, origin), e.spans().any(|(s, _)| s.to_range().is_some_and(|r| r.start >= user.len()))))?;

    let words = words(user);
    let params = if with_params {
        let (_, ty) = module.types.iter().find(|(_, t)| t.name.as_deref() == Some("Params")).ok_or("Params: not found")?;
        let naga::TypeInner::Struct { members, span } = &ty.inner else {
            return Err(format!("{origin}: Params must be a struct"));
        };
        let mut fields = vec![];
        for m in members {
            let name = m.name.clone().unwrap_or_default();
            let (scalar, count) = match &module.types[m.ty].inner {
                naga::TypeInner::Scalar(s) => (*s, 1),
                naga::TypeInner::Vector { size, scalar } => (*scalar, *size as usize),
                _ => return Err(format!("{origin}: Params.{name}: a member can be f32, i32, u32, or a vector of them")),
            };
            let lane = match (scalar.kind, scalar.width) {
                (naga::ScalarKind::Float, 4) => Lane::F32,
                (naga::ScalarKind::Sint, 4) => Lane::I32,
                (naga::ScalarKind::Uint, 4) => Lane::U32,
                _ => return Err(format!("{origin}: Params.{name}: a member can be f32, i32, u32, or a vector of them")),
            };
            // (once is where it's declared)
            let read = words.get(&name[..]).is_some_and(|n| *n > 1);
            fields.push(Field { name, word: m.offset as usize / 4, lane, count, read });
        }
        if *span as usize > 4096 {
            return Err(format!("{origin}: Params can be at most 4096 bytes"));
        }
        Some((fields, (*span as usize).div_ceil(16) * 4))
    } else {
        None
    };
    add_loop_budget(&mut module)?;
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty())
        .validate(&module)
        .map_err(|e| format!("{origin}: after mps limited its loops, the shader no longer checks out (please report this): {}", e.emit_to_string(&code)))?;
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    code.hash(&mut h);
    Ok(Program { key: h.finish(), name: origin.rsplit('/').next().unwrap_or(origin).into(), params, reads: Reads::of(&words), module: std::sync::Arc::new(module) })
}

/// a naga message, with a hint when the trouble is in mps's part
fn explain(msg: &str, ours: bool) -> String {
    let msg = msg.trim_end();
    if ours {
        format!("{msg}\n(the error is in what mps adds after your code: the shader must have `fn shade(p: vec2f) -> vec4f`, and can't declare {RESERVED})")
    } else {
        msg.to_string()
    }
}

impl Program {
    /// checks a value for one member of `Params`
    pub fn check(&self, name: &str, v: &ParamVal) -> Result<(), String> {
        let Some((fields, _)) = &self.params else {
            return Err("this shader has no Params struct".into());
        };
        let Some(f) = fields.iter().find(|f| f.name == name) else {
            let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
            return Err(format!("params: the shader's Params has no \"{name}\" (it has {})", names.join(", ")));
        };
        match v {
            ParamVal::Nums(n) if n.len() == f.count => Ok(()),
            ParamVal::Color(_) if f.lane == Lane::F32 && f.count >= 3 => Ok(()),
            _ if f.count == 1 => Err(format!("params.{name} is a number")),
            _ if f.lane == Lane::F32 && f.count >= 3 => Err(format!("params.{name} is a list of {} numbers or a colour", f.count)),
            _ => Err(format!("params.{name} is a list of {} numbers", f.count)),
        }
    }

    /// `Params` as the shader reads it (members not given are 0)
    pub fn layout(&self, values: &BTreeMap<String, ParamVal>, theme: &HashMap<String, Rgba>) -> Vec<u32> {
        let Some((fields, words)) = &self.params else { return vec![] };
        let mut out = vec![0u32; *words];
        for f in fields.iter().filter(|f| f.read) {
            let Some(v) = values.get(&f.name) else { continue };
            let nums: Vec<f64> = match v {
                ParamVal::Nums(n) => n.clone(),
                ParamVal::Color(c) => c.within(theme).iter().map(|x| *x as f64).collect(),
            };
            for (i, x) in nums.iter().take(f.count).enumerate() {
                out[f.word + i] = match f.lane {
                    Lane::F32 => (*x as f32).to_bits(),
                    Lane::I32 => (x.round() as i32) as u32,
                    Lane::U32 => x.round().max(0.0) as u32,
                };
            }
        }
        out
    }

    /// `Params` partway from `a` to `b` (whole numbers move in whole steps)
    pub fn lerp(&self, a: &[u32], b: &[u32], t: f32) -> Vec<u32> {
        let Some((fields, _)) = &self.params else { return b.to_vec() };
        let mut out = b.to_vec();
        if a.len() != b.len() {
            return out;
        }
        for f in fields {
            for i in f.word..f.word + f.count {
                out[i] = match f.lane {
                    Lane::F32 => {
                        let (x, y) = (f32::from_bits(a[i]), f32::from_bits(b[i]));
                        (x + (y - x) * t).to_bits()
                    }
                    Lane::I32 => {
                        let (x, y) = (a[i] as i32 as f32, b[i] as i32 as f32);
                        ((x + (y - x) * t).round() as i32) as u32
                    }
                    Lane::U32 => {
                        let (x, y) = (a[i] as f32, b[i] as f32);
                        (x + (y - x) * t).round().max(0.0) as u32
                    }
                };
            }
        }
        out
    }
}

// ---------------------------------------------------------------- on the interface layer

/// a shader that's slow, or wasn't measured yet, is drawn in pieces of at most this many device pixels a side, each
/// sent to the card on its own, so other programs (the desktop) get the card between them
const TILE: u32 = 512;
/// a shader known to take less than this for all it has to draw goes to the card in one piece, with the rest of the
/// frame (see sends.rs)
const WHOLE_MS: f64 = 2.0;
/// two measured frames of a shader in a row taking longer than this (all pieces) turn it off: one
/// alone may be the card being busy with something else, or the shader's first use
const STOP_MS: f64 = 50.0;
/// one frame taking longer than this turns it off at once: the desktop stood still meanwhile
const STOP_ONE_MS: f64 = 500.0;
/// frames in a row over this are slow: the shader drops to half resolution (twice at
/// most), then is turned off
const SLOW_MS: f64 = 6.0;
const SLOW_FRAMES: u32 = 3;

struct Target {
    view: wgpu::TextureView,
    id: vello_gpu::TextureId,
    size: (u32, u32),
    program: u64,
    info: wgpu::Buffer,
    params: Option<wgpu::Buffer>,
    bind: Option<(wgpu::BindGroup, [u64; INPUTS + EXTRA])>,
    /// the frame it was last drawn in (a shader runs once a frame)
    ran: u64,
    /// what it was last drawn with (skipped when it's the same)
    last: Vec<u8>,
    used: u64,
    timing: Option<Timing>,
}

/// GPU timestamps around each piece of a shader's frame, read back a frame or two later
struct Timing {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    /// pieces in the frame being read (0: nothing in flight)
    pieces: u32,
    /// set by map_async when `read` can be read
    ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// how a shader element is doing (kept across texture changes)
#[derive(Default)]
struct Health {
    /// resolution divided by this (1, 2 or 4)
    div: u32,
    slow: u32,
    /// measured frames in a row over STOP_MS
    over: u32,
}

/// what's done about a shader after one of its frames took `ms`
#[derive(Debug, PartialEq)]
enum Verdict {
    Fine,
    /// drawn at 1/div resolution from now on
    Smaller(u32),
    Stop(String),
}

impl Health {
    fn judge(&mut self, ms: f64) -> Verdict {
        if ms > STOP_ONE_MS {
            return Verdict::Stop(format!("one frame of it took {ms:.1} ms of the graphics card (the limit is {STOP_ONE_MS} ms)"));
        }
        if ms > STOP_MS {
            self.over += 1;
            if self.over >= 2 {
                return Verdict::Stop(format!("two frames of it in a row took over {STOP_MS} ms of the graphics card (the last {ms:.1} ms)"));
            }
        } else {
            self.over = 0;
        }
        if ms <= SLOW_MS {
            self.slow = 0;
            return Verdict::Fine;
        }
        self.slow += 1;
        if self.slow < SLOW_FRAMES {
            return Verdict::Fine;
        }
        self.slow = 0;
        if self.div >= 4 {
            return Verdict::Stop(format!("it still took {ms:.1} ms a frame at a quarter of its resolution (the limit is {SLOW_MS} ms)"));
        }
        self.div *= 2;
        Verdict::Smaller(self.div)
    }
}

/// what a program took for a pixel, in ms: the most lately measured, wherever it's drawn
#[derive(Default)]
struct Pace(Option<f64>);

impl Pace {
    fn learn(&mut self, ms: f64, pixels: u64) {
        let now = ms / pixels.max(1) as f64;
        self.0 = Some(self.0.map_or(now, |was| now.max(was * 0.9)));
    }
    /// whether it's known to be done soon, at this size
    fn quick(&self, (w, h): (u32, u32)) -> bool {
        self.0.is_some_and(|ms| ms * w as f64 * h as f64 <= WHOLE_MS)
    }
}

/// room for `MpsInfo` as either lays it out
const INFO_SIZE: usize = 112;

/// The end of `MpsInfo`, from what comes after `budget`: `soft`, `screen` and `radius`. WGSL has a matrix's columns of two
/// 8 bytes apart; the GLSL naga makes of it is std140, which aligns the matrix and each column to 16.
fn after_budget(opengl: bool, soft: f32, [a, b, c, d, e, f]: [f32; 6], radius: [f32; 4]) -> Vec<f32> {
    let mut out = if opengl { vec![soft, 0.0, 0.0, a, b, 0.0, 0.0, c, d, 0.0, 0.0, e, f, 0.0, 0.0] } else { vec![soft, a, b, c, d, e, f] };
    out.extend(radius);
    out
}

struct Pipeline {
    pipeline: wgpu::RenderPipeline,
    with_params: bool,
}

/// builds and runs shaders into textures that Vello draws
pub struct Painter {
    device: wgpu::Device,
    queue: wgpu::Queue,
    sends: super::sends::Shared,
    layouts: [wgpu::BindGroupLayout; 2],
    pipeline_layouts: [wgpu::PipelineLayout; 2],
    sampler: wgpu::Sampler,
    blank: wgpu::TextureView,
    /// by program key; None: it failed to build (said once)
    pipelines: HashMap<u64, Option<Pipeline>>,
    targets: HashMap<u64, Target>,
    health: HashMap<u64, Health>,
    /// what each program takes on the card, by its key
    pace: HashMap<u64, Pace>,
    /// shaders turned off: element -> the program that was turned off
    stopped: HashMap<u64, u64>,
    /// what to tell plugins: (element, why it was turned off)
    pub stops: Vec<(u64, String)>,
    /// shaders with work on the card that hasn't finished (suspects if the card resets)
    pub outstanding: std::sync::Arc<std::sync::Mutex<HashMap<u64, u32>>>,
    timestamps: bool,
    period_ns: f64,
    opengl: bool,
    frame: u64,
}

/// what one shader element needs drawn this frame
pub struct Job<'a> {
    pub elem: u64,
    pub program: &'a Program,
    /// the size it's shown at, in device pixels (before any slowness halves it)
    pub size: (u32, u32),
    /// size, pointer, time, scale, texel: as `MpsInfo` (texel is worked out here)
    pub info: [f32; 6],
    pub budget: u32,
    pub params: &'a [u32],
    /// each input picture's texture and its picture's id
    pub inputs: [Option<(wgpu::TextureView, u64)>; INPUTS],
    /// layer0 to layer3, backdrop, content, backdrop_soft
    pub extra: [Option<(wgpu::TextureView, u64)>; EXTRA],
    /// how softened backdrop_soft is, in units (0: there's none)
    pub soft: f32,
    /// element units to the surface's 0 to 1 (columns of a 3x2 matrix)
    pub screen: [f32; 6],
    /// of its corners: top left, top right, bottom right, bottom left
    pub radius: [f32; 4],
    /// something in `extra` is another picture than the last time
    pub fed: bool,
}

impl Painter {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, sends: super::sends::Shared) -> Painter {
        let entry = |binding: u32, ty: wgpu::BindingType| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty, count: None };
        let uniform = wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None };
        let texture = wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false };
        let mut entries = vec![entry(0, uniform), entry(1, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering))];
        for i in 0..INPUTS as u32 {
            entries.push(entry(2 + i, texture));
        }
        for i in 0..EXTRA as u32 {
            entries.push(entry(7 + i, texture));
        }
        let plain = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("mps shader"), entries: &entries });
        entries.push(entry(6, uniform));
        let with = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("mps shader with params"), entries: &entries });
        let pl = |l: &wgpu::BindGroupLayout| device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("mps shader"), bind_group_layouts: &[Some(l)], immediate_size: 0 });
        let pipeline_layouts = [pl(&plain), pl(&with)];
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("mps shader"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        // (an input with no picture reads as transparent)
        let size = wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 };
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mps no picture"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &[0u8; 4],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
            size,
        );
        let blank = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let opengl = unsafe { device.as_hal::<wgpu::hal::api::Gles>() }.is_some();
        let timestamps = device.features().contains(wgpu::Features::TIMESTAMP_QUERY);
        let period_ns = queue.get_timestamp_period() as f64;
        if !timestamps {
            eprintln!("[mps] this graphics card can't time shaders: slow shaders aren't caught");
        }
        Painter {
            device,
            queue,
            sends,
            layouts: [plain, with],
            pipeline_layouts,
            sampler,
            blank,
            pipelines: HashMap::new(),
            targets: HashMap::new(),
            health: HashMap::new(), pace: HashMap::new(),
            stopped: HashMap::new(),
            stops: vec![],
            outstanding: Default::default(),
            timestamps,
            period_ns,
            opengl,
            frame: 0,
        }
    }

    fn pipeline(&mut self, p: &Program) -> bool {
        if let Some(r) = self.pipelines.get(&p.key) {
            return r.is_some();
        }
        let with_params = p.params.is_some();
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("mps plugin shader"), source: wgpu::ShaderSource::Naga(std::borrow::Cow::Owned((*p.module).clone())) });
        let pipeline = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mps plugin shader"),
            layout: Some(&self.pipeline_layouts[with_params as usize]),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("mps_vertex"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("mps_fragment"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::Rgba8Unorm, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let r = match pollster::block_on(scope.pop()) {
            None => Some(Pipeline { pipeline, with_params }),
            Some(e) => {
                eprintln!("[mps] a plugin's shader couldn't be built on this graphics card: {e}");
                None
            }
        };
        let ok = r.is_some();
        self.pipelines.insert(p.key, r);
        ok
    }

    fn stop(&mut self, elem: u64, why: String) {
        if let Some(t) = self.targets.get(&elem) {
            self.stopped.insert(elem, t.program);
        }
        eprintln!("[mps] a plugin's shader was turned off: {why}");
        self.stops.push((elem, why));
    }

    /// reads back last frames' timings and acts on slow shaders
    fn check_timings(&mut self) {
        if !self.timestamps {
            return;
        }
        let _ = self.device.poll(wgpu::PollType::Poll);
        let mut verdicts = vec![];
        for (elem, t) in self.targets.iter_mut() {
            let Some(tm) = &mut t.timing else { continue };
            if tm.pieces == 0 || !tm.ready.load(std::sync::atomic::Ordering::Acquire) {
                continue;
            }
            let mut ticks = 0u64;
            if let Ok(data) = tm.read.slice(..(tm.pieces as u64 * 16)).get_mapped_range() {
                for piece in data.as_chunks::<16>().0 {
                    let a = u64::from_le_bytes(piece[0..8].try_into().unwrap());
                    let b = u64::from_le_bytes(piece[8..16].try_into().unwrap());
                    ticks += b.saturating_sub(a);
                }
            }
            tm.read.unmap();
            tm.pieces = 0;
            tm.ready.store(false, std::sync::atomic::Ordering::Release);
            let ms = ticks as f64 * self.period_ns / 1e6;
            self.pace.entry(t.program).or_default().learn(ms, t.size.0 as u64 * t.size.1 as u64);
            verdicts.push((*elem, ms));
        }
        for (elem, ms) in verdicts {
            match self.health.entry(elem).or_insert(Health { div: 1, ..Default::default() }).judge(ms) {
                Verdict::Fine => {}
                Verdict::Smaller(div) => eprintln!("[mps] a plugin's shader is slow ({ms:.1} ms a frame): drawn at 1/{div} resolution"),
                Verdict::Stop(why) => self.stop(elem, why),
            }
        }
    }

    /// once a frame, before the shaders are drawn
    pub fn begin_frame(&mut self) {
        self.check_timings();
    }

    /// draws a shader element's texture (when it needs it); returns the texture to show
    pub fn run(&mut self, job: Job, bindings: &mut vello_gpu::TextureBindings, next_id: &mut u64) -> Option<vello_gpu::TextureId> {
        if self.stopped.get(&job.elem) == Some(&job.program.key) {
            return None;
        }
        self.stopped.remove(&job.elem);
        if !self.pipeline(job.program) {
            return None;
        }
        let div = self.health.get(&job.elem).map(|h| h.div).unwrap_or(1).max(1);
        let size = ((job.size.0 / div).max(1), (job.size.1 / div).max(1));
        let frame = self.frame;
        let fresh = match self.targets.get(&job.elem) {
            Some(t) => t.size != size || t.program != job.program.key,
            None => true,
        };
        if fresh {
            if let Some(old) = self.targets.remove(&job.elem) {
                bindings.remove(old.id);
            }
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("mps shader output"),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let id = vello_gpu::TextureId(*next_id);
            *next_id += 1;
            bindings.insert(id, view.clone());
            let buffer = |label, size: usize| {
                self.device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: size.max(16) as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false })
            };
            let info = buffer("mps shader info", INFO_SIZE);
            let params = job.program.params.as_ref().map(|(_, words)| buffer("mps shader params", words * 4));
            let pieces = size.0.div_ceil(TILE) * size.1.div_ceil(TILE);
            let timing = self.timestamps.then(|| Timing {
                queries: self.device.create_query_set(&wgpu::QuerySetDescriptor { label: Some("mps shader timing"), ty: wgpu::QueryType::Timestamp, count: pieces * 2 }),
                resolve: self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("mps shader timing"),
                    size: pieces as u64 * 16,
                    usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                }),
                read: self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("mps shader timing"),
                    size: pieces as u64 * 16,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                pieces: 0,
                ready: Default::default(),
            });
            self.targets.insert(job.elem, Target { view, id, size, program: job.program.key, info, params, bind: None, ran: u64::MAX, last: vec![], used: frame, timing });
        }
        let t = self.targets.get_mut(&job.elem).unwrap();
        t.used = frame;
        if t.ran == frame {
            return Some(t.id);
        }
        t.ran = frame;

        let ids: [u64; INPUTS + EXTRA] = std::array::from_fn(|i| if i < INPUTS { job.inputs[i].as_ref().map(|x| x.1) } else { job.extra[i - INPUTS].as_ref().map(|x| x.1) }.unwrap_or(0));
        // MpsInfo: size, pointer, time, scale, texel, budget, soft, screen, radius
        let texel = [job.info[0] / size.0 as f32, job.info[1] / size.1 as f32];
        let mut info: Vec<u8> = job.info.iter().chain(texel.iter()).flat_map(|f| f.to_le_bytes()).collect();
        info.extend(job.budget.to_le_bytes());
        info.extend(after_budget(self.opengl, job.soft, job.screen, job.radius).iter().flat_map(|f| f.to_le_bytes()));
        let mut stamp = info.clone();
        stamp.extend(job.params.iter().flat_map(|w| w.to_le_bytes()));
        stamp.extend(ids.iter().flat_map(|w| w.to_le_bytes()));
        if !fresh && !job.fed && stamp == t.last && t.bind.is_some() {
            return Some(t.id);
        }
        // (still reading the last frame's timing: draw without timing it)
        let timed = t.timing.as_ref().is_some_and(|tm| tm.pieces == 0);
        if t.bind.as_ref().map(|b| b.1) != Some(ids) {
            let mut entries = vec![
                wgpu::BindGroupEntry { binding: 0, resource: t.info.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ];
            for i in 0..INPUTS {
                let v = job.inputs[i].as_ref().map(|x| &x.0).unwrap_or(&self.blank);
                entries.push(wgpu::BindGroupEntry { binding: 2 + i as u32, resource: wgpu::BindingResource::TextureView(v) });
            }
            for i in 0..EXTRA {
                let v = job.extra[i].as_ref().map(|x| &x.0).unwrap_or(&self.blank);
                entries.push(wgpu::BindGroupEntry { binding: 7 + i as u32, resource: wgpu::BindingResource::TextureView(v) });
            }
            if let Some(p) = &t.params {
                entries.push(wgpu::BindGroupEntry { binding: 6, resource: p.as_entire_binding() });
            }
            let with = t.params.is_some();
            let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("mps shader"), layout: &self.layouts[with as usize], entries: &entries });
            t.bind = Some((group, ids));
        }
        self.queue.write_buffer(&t.info, 0, &info);
        if let Some(p) = &t.params {
            if !job.params.is_empty() {
                let bytes: Vec<u8> = job.params.iter().flat_map(|w| w.to_le_bytes()).collect();
                self.queue.write_buffer(p, 0, &bytes);
            }
        }
        t.last = stamp;
        let pipe = self.pipelines[&job.program.key].as_ref().unwrap();
        debug_assert_eq!(pipe.with_params, t.params.is_some());
        // in pieces, each submitted on its own; a quick one goes with the rest of the frame
        let quick = self.pace.get(&job.program.key).is_some_and(|p| p.quick(size));
        let mut sends = self.sends.borrow_mut();
        if !quick {
            sends.send();
        }
        let side = if quick { size.0.max(size.1) } else { TILE };
        let (cols, rows) = (size.0.div_ceil(side), size.1.div_ceil(side));
        let mut piece = 0u32;
        for row in 0..rows {
            for col in 0..cols {
                let enc = sends.encoder();
                {
                    let tw = t.timing.as_ref().filter(|_| timed).map(|tm| wgpu::RenderPassTimestampWrites {
                        query_set: &tm.queries,
                        beginning_of_pass_write_index: Some(piece * 2),
                        end_of_pass_write_index: Some(piece * 2 + 1),
                    });
                    let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("mps shader"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &t.view,
                            depth_slice: None,
                            resolve_target: None,
                            // (every pixel is drawn: nothing to clear)
                            ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: tw,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    let (x, y) = (col * side, row * side);
                    pass.set_scissor_rect(x, y, side.min(size.0 - x), side.min(size.1 - y));
                    pass.set_pipeline(&pipe.pipeline);
                    pass.set_bind_group(0, &t.bind.as_ref().unwrap().0, &[]);
                    pass.draw(0..3, 0..1);
                }
                let last = row + 1 == rows && col + 1 == cols;
                if last && timed {
                    let tm = t.timing.as_ref().unwrap();
                    let n = cols * rows;
                    enc.resolve_query_set(&tm.queries, 0..n * 2, &tm.resolve, 0);
                    enc.copy_buffer_to_buffer(&tm.resolve, 0, &tm.read, 0, n as u64 * 16);
                }
                self.outstanding.lock().unwrap().insert(job.elem, piece);
                if !quick {
                    sends.send();
                }
                piece += 1;
            }
        }
        let out = self.outstanding.clone();
        let elem = job.elem;
        sends.then(move |q| {
            q.on_submitted_work_done(move || {
                out.lock().unwrap().remove(&elem);
            })
        });
        if timed {
            let tm = t.timing.as_mut().unwrap();
            tm.pieces = cols * rows;
            let ready = tm.ready.clone();
            let (read, end) = (tm.read.clone(), tm.pieces as u64 * 16);
            sends.then(move |_| {
                read.slice(..end).map_async(wgpu::MapMode::Read, move |r| {
                    if r.is_ok() {
                        ready.store(true, std::sync::atomic::Ordering::Release);
                    }
                })
            });
        }
        sends.mark(&job.program.name);
        if !quick {
            sends.send();
        }
        Some(t.id)
    }

    /// the texture a shader drew last, without running it (for drawing layers into textures
    /// before the frame's shaders have run)
    pub fn peek(&self, elem: u64) -> Option<vello_gpu::TextureId> {
        self.targets.get(&elem).filter(|t| t.ran != u64::MAX).map(|t| t.id)
    }

    /// the size of an element's texture: one that was too slow is drawn smaller than it's shown
    pub fn size(&self, elem: u64) -> Option<(u32, u32)> {
        self.targets.get(&elem).map(|t| t.size)
    }

    /// after a frame: lets go of the textures of shaders not drawn for a while
    pub fn end_frame(&mut self, bindings: &mut vello_gpu::TextureBindings) {
        self.frame += 1;
        let frame = self.frame;
        let old: Vec<u64> = self.targets.iter().filter(|(_, t)| frame - t.used > 600).map(|(k, _)| *k).collect();
        for k in old {
            if let Some(t) = self.targets.remove(&k) {
                bindings.remove(t.id);
            }
            self.health.remove(&k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_are_found_and_laid_out() {
        let p = compile(
            "struct Params { speed: f32, tint: vec4f, count: i32 }\nfn shade(p: vec2f) -> vec4f { return params.tint * params.speed + vec4f(f32(params.count)); }",
            "t.wgsl",
        )
        .unwrap();
        let (fields, words) = p.params.as_ref().unwrap();
        assert_eq!(fields.len(), 3);
        assert_eq!((fields[0].word, fields[1].word, fields[2].word), (0, 4, 8));
        assert_eq!(*words, 12);
        let mut v = BTreeMap::new();
        v.insert("speed".to_string(), ParamVal::Nums(vec![2.0]));
        v.insert("count".to_string(), ParamVal::Nums(vec![3.0]));
        let w = p.layout(&v, &HashMap::new());
        assert_eq!(f32::from_bits(w[0]), 2.0);
        assert_eq!(w[8] as i32, 3);
        assert!(p.check("speed", &ParamVal::Nums(vec![1.0, 2.0])).is_err());
        assert!(p.check("nope", &ParamVal::Nums(vec![1.0])).is_err());
        let half = p.lerp(&[0; 12], &w, 0.5);
        assert_eq!(f32::from_bits(half[0]), 1.0);
        assert_eq!(half[8], 2);
    }

    #[test]
    fn only_quick_shaders_go_in_one_piece() {
        let screen = (2560, 1440);
        let mut p = Pace::default();
        assert!(!p.quick(screen), "not measured yet");
        p.learn(0.5, 2560 * 1440);
        assert!(p.quick(screen));
        // (what a small one took tells about a large one)
        let mut p = Pace::default();
        p.learn(0.5, 512 * 512);
        assert_eq!((p.quick(screen), p.quick((600, 600))), (false, true));
        // one slow frame counts for a while
        let mut p = Pace::default();
        p.learn(0.5, 2560 * 1440);
        p.learn(20.0, 2560 * 1440);
        p.learn(0.5, 2560 * 1440);
        assert!(!p.quick(screen));
        (0..30).for_each(|_| p.learn(0.5, 2560 * 1440));
        assert!(p.quick(screen));
    }

    #[test]
    fn watchdog() {
        let fresh = || Health { div: 1, ..Default::default() };
        // one slow frame now and then (first use, a resize, a busy card) is let through
        let mut h = fresh();
        for ms in [120.0, 2.0, 80.0, 3.0, 400.0, 1.0] {
            assert_eq!(h.judge(ms), Verdict::Fine, "{ms}");
        }
        // a runaway is stopped at its second frame, or its first when that one is very long
        let mut h = fresh();
        assert_eq!(h.judge(60.0), Verdict::Fine);
        assert!(matches!(h.judge(60.0), Verdict::Stop(_)));
        assert!(matches!(fresh().judge(600.0), Verdict::Stop(_)));
        // steadily slow: smaller, then off
        let mut h = fresh();
        let v: Vec<Verdict> = (0..9).map(|_| h.judge(10.0)).collect();
        assert_eq!(v[2], Verdict::Smaller(2));
        assert_eq!(v[5], Verdict::Smaller(4));
        assert!(matches!(v[8], Verdict::Stop(_)));
    }

    /// what `after_budget` counts on: naga's GLSL has `MpsInfo` as std140, its matrix as one
    #[test]
    fn info_on_opengl() {
        use naga::back::glsl;
        let p = compile("fn shade(p: vec2f) -> vec4f { return vec4f(mps_screen_uv(p), mps.radius.x, 1.0); }", "t.wgsl").unwrap();
        let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty()).validate(&p.module).unwrap();
        let options = glsl::Options { version: glsl::Version::Desktop(330), ..Default::default() };
        let stage = glsl::PipelineOptions { shader_stage: naga::ShaderStage::Fragment, entry_point: "mps_fragment".into(), multiview: None };
        let mut out = String::new();
        glsl::Writer::new(&mut out, &p.module, &info, &options, &stage, Default::default()).unwrap().write().unwrap();
        assert!(out.contains("layout(std140) uniform MpsInfo") && out.contains("mat3x2 screen;\n    vec4 radius;"), "{out}");
        // (floats from the start: 9 before, then std140's offsets)
        let end = after_budget(true, 0.5, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0], [7.0, 8.0, 9.0, 10.0]);
        let at = |byte: usize| end[byte / 4 - 9];
        assert_eq!((at(36), at(48), at(64), at(80), at(96)), (0.5, 1.0, 3.0, 5.0, 7.0));
        assert_eq!((9 + end.len()) * 4, INFO_SIZE);
        let end = after_budget(false, 0.5, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0], [7.0, 8.0, 9.0, 10.0]);
        assert_eq!((end[0], end[40 / 4 - 9], end[64 / 4 - 9], end.len()), (0.5, 1.0, 7.0, 11));
    }

    #[test]
    fn no_params_and_errors() {
        let p = compile("fn shade(p: vec2f) -> vec4f { return vec4f(p / mps.size, 0.0, 1.0); }", "t.wgsl").unwrap();
        assert!(p.params.is_none());
        let e = compile("fn shade(p: vec2f) -> vec4f {\n  return vec4f(nope);\n}", "t.wgsl").err().unwrap();
        assert!(e.contains("t.wgsl:2"), "{e}");
        let e = compile("fn other(p: vec2f) -> vec4f { return vec4f(1.0); }", "t.wgsl").err().unwrap();
        assert!(e.contains("fn shade"), "{e}");
    }

    #[test]
    fn only_what_is_read_counts() {
        let p = compile(
            "// time, pointer\n/* mps.scale /* radius */ screen */ struct Params { used: f32, idle: f32 }\nfn shade(p: vec2f) -> vec4f { return textureSample(input1, mps_sampler, p / mps.size) * params.used; }",
            "t.wgsl",
        )
        .unwrap();
        let none = Reads { pointer: false, time: false, scale: false, screen: false, radius: false, inputs: [false; INPUTS], layers: false, backdrop: false, soft: false };
        assert_eq!(p.reads, Reads { inputs: [false, true, false, false], ..none });
        let values = [("used", 2.0), ("idle", 3.0)].map(|(n, v)| (n.to_string(), ParamVal::Nums(vec![v]))).into_iter().collect();
        assert_eq!(p.layout(&values, &HashMap::new())[..2], [2f32.to_bits(), 0]);
        // (also by way of a copy)
        let p = compile("fn shade(p: vec2f) -> vec4f { let m = mps; return vec4f(m.pointer, m.time, 1.0); }", "t.wgsl").unwrap();
        assert_eq!(p.reads, Reads { pointer: true, time: true, ..none });
        assert!(compile("fn shade(p: vec2f) -> vec4f { return vec4f(mps_screen_uv(p), 0.0, 1.0); }", "t.wgsl").unwrap().reads.screen);
    }

    #[test]
    fn loops_get_a_budget() {
        // a sample inside a loop (uniformity), nested loops, a while, and an endless loop
        let p = compile(
            "fn shade(p: vec2f) -> vec4f {\n var c = vec4f(0.0);\n for (var i = 0; i < 4; i++) { c += textureSample(input0, mps_sampler, p / mps.size);\n  for (var j = 0; j < 3; j++) { c.x += 0.01; } }\n var k = 0.0; while (k < 10.0) { k += 1.0; }\n loop { c.y += 1.0; }\n return c;\n}",
            "t.wgsl",
        );
        let p = p.unwrap_or_else(|e| panic!("{e}"));
        let loops = p.module.functions.iter().map(|(_, f)| f.body.iter().filter(|s| matches!(s, naga::Statement::Loop { .. })).count()).sum::<usize>();
        assert!(loops >= 3);
    }
}
