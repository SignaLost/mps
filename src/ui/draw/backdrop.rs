//! What's under panes of glass: elements whose shader reads its backdrop, or that blur it.
//!
//! A pane shows what's drawn before it on its surface, but not the panes at its depth (those with
//! the same panes under them), nor what's drawn over those: buttons in a row on a panel show the
//! panel, not each other. Panes at one depth that come one after another share a texture, with
//! what's drawn beside them in between; a texture made after another is drawn over that one where
//! it can be, rather than from the start.
//!
//! Deciding that (`plan`) needs only `Fact`s of the items, so it's tested on its own; `backdrops`
//! draws what it decided. Each texture comes in sizes, each half the one before (`LEVELS`), from
//! which glass reads wide blurs with a few samples.

use super::blit;
use super::canvas::Canvas;
use super::replay::{Shown, Step};
use super::same::{resting, Of};
use super::paint::{det_scale, fill, mixes, scrolled, video, walk, walk_part, Gpu, Inputs, Offscreen, Part, Purpose, Textures, Under, UNSEEN};
use crate::ui::{Item, Rgba};
use std::collections::HashMap;
use std::time::Instant;
use vello_common::kurbo::{Affine, Rect};
use vello_gpu::{Resources, TextureId};

/// the items a walk of the whole list draws, as `walk` decides: not what has faded out, nor
/// what's scrolled out of sight, nor what's inside a filter (that's drawn into its content), unless
/// `within` asks for that too
pub(super) fn shown(items: &[Item], now: Instant, within: bool) -> Vec<bool> {
    let mut out = vec![false; items.len()];
    let mut views: Vec<Option<[f32; 4]>> = vec![None];
    let mut i = 0;
    while i < items.len() {
        match &items[i] {
            Item::Begin { end, rect, reach, anim: a, scroll, .. } => {
                let parent = *views.last().unwrap();
                let out_of_sight = matches!((parent, reach), (Some(v), Some(r)) if r[0] > v[2] || r[1] > v[3] || r[2] < v[0] || r[3] < v[1]);
                if out_of_sight || a.opacity.value(now) <= UNSEEN {
                    i = end + 1;
                    continue;
                }
                out[i] = true;
                let at = a.at(rect, now);
                let [sx, sy, ..] = a.scale.value(now);
                let mut view = if sx != 1.0 || sy != 1.0 || a.rotate.value(now) != 0.0 {
                    None
                } else {
                    parent.map(|v| [v[0] - at[0], v[1] - at[1], v[2] - at[0], v[3] - at[1]])
                };
                if let Some((pos, max)) = scroll {
                    let p = crate::ui::scroll_at(pos, *max, now);
                    view = Some([p[0], p[1], p[0] + at[2], p[1] + at[3]]);
                }
                views.push(view);
                if !within && matches!(items.get(i + 1), Some(Item::Shader { filter: true, .. })) {
                    i = *end;
                    continue;
                }
            }
            Item::End => {
                if views.len() > 1 {
                    views.pop();
                }
            }
            _ => out[i] = true,
        }
        i += 1;
    }
    out
}

/// whether an item puts anything into the picture by itself
fn draws(items: &[Item], i: usize, now: Instant) -> bool {
    match &items[i] {
        Item::Begin { anim: a, draw_box, gradient, border, backdrop_blur, .. } => {
            let filter = matches!(items.get(i + 1), Some(Item::Shader { filter: true, .. }));
            let boxed = *draw_box && (gradient.is_some() || a.fill.value(now)[3] > 0.0 || (*border > 0.0 && a.border_color.value(now)[3] > 0.0));
            filter || boxed || *backdrop_blur > 0.0 || a.shadow_color.value(now)[3] > 0.0
        }
        // (a filter's shader is drawn at its Begin)
        Item::Shader { filter, .. } => !filter,
        Item::End => false,
        _ => true,
    }
}

/// whether what an element holds is drawn as a whole (opacity, mixing, filters, fading edges):
/// then nothing in it can be drawn later on top of the rest
fn as_a_whole(items: &[Item], i: usize, now: Instant) -> bool {
    let Item::Begin { anim: a, blend, fade, .. } = &items[i] else { return false };
    let b = a.blur.value(now);
    a.opacity.value(now) < 0.999
        || blend.is_some()
        || a.drop_color.value(now)[3] > 0.0
        || b[0] > 0.01
        || b[1] > 0.01
        // (a box that scrolls fades at most as far as it's set to)
        || fade.iter().any(|f| *f > 0.0)
        || matches!(items.get(i + 1), Some(Item::Shader { filter: true, .. }))
}

/// whether an item is a pane: an element whose shader reads its backdrop, or that blurs it
fn is_pane(items: &[Item], i: usize) -> bool {
    matches!(&items[i], Item::Begin { backdrop_blur, .. } if *backdrop_blur > 0.0) || (matches!(items[i], Item::Begin { .. }) && matches!(items.get(i + 1), Some(Item::Shader { backdrop: Some(_), .. })))
}

/// what deciding needs to know of an item (in the list's order)
#[derive(Clone, Debug, Default)]
struct Fact {
    /// its End (an item that's no element: itself)
    end: usize,
    parent: Option<usize>,
    /// whether it's a pane (an element whose shader reads its backdrop, or that blurs it) that's shown
    pane: bool,
    /// whether it's shown and puts anything into the picture by itself
    draws: bool,
    /// whether it's shown and what it holds is drawn as a whole
    whole: bool,
    /// an element's box on the surface, and the same inside its border
    bbox: Option<Rect>,
    inner: Option<Rect>,
    /// how far it reaches on the surface (None: anywhere)
    reach: Option<Rect>,
}

