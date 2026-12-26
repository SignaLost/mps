// Everything the interface is made of as rectangles: boxes, borders, shadows, pictures, letters (see flat.rs)

@group(0) @binding(0) var ramps: texture_2d<f32>;
@group(0) @binding(1) var smooth_: sampler;
@group(1) @binding(0) var pic: texture_2d<f32>;

// (for the versions that draw one kind of rectangle only, with nothing that cuts it off: the driver leaves the rest out)
override ONLY: i32 = -1;

const BOX = 0u;
const BORDER = 1u;
const SHADOW = 2u;
const PICTURE = 3u;
const FINE = 4u; // a picture, bicubic
const MASK = 5u;
const LINEAR = 6u;
const RADIAL = 7u;
const SWEEP = 8u;
const CRISP = 9u; // a picture whose pixels stay squares

struct In {
    @location(0) t: vec4f,
    @location(1) at: vec4f, // where, the kind, how opaque
    @location(2) rect: vec4f,
    @location(3) radii: vec4f,
    @location(4) color: vec4f,
    @location(5) map: vec4f,
    @location(6) more: vec4f,
    @location(7) clip: vec4f,
    @location(8) round_t: vec4f,
    @location(9) round_at: vec4f, // where, and its size (0: there's none)
    @location(10) round_radii: vec4f,
    @location(11) fade: vec4f,
    @location(12) size: vec4f,
}

struct Out {
    @builtin(position) pos: vec4f,
    @location(0) p: vec2f,
    @location(1) @interpolate(flat) head: vec4f, // kind, opacity, pixels a unit across and down
    @location(2) @interpolate(flat) rect: vec4f,
    @location(3) @interpolate(flat) radii: vec4f,
    @location(4) @interpolate(flat) color: vec4f,
    @location(5) @interpolate(flat) map: vec4f,
    @location(6) @interpolate(flat) more: vec4f,
    @location(7) @interpolate(flat) clip: vec4f,
    @location(8) @interpolate(flat) round_t: vec4f,
    @location(9) @interpolate(flat) round_at: vec4f,
    @location(10) @interpolate(flat) round_radii: vec4f,
    @location(11) @interpolate(flat) fade: vec4f,
}

@vertex fn vs(v: In, @builtin(vertex_index) i: u32) -> Out {
    let k = max(vec2f(length(v.t.xy), length(v.t.zw)), vec2f(1e-6));
    let corner = vec2f(f32(i & 1u), f32(i >> 1u));
    // (a pixel more, for edges that cover a part of one)
    let p = mix(v.rect.xy - 1.0 / k, v.rect.zw + 1.0 / k, corner);
    let at = v.t.xy * p.x + v.t.zw * p.y + v.at.xy;
    var o: Out;
    o.pos = vec4f(at.x / v.size.x * 2.0 - 1.0, 1.0 - at.y / v.size.y * 2.0, 0.0, 1.0);
    o.p = p;
    o.head = vec4f(v.at.z, v.at.w, k);
    o.rect = v.rect;
    o.radii = v.radii;
    o.color = v.color;
    o.map = v.map;
    o.more = v.more;
    o.clip = v.clip;
    o.round_t = v.round_t;
    o.round_at = v.round_at;
    o.round_radii = v.round_radii;
    o.fade = v.fade;
    return o;
}

/// how much of the pixel at `p` is in a box with round corners. `k`: pixels a unit
fn cover(p: vec2f, r: vec4f, radii: vec4f, k: vec2f) -> f32 {
    let lo = (p - r.xy) * k;
    let hi = (r.zw - p) * k;
    // (well inside: all of it)
    let least = min(lo, hi);
    if min(least.x, least.y) >= max(max(max(radii.x, radii.y), max(radii.z, radii.w)) * min(k.x, k.y), 0.5) {
        return 1.0;
    }
    let in_ = clamp(min(lo, vec2f(0.5)) + min(hi, vec2f(0.5)), vec2f(0.0), vec2f(1.0));
    let straight = in_.x * in_.y;
    let left = lo.x < hi.x;
    let top = lo.y < hi.y;
    let radius = select(select(radii.z, radii.w, left), select(radii.y, radii.x, left), top) * min(k.x, k.y);
    let q = radius - min(lo, hi);
    if q.x > 0.0 && q.y > 0.0 {
        return min(straight, clamp(0.5 + radius - length(q), 0.0, 1.0));
    }
    return straight;
}

