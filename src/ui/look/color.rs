//! Colours: written as plugins give them, by name from the theme, and the theme's scopes over the tree.

use crate::ui::look::anim::{Amount, Anim, Motion};
use crate::ui::{Id, Kind, Rgba, Scope, Theme, Ui};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

/// a colour as a plugin gave it: fixed, or a theme colour (so theme changes reach it)
#[derive(Clone, Debug, PartialEq)]
pub enum ColorSpec {
    Fixed(Rgba),
    Theme(String, f32),
}

pub fn parse_hex(s: &str) -> Option<Rgba> {
    let h = s.strip_prefix('#').filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let d = |i: usize, n: usize| u8::from_str_radix(&h[i..i + n], 16).ok().map(|v| if n == 1 { v * 17 } else { v } as f32 / 255.0);
    Some(match h.len() {
        3 => [d(0, 1)?, d(1, 1)?, d(2, 1)?, 1.0],
        4 => [d(0, 1)?, d(1, 1)?, d(2, 1)?, d(3, 1)?],
        6 => [d(0, 2)?, d(2, 2)?, d(4, 2)?, 1.0],
        8 => [d(0, 2)?, d(2, 2)?, d(4, 2)?, d(6, 2)?],
        _ => return None,
    })
}

pub fn to_hex(c: Rgba) -> String {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    if c[3] >= 1.0 {
        format!("#{:02x}{:02x}{:02x}", b(c[0]), b(c[1]), b(c[2]))
    } else {
        format!("#{:02x}{:02x}{:02x}{:02x}", b(c[0]), b(c[1]), b(c[2]), b(c[3]))
    }
}

/// colours by name
pub type Colours = HashMap<String, Rgba>;

impl ColorSpec {
    /// "#rgb", "#rrggbb", "#rrggbbaa", "transparent", a theme colour's name, or either
    /// with "/NN" for NN% of its opacity ("accent/40", "#ffffff/60")
    pub fn parse(s: &str) -> Result<ColorSpec, String> {
        let (base, pct) = match s.rsplit_once('/') {
            Some((b, p)) => (b, p.trim().parse::<f32>().map_err(|_| format!("\"{s}\": after / comes a percentage, like \"accent/40\""))? / 100.0),
            None => (s, 1.0),
        };
        let base = base.trim();
        if base == "transparent" {
            return Ok(ColorSpec::Fixed([0.0; 4]));
        }
        if base.starts_with('#') {
            let mut c = parse_hex(base).ok_or_else(|| format!("\"{s}\" is not a colour (#rgb, #rrggbb or #rrggbbaa)"))?;
            c[3] *= pct;
            return Ok(ColorSpec::Fixed(c));
        }
        if base.is_empty() || !base.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.') {
            return Err(format!("\"{s}\" is not a colour or a theme colour's name"));
        }
        Ok(ColorSpec::Theme(base.to_string(), pct))
    }
    pub fn resolve(&self, theme: &Palette) -> Rgba {
        self.within(&theme.to)
    }
    pub fn within(&self, theme: &Colours) -> Rgba {
        match self {
            ColorSpec::Fixed(c) => *c,
            ColorSpec::Theme(n, a) => theme.get(n).map(|c| [c[0], c[1], c[2], c[3] * a]).unwrap_or([1.0, 0.0, 1.0, *a]),
        }
    }
    pub fn describe(&self) -> String {
        match self {
            ColorSpec::Fixed(c) => to_hex(*c),
            ColorSpec::Theme(n, a) if *a >= 1.0 => n.clone(),
            ColorSpec::Theme(n, a) => format!("{n}/{}", (a * 100.0).round()),
        }
    }
}

/// the colours by name; while they glide to others, those they come from, too
#[derive(Clone, Default, Debug)]
pub struct Palette {
    to: Colours,
    glide: Option<Glide>,
}

/// colours on their way: from these (they may have been on another way), as far as `way` has got (0 to 1)
#[derive(Clone, Debug)]
struct Glide {
    from: Colours,
    way: Arc<Anim<f32>>,
}

/// how a change of colours moves, and when it began
pub type Moves = Option<(Motion, Instant)>;

fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