/// the facts of a display list, with each element's transform and box size
fn facts(items: &[Item], shown: &[bool], ts: &[Option<(Affine, f64, f64)>], base: Affine, now: Instant) -> Vec<Fact> {
    let mut f: Vec<Fact> = Vec::with_capacity(items.len());
    let mut open: Vec<usize> = vec![];
    // (the transform of what an element holds: scrolled)
    let mut inside_t: Vec<Affine> = vec![base; items.len()];
    for (i, it) in items.iter().enumerate() {
        let parent = open.last().copied();
        let bbox = ts[i].map(|(t, w, h)| t.transform_rect_bbox(Rect::new(0.0, 0.0, w, h)));
        let held = parent.map_or(base, |p| inside_t[p]);
        let own = |p: Option<usize>| p.and_then(|p| ts[p]).map_or(base, |(t, ..)| t);
        let bounds = |t: Affine, r: [f32; 4]| t.transform_rect_bbox(Rect::new(r[0] as f64, r[1] as f64, (r[0] + r[2]) as f64, (r[1] + r[3]) as f64)).inflate(2.0, 2.0);
        let mut fact = Fact { end: i, parent, draws: shown[i] && draws(items, i, now), bbox, ..Fact::default() };
        match it {
            Item::Begin { end, reach, border, scroll, .. } => {
                if let Some((t, ..)) = ts[i] {
                    inside_t[i] = scrolled(t, scroll, now);
                }
                let k = ts[i].map_or(1.0, |(t, ..)| det_scale(&t));
                fact.end = *end;
                fact.inner = bbox.map(|r| r.inset(-(*border as f64) * k));
                fact.reach = reach.map(|r| held.transform_rect_bbox(Rect::new(r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64)).inflate(1.0, 1.0));
                fact.pane = shown[i] && is_pane(items, i);
                fact.whole = shown[i] && as_a_whole(items, i, now);
                open.push(i);
            }
            Item::End => {
                open.pop();
                fact.reach = Some(Rect::ZERO);
            }
            Item::Text { x, y, laid, outline, echo, .. } => {
                let o = outline.as_ref().map_or(0.0, |o| o.0) + echo.map_or(0.0, |e| e.x.abs().max(e.y.abs())) + 2.0;
                fact.reach = Some(bounds(own(parent), [x - o, y - o, laid.width + 2.0 * o, laid.height + 2.0 * o]));
            }
            Item::Image { content, .. } | Item::Shape { content, .. } | Item::Input { content, .. } | Item::Shader { content, .. } => fact.reach = Some(bounds(own(parent), *content)),
            // (an icon's drawing, subtitles: as far as what holds them)
            _ => fact.reach = parent.and_then(|p| f[p].bbox).map(|r| r.inflate(4.0, 4.0)),
        }
        f.push(fact);
    }
    f
}

/// where a texture's drawing starts
#[derive(Clone, Copy, Debug, PartialEq)]
enum Over {
    /// from the start: what's under the surface, then the list
    Fresh,
    /// the texture of plan k as it is: nothing to draw
    Same(usize),
    /// over plan k's texture, from where that one ended
    On(usize),
}

/// one texture: the panes that read it (their Begins), what of the list is in it (everything
/// before `to` but the ranges in `skip`, sorted), and what it's drawn over
#[derive(Clone, Debug, PartialEq)]
struct Plan {
    panes: Vec<usize>,
    to: usize,
    skip: Vec<(usize, usize)>,
    over: Over,
}

/// whether `i` is inside one of `ranges` (sorted, not overlapping)
fn inside(ranges: &[(usize, usize)], i: usize) -> bool {
    let n = ranges.partition_point(|r| r.0 <= i);
    n > 0 && ranges[n - 1].1 >= i
}

/// whether two boxes overlap (an unknown one overlaps everything)
fn overlap(a: Option<Rect>, b: Option<Rect>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            let r = a.intersect(b);
            r.width() > 0.5 && r.height() > 0.5
        }
        _ => true,
    }
}