// (the shadow's formula is Vello's, blurred_rounded_rect.wesl: Copyright 2026 the Vello Authors, Apache-2.0 OR MIT)
fn erf7(x: f32) -> f32 {
    let y = clamp(x * 1.1283791671, -100.0, 100.0);
    let yy = y * y;
    let z = y + (0.24295 + (0.03395 + 0.0104 * yy) * yy) * (y * yy);
    return z / sqrt(1.0 + z * z);
}

/// `at`: its middle and size as they're counted with; `how`: r1, exponent, scale, 1/deviation; `edge`: its shorter side
fn shadow(p: vec2f, at: vec4f, how: vec4f, edge: f32) -> f32 {
    let q = how.x + abs(p - at.xy) - 0.5 * at.zw;
    // (well inside, where it's all there: most of a large one)
    let deep = how.x - max(q.x, q.y);
    if deep >= how.x && how.w * min(deep, edge - deep) > 3.0 {
        return 2.0 * how.z;
    }
    let q1 = max(q, vec2f(0.0));
    let most = max(q1.x, q1.y);
    let t = select(min(q1.x, q1.y) / most, 0.0, most == 0.0);
    // (nothing to work out but at the corners)
    var far = most;
    if t > 0.0 {
        far = most * pow(1.0 + pow(t, how.y), 1.0 / how.y);
    }
    let d = far + min(max(q.x, q.y), 0.0) - how.x;
    return how.z * (erf7(how.w * (edge + d)) - erf7(how.w * d));
}

/// Mitchell and Netravali's filter
fn weights(t: f32) -> vec4f {
    let t2 = t * t;
    let t3 = t2 * t;
    return vec4f(
        1.0 / 18.0 - 0.5 * t + 5.0 / 6.0 * t2 - 7.0 / 18.0 * t3,
        16.0 / 18.0 - 2.0 * t2 + 7.0 / 6.0 * t3,
        1.0 / 18.0 + 0.5 * t + 1.5 * t2 - 7.0 / 6.0 * t3,
        -1.0 / 3.0 * t2 + 7.0 / 18.0 * t3,
    );
}

/// one of a picture's pixels, from the top left of `part` (x, y, width, height; no width: all of it), which is there over
/// and over with `again`
fn texel(i: vec2i, part: vec4f, again: bool) -> vec4f {
    if part.z <= 0.0 {
        return textureLoad(pic, clamp(i, vec2i(0), vec2i(textureDimensions(pic)) - 1), 0);
    }
    let size = max(vec2i(part.zw), vec2i(1));
    let in_ = select(clamp(i, vec2i(0), size - 1), ((i % size) + size) % size, again);
    return textureLoad(pic, vec2i(part.xy) + in_, 0);
}

/// `k`: how many pixels of the screen one of its pixels is across and down. Their edges are as soft as the screen's
/// pixels, so they're all as large as each other at any size
fn crisp(at: vec2f, k: vec2f, part: vec4f, again: bool) -> vec4f {
    let base = floor(at - 0.5);
    let f = clamp((at - 0.5 - base - 0.5) * k + 0.5, vec2f(0.0), vec2f(1.0));
    let i = vec2i(base);
    let top = mix(texel(i, part, again), texel(i + vec2i(1, 0), part, again), f.x);
    let bottom = mix(texel(i + vec2i(0, 1), part, again), texel(i + vec2i(1, 1), part, again), f.x);
    return mix(top, bottom, f.y);
}

fn fine(at: vec2f, part: vec4f, again: bool) -> vec4f {
    let base = floor(at - 0.5);
    let f = at - 0.5 - base;
    let wx = weights(f.x);
    let wy = weights(f.y);
    var sum = vec4f(0.0);
    for (var y = 0; y < 4; y++) {
        var row = vec4f(0.0);
        for (var x = 0; x < 4; x++) {
            row += wx[x] * texel(vec2i(base) + vec2i(x - 1, y - 1), part, again);
        }
        sum += wy[y] * row;
    }
    let c = clamp(sum, vec4f(0.0), vec4f(1.0));
    return vec4f(min(c.rgb, vec3f(c.a)), c.a);
}

fn tinted(c: vec4f, by: vec4f) -> vec4f {
    return vec4f(select(c.rgb, c.rgb * by.rgb, by.a > 0.0), c.a);
}

fn ramp(t: f32, row: f32) -> vec4f {
    let size = vec2f(textureDimensions(ramps));
    return textureSampleLevel(ramps, smooth_, vec2f(0.5 + clamp(t, 0.0, 1.0) * (size.x - 1.0), row + 0.5) / size, 0.0);
}