impl Palette {
    pub fn get(&self, name: &str) -> Option<&Rgba> {
        self.to.get(name)
    }
    /// where they're going
    pub fn colours(&self) -> &Colours {
        &self.to
    }
    /// those on their way at `now`: where they come from, and how far they are
    pub fn gliding(&self, now: Instant) -> Option<(&Colours, &Arc<Anim<f32>>)> {
        self.glide.as_ref().filter(|g| !g.way.done(now)).map(|g| (&g.from, &g.way))
    }
    /// as they look at `now`
    pub fn at(&self, now: Instant) -> Colours {
        let Some((from, way)) = self.gliding(now) else { return self.to.clone() };
        let t = way.value(now);
        self.to.iter().map(|(n, c)| (n.clone(), from.get(n).map_or(*c, |f| mix(*f, *c, t)))).collect()
    }
    /// a colour as it's drawn from `now` on
    pub fn tone(&self, c: &ColorSpec, now: Instant) -> Tone {
        let to = c.resolve(self);
        if let (ColorSpec::Theme(n, a), Some((from, way))) = (c, self.gliding(now)) {
            if let Some(f) = from.get(n).map(|f| [f[0], f[1], f[2], f[3] * a]).filter(|f| *f != to) {
                return Tone::Moves(f, to, way.clone());
            }
        }
        Tone::Is(to)
    }
    /// other colours: with `moves`, all of them go there from how they look now
    fn change(&mut self, to: Colours, moves: Moves) {
        if let Some((motion, now)) = moves {
            // (a name that's new has nowhere to come from: it's there at once, in shaders too)
            let mut from = self.at(now);
            for (n, c) in &to {
                from.entry(n.clone()).or_insert(*c);
            }
            let mut way = Anim::still(0.0f32);
            way.retarget(1.0, Some(motion), now);
            self.glide = Some(Glide { from, way: Arc::new(way) });
        } else if let Some(g) = &mut self.glide {
            // (what else is on its way goes on)
            for (n, c) in &to {
                if self.to.get(n) != Some(c) {
                    g.from.insert(n.clone(), *c);
                }
            }
        }
        self.to = to;
    }
}

/// a colour in the display list: as it is, or on its way with the theme's (from, to)
#[derive(Clone, Debug)]
pub enum Tone {
    Is(Rgba),
    Moves(Rgba, Rgba, Arc<Anim<f32>>),
}

impl Tone {
    pub fn at(&self, now: Instant) -> Rgba {
        match self {
            Tone::Is(c) => *c,
            Tone::Moves(a, b, way) => mix(*a, *b, way.value(now)),
        }
    }
    /// the same as an element's own animated colour
    pub fn anim(&self) -> Anim<Rgba> {
        match self {
            Tone::Is(c) => Anim::still(*c),
            Tone::Moves(a, b, way) => Anim { from: *a, to: *b, v0: [0.0; 4], start: way.start, motion: way.motion, fps: 0.0, round: None },
        }
    }
}

impl Ui {
    /// sets theme colours; everything using them moves to the new ones: all together with `motion`,
    /// or without one each element as its own transition says
    pub fn set_theme(&mut self, colours: Vec<(String, Rgba)>, motion: Option<Motion>) {
        if colours.iter().all(|(n, c)| self.theme.get(n) == Some(c)) {
            return;
        }
        let moves = self.moves(motion);
        let mut to = self.theme.to.clone();
        to.extend(colours);
        let before = self.colours_of_moving_shaders(None, moves);
        Arc::make_mut(&mut self.theme).change(to, moves);
        self.rescope(None, moves);
        self.restart_shaders(before, moves);
        let ids: Vec<Id> = self.elems.keys().copied().collect();
        for id in ids {
            self.recolour_visual(id, false, moves);
        }
    }

    /// a motion for colours that starts now (None: there's none, or nothing moves)
    fn moves(&mut self, motion: Option<Motion>) -> Moves {
        let motion = Amount::now().of(motion)?;
        let now = Instant::now();
        let end = now + crate::ui::look::anim::time(motion);
        self.glides_until = Some(self.glides_until.map_or(end, |t| t.max(end)));
        Some((motion, now))
    }

    /// Shaders whose params are on their way of their own while the colours start on another: how
    /// their params look now. (They go on from there with the colours: `restart_shaders`)
    fn colours_of_moving_shaders(&self, within: Option<Id>, moves: Moves) -> Vec<(Id, Vec<u32>)> {
        let Some((_, now)) = moves else { return vec![] };
        let mut all = vec![];
        for (id, e) in &self.elems {
            let Kind::Shader { program: Some(p), values, from: Some((from, way)), .. } = &e.kind else { continue };
            if way.done(now) || within.is_some_and(|w| w != *id && !self.is_inside(*id, w)) {
                continue;
            }
            let to = p.layout(values, self.colours(*id).colours());
            all.push((*id, p.lerp(from, &to, way.value(now))));
        }
        all
    }

    fn restart_shaders(&mut self, shown: Vec<(Id, Vec<u32>)>, moves: Moves) {
        let Some((motion, now)) = moves else { return };
        for (id, params) in shown {
            if let Some(Kind::Shader { from, .. }) = self.elems.get_mut(&id).map(|e| &mut e.kind) {
                let mut way = Anim::still(0.0f32);
                way.retarget(1.0, Some(motion), now);
                *from = Some((Arc::new(params), way));
            }
        }
    }