/// decides the textures of a list's panes (see the top of this file)
fn plan(f: &[Fact]) -> Vec<Plan> {
    let panes: Vec<usize> = (0..f.len()).filter(|&b| f[b].pane).collect();
    let same = |a: Option<Rect>, b: Option<Rect>| match (a, b) {
        (Some(a), Some(b)) => (a.x0 - b.x0).abs() <= 1.0 && (a.y0 - b.y0).abs() <= 1.0 && (a.x1 - b.x1).abs() <= 1.0 && (a.y1 - b.y1).abs() <= 1.0,
        _ => false,
    };
    // what a pane is part of: it and the elements round it that it fills, inside their border
    // (a button whose background it is, with the button's label)
    let owner: Vec<usize> = panes
        .iter()
        .map(|&b| {
            let mut o = b;
            while let Some(p) = f[o].parent.filter(|&p| same(f[p].bbox, f[o].bbox) || same(f[p].inner, f[o].bbox)) {
                o = p;
            }
            o
        })
        .collect();
    let hits = |a: Option<Rect>, n: usize| overlap(a, f[panes[n]].bbox);
    // the panes under each: those it lies on (inside their element, or over their box)
    let under_of: Vec<Vec<usize>> = (0..panes.len())
        .map(|n| (0..n).filter(|&m| (owner[m] <= panes[n] && panes[n] <= f[owner[m]].end) || hits(f[panes[m]].bbox, n)).collect())
        .collect();

    // the groups: panes at one depth, one after another
    let pane_at: HashMap<usize, usize> = panes.iter().enumerate().map(|(n, &b)| (b, n)).collect();
    let mut groups: Vec<Vec<usize>> = vec![];
    for n in 0..panes.len() {
        // (the last at this depth: those since lie on it, or it ends there)
        let at = groups.iter().rposition(|g| under_of[g[0]] == under_of[n]);
        let joins = at.is_some_and(|k| {
            let g = &groups[k];
            // nothing between that lies on one of them and under this one; and other panes only
            // on them (left out of the texture: what it shows must be ready before)
            let on = |i: usize, reach: Option<Rect>| g.iter().any(|&m| panes[m] < i && hits(reach, m));
            let mut i = panes[g[0]];
            while i < panes[n] {
                if let Some(&m) = pane_at.get(&i) {
                    if !g.contains(&m) && (!on(i, f[i].reach) || hits(f[i].reach, n)) {
                        return false;
                    }
                    i = f[i].end + 1;
                    continue;
                }
                // (what holds this one counts by its own box)
                let reach = if panes[n] <= f[i].end { f[i].bbox } else { f[i].reach };
                if f[i].draws && hits(reach, n) && on(i, reach) {
                    return false;
                }
                i += 1;
            }
            true
        });
        match at {
            Some(k) if joins => groups[k].push(n),
            _ => groups.push(vec![n]),
        }
    }

    let mut plans: Vec<Plan> = vec![];
    for g in &groups {
        let last = panes[*g.last().unwrap()];
        // the panes at this depth up to the last of these: each left out, and what's drawn after it
        // over it, unless that's under one of these
        let depth: Vec<usize> = (0..panes.len()).filter(|&m| panes[m] <= last && under_of[m] == under_of[g[0]]).collect();
        let mut skip: Vec<(usize, usize)> = vec![];
        let mut i = depth.first().map_or(last, |&m| panes[m]);
        while i < last {
            let end = f[i].end;
            if pane_at.get(&i).is_some_and(|m| depth.contains(m)) {
                skip.push((i, end));
                i = end + 1;
                continue;
            }
            let reach = f[i].reach;
            let on = depth.iter().any(|&m| panes[m] < i && hits(reach, m));
            let holds = g.iter().any(|&m| i < panes[m] && panes[m] <= end);
            if !on || holds || !f[i].draws && end == i {
                i += 1;
                continue;
            }
            if !g.iter().any(|&m| panes[m] > end && hits(reach, m)) {
                skip.push((i, end));
                i = end + 1;
            } else if end > i && !f[i].draws {
                // (what it holds may lie on one and not under the other)
                i += 1;
            } else {
                i = end + 1;
            }
        }
        // a texture made before: the same, or what these see drawn over it
        let left_out = |i: usize| inside(&skip, i);
        let mut over = Over::Fresh;
        for (k, d) in plans.iter().enumerate().rev() {
            if matches!(d.over, Over::Same(_)) || d.to > last || !(0..d.to).all(|i| !f[i].draws || inside(&d.skip, i) == left_out(i)) {
                continue;
            }
            if !(d.to..last).any(|i| f[i].draws && !left_out(i)) {
                over = Over::Same(k);
                break;
            }
            // (what's drawn on top must not belong to anything drawn as a whole round it)
            if !(0..d.to).any(|j| f[j].whole && f[j].end >= d.to && !left_out(j)) {
                over = Over::On(k);
                break;
            }
        }
        plans.push(Plan { panes: g.iter().map(|&n| panes[n]).collect(), to: last, skip, over });
    }
    plans
}