@fragment fn fs(v: Out) -> @location(0) vec4f {
    if ONLY >= 0 {
        return painted(u32(ONLY), v) * v.head.y;
    }
    let at = v.pos.xy;
    // what cuts it off
    let lo = at - v.clip.xy;
    let hi = v.clip.zw - at;
    let inside = clamp(min(lo, vec2f(0.5)) + min(hi, vec2f(0.5)), vec2f(0.0), vec2f(1.0));
    var much = inside.x * inside.y * v.head.y;
    if v.round_at.z > 0.0 {
        let q = v.round_t.xy * at.x + v.round_t.zw * at.y + v.round_at.xy;
        let rk = 1.0 / max(vec2f(length(vec2f(v.round_t.x, v.round_t.z)), length(vec2f(v.round_t.y, v.round_t.w))), vec2f(1e-6));
        much *= cover(q, vec4f(0.0, 0.0, v.round_at.zw), v.round_radii, rk);
        let from_edge = vec4f(q.y, v.round_at.z - q.x, v.round_at.w - q.y, q.x);
        let soft = select(vec4f(1.0), clamp(from_edge / max(v.fade, vec4f(1e-6)), vec4f(0.0), vec4f(1.0)), v.fade > vec4f(0.0));
        much *= soft.x * soft.y * soft.z * soft.w;
    }
    if much <= 0.0 {
        return vec4f(0.0);
    }
    return painted(u32(v.head.x + 0.5), v) * much;
}

fn painted(kind: u32, v: Out) -> vec4f {
    let k = v.head.zw;
    var c = vec4f(v.color.rgb * v.color.a, v.color.a);
    switch kind {
        case BORDER: {
            let b = v.more.x;
            let inner = cover(v.p, v.rect + vec4f(b, b, -b, -b), max(v.radii - b, vec4f(0.0)), k);
            c *= max(cover(v.p, v.rect, v.radii, k) - inner, 0.0);
        }
        case SHADOW: { c *= shadow(v.p, v.map, v.more, v.radii.x); }
        case PICTURE: {
            c = textureSampleLevel(pic, smooth_, (v.p - v.map.xy) * v.map.zw / vec2f(textureDimensions(pic)), 0.0) * cover(v.p, v.rect, v.radii, k);
        }
        // (a tint, if there's one: how opaque that is, is 2 for a picture that's there again and again)
        case FINE: { c = tinted(fine((v.p - v.map.xy) * v.map.zw, v.more, v.color.a > 1.5), v.color) * cover(v.p, v.rect, v.radii, k); }
        case CRISP: { c = tinted(crisp((v.p - v.map.xy) * v.map.zw, k / v.map.zw, v.more, v.color.a > 1.5), v.color) * cover(v.p, v.rect, v.radii, k); }
        case MASK: {
            // (round it there's a pixel of nothing)
            let in_ = all(v.p >= v.rect.xy) && all(v.p <= v.rect.zw);
            c *= select(0.0, textureSampleLevel(pic, smooth_, (v.p - v.map.xy) * v.map.zw / vec2f(textureDimensions(pic)), 0.0).a, in_);
            // (a letter's shadow isn't under the letter itself, so many of these pixels away: that may be see-through)
            let q = v.p + v.more.xy;
            if any(v.more.xy != vec2f(0.0)) && all(q >= v.rect.xy) && all(q <= v.rect.zw) {
                c *= 1.0 - textureSampleLevel(pic, smooth_, (q - v.map.xy) * v.map.zw / vec2f(textureDimensions(pic)), 0.0).a;
            }
        }
        case LINEAR: {
            let d = v.map.zw - v.map.xy;
            c = ramp(dot(v.p - v.map.xy, d) / max(dot(d, d), 1e-9), v.more.x) * cover(v.p, v.rect, v.radii, k);
        }
        case RADIAL: { c = ramp(length(v.p - v.map.xy) / max(v.map.z, 1e-6), v.more.x) * cover(v.p, v.rect, v.radii, k); }
        case SWEEP: {
            let d = v.p - v.map.xy;
            c = ramp(fract((atan2(d.y, d.x) - v.map.z) / 6.283185307), v.more.x) * cover(v.p, v.rect, v.radii, k);
        }
        default: { c *= cover(v.p, v.rect, v.radii, k); }
    }
    return c;
}