    /// the colours around an element: those of the nearest it's in that has its own
    pub(in crate::ui) fn around(&self, id: Id) -> Theme {
        if self.themed.is_empty() {
            return self.theme.clone();
        }
        let mut at = self.elems.get(&id).and_then(|e| e.parent);
        while let Some(e) = at.and_then(|i| self.elems.get(&i)) {
            if let Some(s) = &e.scope {
                return s.all.clone();
            }
            at = e.parent;
        }
        self.theme.clone()
    }

    /// the colours an element and what's in it are drawn with
    pub fn colours(&self, id: Id) -> Theme {
        self.elems.get(&id).and_then(|e| e.scope.as_ref()).map_or_else(|| self.around(id), |s| s.all.clone())
    }

    /// works out elements' own colours again, which may go by those around them: all, or
    /// those in `within`
    fn rescope(&mut self, within: Option<Id>, moves: Moves) {
        let elems = &self.elems;
        self.themed.retain(|i| elems.get(i).is_some_and(|e| e.scope.is_some()));
        let depth = |mut id: Id| {
            let mut n = 0;
            while let Some(p) = self.elems.get(&id).and_then(|e| e.parent) {
                (id, n) = (p, n + 1);
            }
            n
        };
        let mut ids: Vec<(usize, Id)> = self.themed.iter().filter(|i| within.is_none_or(|w| **i == w || self.is_inside(**i, w))).map(|i| (depth(*i), *i)).collect();
        ids.sort();
        let now = Instant::now();
        for (_, id) in ids {
            let around = self.around(id);
            let Some(s) = self.elems.get_mut(&id).and_then(|e| e.scope.as_mut()) else { continue };
            let over = |around: &Colours| {
                let mut all = around.clone();
                for (k, c) in &s.given {
                    all.insert(k.clone(), c.within(around));
                }
                all
            };
            let to = over(&around.to);
            let mut all = (*s.all).clone();
            if moves.is_some() {
                all.change(to, moves);
            } else if all.to != to || s.new {
                // (at once, but with what's around it if that's on its way)
                let glide = around.gliding(now).map(|(from, way)| Glide { from: over(from), way: way.clone() });
                all = Palette { to, glide };
            }
            s.new = false;
            s.all = Arc::new(all);
        }
    }

    /// gives an element colours of its own, or none; `motion`: how it and all in it move there
    /// (None: each as its own transition says)
    pub fn set_scope(&mut self, id: Id, given: Vec<(String, ColorSpec)>, motion: Option<Motion>) {
        let moves = self.moves(motion);
        let shown = self.colours_of_moving_shaders(Some(id), moves);
        let before = self.colours(id);
        let Some(e) = self.elems.get_mut(&id) else { return };
        // (on the way back to those around it, it has them as its own: they come from what it had)
        let own = !given.is_empty() || moves.is_some();
        let new = e.scope.is_none();
        e.scope = own.then(|| Box::new(Scope { given, all: before, new }));
        if own {
            self.themed.insert(id);
        }
        self.recolour(id, moves);
        self.restart_shaders(shown, moves);
    }