/// draws the textures under a list's panes, and gives each pane its own (`inputs.backdrop` for a
/// shader, `inputs.blur` for a blurred box)
#[allow(clippy::too_many_arguments)]
pub(super) fn backdrops(
    res: &mut Resources,
    textures: &mut Textures,
    gpu: &mut Gpu,
    inputs: &mut Inputs,
    items: &[Item],
    shown: &[bool],
    ts: &[Option<(Affine, f64, f64)>],
    background: Option<Rgba>,
    under: Option<&Under>,
    upper: bool,
    size: (u16, u16),
    base: Affine,
    display_scale: f64,
    pointer: Option<(f64, f64)>,
    now: Instant,
) {
    if !(0..items.len()).any(|i| shown[i] && is_pane(items, i)) {
        return;
    }
    let f = facts(items, shown, ts, base, now);
    let plans = plan(&f);
    let needs = needs(&plans, items, &f, ts);
    let (sw, sh) = size;
    // (what mixes with the picture under it needs that in its own scene)
    let mixed = mixes(items) || under.is_some_and(|u| mixes(u.below));
    // (each plan's texture, if it has one of its own; numbered as they're made)
    let mut made: Vec<Option<BackdropTex>> = Vec::with_capacity(plans.len());
    // (which of a texture's softened ones each is: how soft, the panes that want it, and the part they show)
    let mut soft: Vec<(usize, f64, Vec<crate::ui::Id>, Rect)> = vec![];
    // (whether nothing in each moves, and whether it's still as it was a picture ago)
    let (mut rest, mut old) = (vec![false; plans.len()], vec![false; plans.len()]);
    let mut count = 0;
    for (k, p) in plans.iter().enumerate() {
        let (tw, th) = if needs[k].half { (sw.div_ceil(2), sh.div_ceil(2)) } else { (sw, sh) };
        let shrink = Affine::scale_non_uniform(tw as f64 / sw as f64, th as f64 / sh as f64);
        let tex = match p.over {
            Over::Same(_) => None,
            over => {
                let whole = Rect::new(0.0, 0.0, tw as f64, th as f64);
                let part = blit::region(needs[k].area.map_or(whole, |a| shrink.transform_rect_bbox(a)), (tw as u32, th as u32));
                let t = textures.backdrop(upper, count, tw as u32, th as u32, gpu.format);
                let of = Of::Backdrop(upper, count);
                count += 1;
                let skip = needs[k].area.map_or_else(|| p.skip.clone(), |a| beside(&f, p, a));
                // (a pane that shows in this one is as new as what's behind that)
                let ground = under.and_then(|u| u.background).or(background);
                let how = format!("{:?}", (t.id, p, &skip, part, needs[k], base, ground, under.map(|u| u.at), textures.corners));
                rest[k] = !mixed && rest[..k].iter().all(|r| *r) && resting(items, 0, p.to, &skip, now) && !under.is_some_and(|u| textures.anything(u.below, now));
                old[k] = rest[k] && old[..k].iter().all(|o| *o) && textures.is_same(of, &how, upper, 0, p.to, &skip, now);
                if !old[k] {
                    let start = textures.mark();
                    textures.grow = shrink.inverse();
                    let base = shrink * base;
                    let to = (tw as u32, th as u32);
                    let mut sc = Canvas::new(to, mixed);
                    let mut inside_scene = false;
                    let draw_from = match over {
                        Over::On(from) => {
                            // what the one before has, then what these see besides
                            let d = made[from].as_ref().expect("a texture of its own");
                            let shown = Some(Shown::Texture(d.target.clone(), to, whole));
                            textures.step(gpu, res, None, Step::Blit { target: t.target.clone(), size: to, clear: Some([0.0; 4]), shown, part });
                            plans[from].to
                        }
                        _ => {
                            // everything: what's under the surface (under the layers below the video, what mpv would have
                            // drawn in its bars), then this surface's list
                            let frame = under.and_then(|u| u.video);
                            let at = under.map_or(shrink, |u| shrink * u.at);
                            let below = under.map_or(&[][..], |u| u.below);
                            if mixed {
                                inside_scene = true;
                                fill(&mut sc, textures, ground.unwrap_or([0.0; 4]));
                                walk(&mut sc, res, textures, inputs, below, 0, below.len(), base, None, true, false, display_scale, pointer, now);
                                if let Some(v) = frame {
                                    video(&mut sc, v.tex, Rect::new(0.0, 0.0, v.size.0 as f64, v.size.1 as f64), v.size, at);
                                }
                            } else {
                                let layers = textures.anything(below, now);
                                let blit = |clear, shown| Step::Blit { target: t.target.clone(), size: to, clear, shown, part };
                                textures.step(gpu, res, frame, blit(Some(ground.unwrap_or([0.0; 4])), (!layers).then_some(Shown::Video(at))));
                                if layers {
                                    walk(&mut sc, res, textures, inputs, below, 0, below.len(), base, None, true, false, display_scale, pointer, now);
                                    let canvas = Box::new(std::mem::replace(&mut sc, Canvas::new(to, mixed)));
                                    textures.step(gpu, res, None, Step::Canvas { canvas, target: t.target.clone(), over: true });
                                    textures.step(gpu, res, frame, blit(None, Some(Shown::Video(at))));
                                }
                            }
                            0
                        }
                    };
                    if inside_scene || (draw_from..p.to).any(|i| f[i].draws && !inside(&skip, i)) {
                        walk_part(&mut sc, res, textures, inputs, items, 0, p.to, Part { skip: &skip, draw_from }, base, None, false, upper, display_scale, pointer, now);
                        textures.step(gpu, res, None, Step::Canvas { canvas: Box::new(sc), target: t.target.clone(), over: !inside_scene });
                    }
                    textures.grow = Affine::IDENTITY;
                    if needs[k].sizes {
                        textures.step(gpu, res, None, Step::Halve(t.clone(), part));
                    }
                    if rest[k] {
                        textures.seal(of, how, start);
                    }
                }
                Some(t)
            }
        };
        made.push(tex);
        let own = if let Over::Same(j) = p.over { j } else { k };
        (rest[k], old[k]) = (rest[own], old[own]);
        let d = made[own].as_ref().expect("a texture of its own");
        for &b in &p.panes {
            if let Some(Item::Shader { backdrop: Some(s), elem, .. }) = items.get(b + 1) {
                inputs.backdrop.insert(*elem, (d.view.clone(), d.id));
                if !old[k] {
                    inputs.changed.insert(*elem);
                }
                let sigma = s.soft as f64 * ts[b].map_or(1.0, |(t, ..)| det_scale(&t)) * det_scale(&shrink);
                if let (true, Some(at)) = (sigma > 0.0, f[b].bbox) {
                    let at = shrink.transform_rect_bbox(at);
                    match soft.iter_mut().find(|x| x.0 == own && (x.1 - sigma).abs() < 0.01) {
                        Some(x) => {
                            x.2.push(*elem);
                            x.3 = x.3.union(at);
                        }
                        None => soft.push((own, sigma, vec![*elem], at)),
                    }
                }
            }
            if matches!(&items[b], Item::Begin { backdrop_blur, .. } if *backdrop_blur > 0.0) {
                inputs.blur.insert((upper, b), (d.tex_id, shrink.inverse()));
            }
        }
    }
    for (n, (own, sigma, elems, at)) in soft.into_iter().enumerate() {
        let t = made[own].clone().expect("a texture of its own");
        let to = (t.tex.width(), t.tex.height());
        let (draw, read) = textures.soft((upper, n), &t, sigma, blit::region(at, to), gpu.format);
        let (of, how) = (Of::Soft(upper, n), format!("{:?}", (t.id, read.1, sigma, at)));
        if !(old[own] && textures.is_same(of, &how, upper, 0, 0, &[], now)) {
            let start = textures.mark();
            textures.step(gpu, res, None, Step::Soften(draw));
            if rest[own] {
                textures.seal(of, how, start);
            }
            inputs.changed.extend(elems.iter().copied());
        }
        inputs.soft.extend(elems.into_iter().map(|e| (e, read.clone())));
    }
}

/// what the panes of a texture, and those of the textures drawn over it, read of it
#[derive(Clone, Copy, Debug, PartialEq)]
struct Need {
    /// where, on the surface (None: anywhere)
    area: Option<Rect>,
    /// nothing in it as sharp as it is: half the size will do
    half: bool,
    /// the smaller sizes too
    sizes: bool,
}

impl Need {
    fn and(self, o: Need) -> Need {
        Need { area: self.area.zip(o.area).map(|(a, b)| a.union(b)), half: self.half && o.half, sizes: self.sizes || o.sizes }
    }
}

fn needs(plans: &[Plan], items: &[Item], f: &[Fact], ts: &[Option<(Affine, f64, f64)>]) -> Vec<Need> {
    let of = |b: usize| {
        let k = ts[b].map_or(1.0, |(t, ..)| det_scale(&t));
        let shader = match items.get(b + 1) {
            Some(Item::Shader { backdrop, .. }) => *backdrop,
            _ => None,
        };
        // (a pixel of the smaller sizes is made of what's round it: they're right as far as twice the reach)
        let shader = shader.map(|s| Need { area: f[b].bbox.filter(|_| s.reach.is_finite()).map(|r| r.inflate(s.reach as f64 * k * 2.0 + 32.0, s.reach as f64 * k * 2.0 + 32.0)), half: !s.sharp, sizes: true });
        let blur = match &items[b] {
            Item::Begin { backdrop_blur, .. } if *backdrop_blur > 0.0 => {
                // (as `walk` draws it: three deviations round its box)
                let sigma = *backdrop_blur as f64 * k / 2.0;
                Some(Need { area: f[b].bbox.map(|r| r.inflate(sigma * 3.0 + 4.0, sigma * 3.0 + 4.0)), half: sigma >= 8.0, sizes: false })
            }
            _ => None,
        };
        shader.into_iter().chain(blur).reduce(Need::and).expect("a pane")
    };
    let mut out: Vec<Need> = plans.iter().map(|p| p.panes.iter().map(|&b| of(b)).reduce(Need::and).expect("a texture has panes")).collect();
    // (what's drawn over another, or is the same, needs it there; and they're all of one size)
    for k in (0..plans.len()).rev() {
        if let Over::Same(j) | Over::On(j) = plans[k].over {
            out[j] = out[j].and(Need { sizes: out[k].sizes && matches!(plans[k].over, Over::Same(_)), ..out[k] });
        }
    }
    for k in 0..plans.len() {
        if let Over::Same(j) | Over::On(j) = plans[k].over {
            out[k].half = out[j].half;
        }
    }
    out
}

/// what a texture leaves out: what its plan says, and what has nothing in `area`
fn beside(f: &[Fact], p: &Plan, area: Rect) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut i = 0;
    while i < p.to {
        let planned = p.skip.binary_search_by_key(&i, |r| r.0).is_ok();
        let away = f[i].end < p.to && (f[i].end > i || f[i].draws) && !overlap(f[i].reach, Some(area));
        if planned || away {
            out.push((i, f[i].end));
            i = f[i].end;
        }
        i += 1;
    }
    out
}

// ---------------------------------------------------------------- the textures, in sizes

/// how many sizes a backdrop has, each half the one before (glass reads the larger blurs from the
/// smaller ones)
const LEVELS: u32 = 6;

/// a backdrop's texture: `view` has every size (for shaders), `target` and `tex_id` (Vello's) the
/// largest
#[derive(Clone)]
pub(super) struct BackdropTex {
    pub(super) tex: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    target: wgpu::TextureView,
    id: u64,
    tex_id: TextureId,
}