    /// the colours around an element changed: it and what's in it take them on (with their
    /// transitions, if they were seen before)
    pub(in crate::ui) fn recolour(&mut self, id: Id, moves: Moves) {
        self.rescope(Some(id), moves);
        let mut todo = vec![id];
        while let Some(i) = todo.pop() {
            let Some(e) = self.elems.get(&i) else { continue };
            let new = !e.sized;
            todo.extend(e.children.iter().copied());
            self.recolour_visual(i, new, moves);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::look::anim::Ease;
    use crate::ui::look::FillSpec;
    use std::time::Duration;

    const WAY: Motion = Motion::Ease { duration: 10.0, ease: Ease::Linear, delay: 0.0 };
    fn grey(v: f32) -> Rgba {
        [v, v, v, 1.0]
    }
    fn name(n: &str) -> ColorSpec {
        ColorSpec::Theme(n.into(), 1.0)
    }
    fn near(a: f32, b: f32) {
        assert!((a - b).abs() < 0.01, "{a}, not {b}");
    }
    /// a box filled with a colour of the theme's, in another
    fn boxes() -> (Ui, Id, Id) {
        let mut ui = Ui::new();
        ui.set_theme(vec![("panel".into(), grey(0.0)), ("accent".into(), grey(0.5))], None);
        let (outer, inner) = (ui.create(Kind::Box, 0), ui.create(Kind::Box, 0));
        ui.elems.get_mut(&inner).unwrap().base.fill = Some(FillSpec::Color(name("panel")));
        ui.update_visual(inner, true);
        ui.adopt(outer, inner, None).unwrap();
        let root = ui.root;
        ui.adopt(root, outer, None).unwrap();
        (ui, outer, inner)
    }
    fn fill(ui: &Ui, id: Id, at: Instant) -> f32 {
        ui.elems[&id].anim.fill.value(at)[0]
    }

    #[test]
    fn the_theme_glides_and_turns_round_where_it_is() {
        let (mut ui, _, inner) = boxes();
        ui.set_theme(vec![("panel".into(), grey(1.0))], Some(WAY));
        let start = ui.theme.glide.as_ref().unwrap().way.start;
        let half = start + Duration::from_secs(5);
        near(fill(&ui, inner, start), 0.0);
        near(fill(&ui, inner, half), 0.5);
        // what's drawn from the list by its name goes the same way, and what isn't changed stays
        near(ui.theme.tone(&name("panel"), start).at(half)[0], 0.5);
        assert!(matches!(ui.theme.tone(&name("accent"), start), Tone::Is(c) if c == grey(0.5)));
        // (what plugins read is where it's going)
        assert_eq!(ui.theme.get("panel"), Some(&grey(1.0)));
        near(ui.theme.at(half)["panel"][0], 0.5);
        // to a third halfway: from there, not from either end
        let mut p = (*ui.theme).clone();
        let mut to = p.to.clone();
        to.insert("panel".into(), grey(0.0));
        p.change(to, Some((WAY, half)));
        near(p.tone(&name("panel"), half).at(half)[0], 0.5);
        near(p.tone(&name("panel"), half).at(half + Duration::from_secs(5))[0], 0.25);
        assert!(p.gliding(half + Duration::from_secs(10)).is_none());
        assert!(ui.glides_until.is_some());
        // a name that's new on the way has nowhere to come from
        ui.set_theme(vec![("new".into(), grey(0.3))], Some(WAY));
        let at = ui.theme.glide.as_ref().unwrap().way.start;
        assert_eq!(ui.theme.gliding(at).unwrap().0.get("new"), Some(&grey(0.3)));
    }

    #[test]
    fn what_is_made_on_the_way_goes_along() {
        let (mut ui, outer, _) = boxes();
        ui.set_theme(vec![("panel".into(), grey(1.0)), ("text".into(), grey(0.0))], Some(WAY));
        let half = ui.theme.glide.as_ref().unwrap().way.start + Duration::from_secs(5);
        let new = ui.create(Kind::Box, 0);
        ui.elems.get_mut(&new).unwrap().base.fill = Some(FillSpec::Color(name("panel")));
        ui.update_visual(new, true);
        near(fill(&ui, new, half), 0.5);
        near(ui.elems[&new].anim.color.value(half)[0], 0.5);
        // also in one with colours of its own, by a name from around it
        ui.set_scope(outer, vec![("panel".into(), name("text"))], None);
        ui.adopt(outer, new, None).unwrap();
        near(fill(&ui, new, half), 0.5);
        near(fill(&ui, new, half + Duration::from_secs(5)), 0.0);
        // one that's told to be another colour at once is on that one's way
        ui.elems.get_mut(&new).unwrap().base.fill = Some(FillSpec::Color(name("accent")));
        ui.update_visual(new, false);
        near(fill(&ui, new, half), 0.5);
        near(fill(&ui, new, half + Duration::from_secs(4)), 0.5);
    }

    #[test]
    fn an_elements_own_colours_glide() {
        let (mut ui, outer, inner) = boxes();
        ui.set_scope(outer, vec![("panel".into(), ColorSpec::Fixed(grey(1.0)))], Some(WAY));
        let start = ui.elems[&outer].scope.as_ref().unwrap().all.glide.as_ref().unwrap().way.start;
        near(fill(&ui, inner, start), 0.0);
        near(fill(&ui, inner, start + Duration::from_secs(5)), 0.5);
        // and back to those around it
        ui.set_scope(outer, vec![], Some(WAY));
        let a = &ui.elems[&inner].anim.fill;
        assert!(a.to == grey(0.0) && a.from[0] < 0.1 && a.motion.is_some());
        ui.set_theme(vec![("panel".into(), grey(0.7))], None);
        assert_eq!(ui.elems[&inner].anim.fill.to, grey(0.7));
        // with none of its own, nothing is kept
        ui.set_scope(outer, vec![], None);
        assert!(ui.elems[&outer].scope.is_none());
    }

    #[test]
    fn odd_colours_are_refused() {
        for bad in ["#éa", "#ééé", "#ä", "#12", "#", "#+1+1+1", "é"] {
            assert!(parse_hex(bad).is_none(), "{bad}");
        }
    }
}