/// what makes each size of a backdrop from the one before
pub(super) struct Mipper {
    format: wgpu::TextureFormat,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

/// what's halved, and what for
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Halve {
    Backdrop,
    Picture,
    Sharp,
}

// (each pixel from the 4x4 around its place in the size before: the middle four counting twice,
// as in the "dual filter" downsample, so larger blurs read from it come out smooth)
const HALVE: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;
// (a picture fills each size to its edges, whatever its own; a backdrop goes by the pixel)
override whole: bool = false;
// (shown small rather than blurred with: each pixel is the four it stands for)
override sharp: bool = false;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
}
@fragment fn fs(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let texel = 1.0 / vec2f(textureDimensions(src));
    let half = max(floor(vec2f(textureDimensions(src)) * 0.5), vec2f(1.0));
    let uv = select(at.xy * 2.0 * texel, at.xy / half, whole);
    var c = textureSampleLevel(src, smp, uv, 0.0);
    if sharp { return c; }
    c *= 4.0;
    c += textureSampleLevel(src, smp, uv + vec2f(-1.0, -1.0) * texel, 0.0);
    c += textureSampleLevel(src, smp, uv + vec2f(1.0, -1.0) * texel, 0.0);
    c += textureSampleLevel(src, smp, uv + vec2f(-1.0, 1.0) * texel, 0.0);
    c += textureSampleLevel(src, smp, uv + vec2f(1.0, 1.0) * texel, 0.0);
    return c / 8.0;
}
"#;

impl Textures {
    /// whether any of a list is drawn now
    pub fn anything(&self, items: &[Item], now: Instant) -> bool {
        shown(items, now, false).iter().enumerate().any(|(i, seen)| {
            *seen && match &items[i] {
                Item::Subtitles(n) => self.has_subtitles(*n),
                _ => draws(items, i, now),
            }
        })
    }

    /// the `k`th backdrop texture of a list (kept while it's used, at its size)
    fn backdrop(&mut self, upper: bool, k: usize, w: u32, h: u32, format: wgpu::TextureFormat) -> BackdropTex {
        let frame = self.frame;
        let purpose = Purpose::Under(upper, k);
        if let Some(o) = self.offscreen.get_mut(&purpose) {
            if o.size == (w, h) && o.levels.is_some() {
                o.used = frame;
                let (tex, target) = o.levels.clone().unwrap();
                return BackdropTex { tex, view: o.view.clone(), target, id: o.id, tex_id: o.tex_id };
            }
        }
        if let Some(old) = self.offscreen.remove(&purpose) {
            self.bindings.remove(old.tex_id);
        }
        let levels = LEVELS.min(32 - w.max(h).max(1).leading_zeros());
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mps backdrop"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let target = tex.create_view(&wgpu::TextureViewDescriptor { base_mip_level: 0, mip_level_count: Some(1), ..Default::default() });
        self.next_offscreen += 1;
        let id = (1u64 << 62) | self.next_offscreen;
        let tex_id = TextureId(self.next);
        self.next += 1;
        // (Vello reads the largest size: blurring it, or drawing it under the next)
        self.bindings.insert(tex_id, target.clone());
        self.offscreen.insert(purpose, Offscreen { view: view.clone(), id, tex_id, size: (w, h), used: frame, levels: Some((tex.clone(), target.clone())) });
        BackdropTex { tex, view, target, id, tex_id }
    }

    /// makes a backdrop's smaller sizes from its largest, where `part` of that is
    pub(super) fn mipmaps(&mut self, t: &BackdropTex, part: blit::Region) {
        self.halve(&t.tex, part, Halve::Backdrop);
    }

    /// (see HALVE for what `how` does)
    pub(super) fn halve(&mut self, tex: &wgpu::Texture, part: blit::Region, how: Halve) {
        let levels = tex.mip_level_count();
        if levels < 2 {
            return;
        }
        let format = tex.format();
        let mipper = &mut self.mippers[how as usize];
        if mipper.as_ref().is_none_or(|m| m.format != format) {
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("mps halve"), source: wgpu::ShaderSource::Wgsl(HALVE.into()) });
            let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty, count: None };
            let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("mps halve"),
                entries: &[
                    entry(0, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
                    entry(1, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                ],
            });
            let pl = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("mps halve"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
            let pipeline = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("mps halve"),
                layout: Some(&pl),
                vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: wgpu::PipelineCompilationOptions { constants: &[("whole", (how != Halve::Backdrop) as u8 as f64), ("sharp", (how == Halve::Sharp) as u8 as f64)], ..Default::default() }, targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })] }),
                multiview_mask: None,
                cache: None,
            });
            let sampler = self.device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("mps halve"),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            });
            *mipper = Some(Mipper { format, pipeline, layout, sampler });
        }
        let m = mipper.as_ref().unwrap();
        let mut sends = self.sends.borrow_mut();
        let enc = sends.encoder();
        let level = |l: u32| tex.create_view(&wgpu::TextureViewDescriptor { base_mip_level: l, mip_level_count: Some(1), ..Default::default() });
        for l in 1..levels {
            let (src, dst) = (level(l - 1), level(l));
            let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("mps halve"),
                layout: &m.layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&src) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&m.sampler) }],
            });
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mps halve"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &dst, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store } })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            // (as many pixels as that part touches)
            let (w, h) = ((tex.width() >> l).max(1), (tex.height() >> l).max(1));
            let (x, y) = ((part[0] >> l).min(w), (part[1] >> l).min(h));
            let (x1, y1) = ((part[0] + part[2]).div_ceil(1 << l).min(w), (part[1] + part[3]).div_ceil(1 << l).min(h));
            pass.set_scissor_rect(x, y, x1.saturating_sub(x), y1.saturating_sub(y));
            pass.set_pipeline(&m.pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
        }
        sends.mark("halve");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a list's facts, built as a tree
    #[derive(Default)]
    struct List {
        f: Vec<Fact>,
        open: Vec<usize>,
    }

    fn r(x0: f64, y0: f64, x1: f64, y1: f64) -> Rect {
        Rect::new(x0, y0, x1, y1)
    }

    impl List {
        fn push(&mut self, fact: Fact) -> usize {
            let i = self.f.len();
            self.f.push(Fact { parent: self.open.last().copied(), end: i, ..fact });
            i
        }
        /// an element with a box (`draws`: a fill or border of its own)
        fn open(&mut self, b: Rect, draws: bool) -> usize {
            let i = self.push(Fact { draws, bbox: Some(b), inner: Some(b), reach: Some(b), ..Fact::default() });
            self.open.push(i);
            i
        }
        fn close(&mut self) {
            let o = self.open.pop().unwrap();
            let i = self.push(Fact { reach: Some(Rect::ZERO), ..Fact::default() });
            self.f[o].end = i;
        }
        /// something drawn: text, a picture
        fn leaf(&mut self, b: Rect) -> usize {
            self.push(Fact { draws: true, reach: Some(b), ..Fact::default() })
        }
        /// glass filling a box: the shader's element and the shader
        fn pane(&mut self, b: Rect) -> usize {
            let i = self.open(b, false);
            self.f[i].pane = true;
            self.leaf(b);
            self.close();
            i
        }
        /// a panel: an element with glass as its background (the panel's element and its pane)
        fn panel(&mut self, b: Rect) -> usize {
            self.open(b, false);
            self.pane(b)
        }
        /// a button: a border, glass inside it, and a label over the glass
        fn button(&mut self, b: Rect) -> usize {
            let o = self.open(b, true);
            self.f[o].inner = Some(b.inset(-1.0));
            let p = self.pane(b.inset(-1.0));
            self.leaf(b.inset(-4.0));
            self.close();
            p
        }
        /// the range of an element, and what's in it
        fn range(&self, i: usize) -> (usize, usize) {
            (i, self.f[i].end)
        }
        fn whole_button(&self, pane: usize) -> (usize, usize) {
            self.range(self.f[pane].parent.unwrap())
        }
    }

    fn skipped(p: &Plan, i: usize) -> bool {
        inside(&p.skip, i)
    }

    #[test]
    fn buttons_in_a_row_on_a_panel() {
        let mut l = List::default();
        let panel = l.panel(r(0.0, 0.0, 400.0, 100.0));
        let title = l.leaf(r(10.0, 10.0, 100.0, 30.0));
        let a = l.button(r(10.0, 50.0, 60.0, 80.0));
        let b = l.button(r(68.0, 50.0, 118.0, 80.0));
        let c = l.button(r(126.0, 50.0, 176.0, 80.0));
        l.close();
        let plans = plan(&l.f);
        assert_eq!(plans.len(), 2, "{plans:?}");
        assert_eq!(plans[0].panes, vec![panel]);
        // the three share one texture, with the panel in it and each other left out
        let p = &plans[1];
        assert_eq!(p.panes, vec![a, b, c]);
        assert_eq!(p.to, c);
        assert!(!skipped(p, panel) && !skipped(p, title));
        for pane in [a, b] {
            assert!(skipped(p, pane) && skipped(p, l.f[pane].end), "the glass");
            assert!(skipped(p, l.f[pane].end + 1), "the label on it");
            // (the button's border is under its own glass, and beside the others)
            assert!(!skipped(p, l.whole_button(pane).0));
        }
        assert_eq!(p.over, Over::On(0));
    }

    #[test]
    fn a_pane_on_a_pane() {
        let mut l = List::default();
        let panel = l.panel(r(0.0, 0.0, 400.0, 300.0));
        l.close();
        let card = l.panel(r(50.0, 50.0, 150.0, 150.0));
        l.close();
        let plans = plan(&l.f);
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[1].panes, vec![card]);
        // the card shows the panel under it: drawn over the panel's texture
        assert!(plans[1].skip.is_empty() && !skipped(&plans[1], panel));
        assert_eq!(plans[1].over, Over::On(0));
    }

    #[test]
    fn overlapping_siblings() {
        let mut l = List::default();
        let a = l.pane(r(0.0, 0.0, 100.0, 100.0));
        let b = l.pane(r(80.0, 0.0, 180.0, 100.0));
        let plans = plan(&l.f);
        assert_eq!(plans.len(), 2, "one lies on the other: not the same depth");
        assert_eq!((plans[0].panes.clone(), plans[1].panes.clone()), (vec![a], vec![b]));
        assert!(!skipped(&plans[1], a), "the second shows the first under it");
    }

    #[test]
    fn drawn_between_and_under_the_second() {
        let mut l = List::default();
        l.panel(r(0.0, 0.0, 400.0, 100.0));
        let a = l.button(r(10.0, 50.0, 60.0, 80.0));
        let on_a = l.leaf(r(20.0, 55.0, 50.0, 75.0));
        let under_b = l.leaf(r(100.0, 40.0, 200.0, 90.0));
        let beside = l.leaf(r(300.0, 10.0, 390.0, 30.0));
        let b = l.button(r(120.0, 50.0, 170.0, 80.0));
        l.close();
        let plans = plan(&l.f);
        let p = plans.iter().find(|p| p.panes.contains(&b)).unwrap();
        assert_eq!(p.panes, vec![a, b]);
        assert!(skipped(p, on_a), "what lies on the first is left out with it");
        assert!(!skipped(p, under_b), "what lies under the second stays");
        assert!(!skipped(p, beside));
    }

    #[test]
    fn a_group_splits() {
        let mut l = List::default();
        l.panel(r(0.0, 0.0, 400.0, 100.0));
        let a = l.button(r(10.0, 50.0, 60.0, 80.0));
        // (on the first and under the second: the two can't share)
        let both = l.leaf(r(40.0, 45.0, 140.0, 85.0));
        let b = l.button(r(120.0, 50.0, 170.0, 80.0));
        l.close();
        let plans = plan(&l.f);
        let pa = plans.iter().find(|p| p.panes.contains(&a)).unwrap();
        let pb = plans.iter().find(|p| p.panes.contains(&b)).unwrap();
        assert_eq!((pa.panes.clone(), pb.panes.clone()), (vec![a], vec![b]));
        assert!(pa.to < both, "the first doesn't see it");
        assert!(!skipped(pb, both), "the second does");
        assert!(skipped(pb, a), "and not the first, at its depth");
    }

    #[test]
    fn an_enclosing_element_with_opacity() {
        let build = |whole: bool| {
            let mut l = List::default();
            let w = l.open(r(0.0, 0.0, 400.0, 300.0), false);
            l.f[w].whole = whole;
            l.pane(r(0.0, 0.0, 100.0, 100.0));
            l.leaf(r(200.0, 0.0, 300.0, 100.0));
            let q = l.pane(r(50.0, 50.0, 150.0, 150.0));
            l.close();
            (plan(&l.f), q)
        };
        let (plans, q) = build(false);
        assert_eq!(plans[1].panes, vec![q]);
        assert_eq!(plans[1].over, Over::On(0), "goes on from the first texture");
        // drawn as a whole (opacity): what's in it can't be drawn later over the rest of it
        let (plans, _) = build(true);
        assert_eq!(plans[1].over, Over::Fresh);
    }

    #[test]
    fn stacked_panes_go_on_from_each_other() {
        // each lies on the one before: each texture is the one before with that one's glass
        let mut l = List::default();
        let a = l.pane(r(0.0, 0.0, 100.0, 100.0));
        let b = l.pane(r(10.0, 10.0, 90.0, 90.0));
        let c = l.pane(r(20.0, 20.0, 80.0, 80.0));
        let plans = plan(&l.f);
        assert_eq!(plans.iter().map(|p| p.panes.clone()).collect::<Vec<_>>(), vec![vec![a], vec![b], vec![c]]);
        assert_eq!(plans[2].over, Over::On(1));
    }

    #[test]
    fn a_pane_on_one_of_a_row() {
        // (a tip of glass over the first button, drawn before the second)
        let mut l = List::default();
        let panel = l.panel(r(0.0, 0.0, 400.0, 100.0));
        let a = l.button(r(10.0, 50.0, 60.0, 80.0));
        let tip = l.pane(r(20.0, 30.0, 50.0, 60.0));
        let c = l.button(r(120.0, 50.0, 170.0, 80.0));
        l.close();
        let plans = plan(&l.f);
        let row = plans.iter().position(|p| p.panes == vec![a, c]).expect("the row shares");
        let t = plans.iter().position(|p| p.panes == vec![tip]).unwrap();
        assert!(skipped(&plans[row], tip), "the row doesn't show the tip");
        assert!(!skipped(&plans[t], a), "the tip shows the button under it");
        // (not over the row's: that one ends after the tip, and leaves the button out)
        assert_eq!(plans[t].over, Over::On(plans.iter().position(|p| p.panes == vec![panel]).unwrap()));
    }

    #[test]
    fn what_textures_need() {
        let need = |area: Option<Rect>, half, sizes| Need { area, half, sizes };
        let small = need(Some(r(0.0, 0.0, 10.0, 10.0)), true, false);
        // (one that may read anywhere needs it all, and one that needs it sharp gets it so)
        assert_eq!(small.and(need(None, true, true)), need(None, true, true));
        assert_eq!(small.and(need(Some(r(20.0, 5.0, 30.0, 40.0)), false, false)), need(Some(r(0.0, 0.0, 30.0, 40.0)), false, false));
    }

    #[test]
    fn what_is_away_from_the_panes_is_left_out() {
        let mut l = List::default();
        let far = l.leaf(r(500.0, 500.0, 600.0, 600.0));
        let near = l.leaf(r(40.0, 40.0, 60.0, 60.0));
        // (a box far away, and all in it; and one that holds the pane, whatever its own box is)
        let away = l.open(r(700.0, 0.0, 800.0, 100.0), true);
        l.leaf(r(710.0, 10.0, 720.0, 20.0));
        l.close();
        let holds = l.open(r(900.0, 900.0, 910.0, 910.0), false);
        let pane = l.pane(r(50.0, 50.0, 100.0, 100.0));
        l.close();
        let plans = plan(&l.f);
        assert_eq!(plans[0].panes, vec![pane]);
        let skip = beside(&l.f, &plans[0], r(0.0, 0.0, 200.0, 200.0));
        assert_eq!(skip, vec![(far, far), (away, l.f[away].end)]);
        assert!(!inside(&skip, near) && !inside(&skip, holds));
    }

    #[test]
    fn ranges() {
        let r = [(2, 4), (7, 7), (9, 12)];
        assert!(!inside(&r, 1) && inside(&r, 2) && inside(&r, 4) && !inside(&r, 5) && inside(&r, 7) && !inside(&r, 8) && inside(&r, 12) && !inside(&r, 13));
    }
}
