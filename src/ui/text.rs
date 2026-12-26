//! Fonts and text: font families that plugins register, shaped with HarfRust, laid out
//! into lines (wrapping, line limits, ellipsis), plus ink bounds for icons.
//!
//! Font sizes are em sizes. A line is `size * line_height` tall, with the baseline
//! placed by the font's ascender and descender (hhea), centred in the line.

use glifo::Glyph;
use skrifa::raw::{FontRef, TableProvider};
use skrifa::MetadataProvider;
use super::{fontconfig, Pixels};
use std::collections::HashMap;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;
use vello_common::peniko::{Blob, FontData};

/// a font file, shared by everything that reads it
type Bytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

pub struct Face {
    pub data: FontData,
    bytes: Bytes,
    /// which font of a collection (.ttc)
    index: u32,
    hr: harfrust::Font,
    /// hhea ascender and descender, per unit of em
    asc: f32,
    desc: f32,
    upem: f32,
    /// the line under its letters and the one through them: its top above the baseline, and how
    /// thick it is, per unit of em
    under: [f32; 2],
    strike: [f32; 2],
    /// it has glyphs that are pictures
    pictures: bool,
    /// it's made of pixels, so many to the em: it's drawn in whole multiples of that only, in units (0: any size)
    pixels: f32,
}

#[derive(Clone)]
pub struct Run {
    pub font: FontData,
    pub em: f32,
    pub glyphs: Vec<Glyph>,
    /// glyphs that are pictures, as emoji often are: which glyph, its picture, and where that
    /// goes from the run's origin (x, y, width, height)
    pub pictures: Vec<(usize, Arc<Pixels>, [f32; 4])>,
    /// which span it came from (colour, opacity)
    pub span: usize,
    /// it's in a font made of pixels
    pub pixels: bool,
}

/// one styled piece of a text
#[derive(Clone, PartialEq, Debug)]
pub struct Span {
    pub text: String,
    pub family: Option<String>,
    /// 0: the text's own weight
    pub weight: u16,
    pub size: Option<f32>,
    pub color: Option<super::ColorSpec>,
    pub opacity: f32,
    /// a line under it, whatever the text has (None: as the text has it), and one through it
    pub underline: Option<bool>,
    pub strike: Option<bool>,
}

/// a line under or through a piece of text: its top left corner, and whose colour it has. One
/// of the text's own is there as far as its `underline` goes, along `line` (from, to).
#[derive(Clone, Copy)]
pub struct Mark {
    pub span: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub thick: f32,
    pub line: Option<[f32; 2]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Glide {
    #[default]
    No,
    Always,
    /// while the pointer is on what it belongs to
    Hover,
}

#[derive(Clone, PartialEq, Debug)]
pub struct TextStyle {
    pub family: Option<String>,
    pub size: f32,
    pub weight: u16,
    pub line_height: f32,
    pub wrap: bool,
    pub max_lines: u32,
    pub ellipsis: bool,
    /// text too long for its box glides along, instead of being cut off
    pub glide: Glide,
    pub tabular: bool,
    /// 0 start, 1 centre, 2 end
    pub align: u8,
    pub strike: bool,
}

/// text laid out in lines, in its own coordinates (top left at 0,0)
#[derive(Clone, Default)]
pub struct TextLayout {
    pub runs: Vec<(f32, f32, Run)>, // (x, baseline y, run)
    pub lines: Vec<Mark>,
    pub width: f32,
    pub height: f32,
}

struct Shaped {
    runs: Vec<Run>,
    width: f32,
    /// what was drawn as one, in the text's order: its first byte, where it starts and
    /// where it ends (to the left of that in writing that runs left)
    clusters: Vec<(usize, f32, f32)>,
}

/// one line of text to put a caret in
#[derive(Clone, Default)]
pub struct Line {
    pub laid: TextLayout,
    /// the places between characters, the line's ends included: byte, x
    pub stops: Vec<(usize, f32)>,
    /// the letters' height: top and bottom
    pub tall: [f32; 2],
}

/// one of the lines of a text that's typed into
#[derive(Clone, Default, Debug)]
pub struct Row {
    /// the places between its characters, its ends included: byte (in the whole text), x
    pub stops: Vec<(usize, f32)>,
    /// its top
    pub y: f32,
    /// the text goes on in the next one without a line break
    pub wrapped: bool,
}

/// a text of several lines to put a caret in
#[derive(Clone, Default)]
pub struct Rows {
    pub laid: TextLayout,
    /// at least one
    pub rows: Vec<Row>,
    /// the letters' height in a row: top and bottom, from its own top
    pub tall: [f32; 2],
}

/// where a line breaks so it's at most `width` wide, by the places between its characters: after
/// a space, or in a word that's longer than a line
fn breaks(s: &str, stops: &[(usize, f32)], width: f32) -> Vec<usize> {
    let mut out = vec![];
    let (mut from, mut word) = (0, None);
    for i in 1..stops.len() {
        let before = s[..stops[i - 1].0].ends_with(' ');
        let space = s[stops[i - 1].0..].starts_with(' ');
        if before && !space && i - 1 > from {
            word = Some(i - 1);
        }
        // (spaces may stand out at the end)
        if !space && stops[i].1 - stops[from].1 > width + 0.5 && i - 1 > from {
            from = word.take().filter(|w| *w > from).unwrap_or(i - 1);
            out.push(stops[from].0);
        }
    }
    out
}

/// a glyph's picture, and where it goes from the glyph's origin
type GlyphPicture = (Arc<Pixels>, [f32; 4]);

/// how many pieces of text, and glyphs that are pictures, are kept (twice as many at most: `Kept`)
const TEXTS: usize = 4000;
const PICTURES: usize = 500;

/// what was made before, up to a number of them. Those not used since it was last full go when it's full again: what
/// shows never has to be made anew all at once
struct Kept<K, V> {
    new: HashMap<K, V>,
    old: HashMap<K, V>,
    most: usize,
}
impl<K: std::hash::Hash + Eq, V: Clone> Kept<K, V> {
    fn new(most: usize) -> Self {
        Kept { new: HashMap::new(), old: HashMap::new(), most }
    }
    fn get(&mut self, k: &K) -> Option<V> {
        if let Some(v) = self.new.get(k) {
            return Some(v.clone());
        }
        let (k, v) = self.old.remove_entry(k)?;
        self.put(k, v.clone());
        Some(v)
    }
    fn put(&mut self, k: K, v: V) {
        if self.new.len() >= self.most {
            self.old = std::mem::take(&mut self.new);
        }
        self.new.insert(k, v);
    }
    fn clear(&mut self) {
        self.new.clear();
        self.old.clear();
    }
}

/// letters a second time under each text, without a blur: how far to the right and down, in units, and in which
/// colour, as see-through as the text is. Dark letters have none (`under`)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Echo {
    pub x: f32,
    pub y: f32,
    pub color: crate::ui::Rgba,
}

impl Echo {
    /// the colour under letters of this one; None: they're dark, it would only smear them
    pub fn under(&self, c: crate::ui::Rgba) -> Option<crate::ui::Rgba> {
        (c[0].max(c[1]).max(c[2]) >= 0.5).then(|| [self.color[0], self.color[1], self.color[2], self.color[3] * c[3]])
    }
}

pub struct Fonts {
    faces: Vec<Face>,
    families: HashMap<String, Vec<(u16, usize)>>,
    pub default_family: Option<String>,
    /// what's used instead of the default font, and of the icons', and which plugin said so
    instead: Option<(usize, Option<String>, Option<String>)>,
    /// and the shadow under all text that names no family
    pub echo: Option<Echo>,
    /// how many pixels a unit is on the screen
    pub sharp: f32,
    files: HashMap<(String, u32), usize>,
    fallback: HashMap<u32, Option<usize>>,
    /// the system's sans-serif font (fontconfig), by fontconfig weight: for text while no font is the default
    system: HashMap<u32, Option<usize>>,
    cache: Kept<(String, usize, u32, bool), Arc<Shaped>>,
    ink: HashMap<(usize, u32), Option<[f32; 4]>>,
    /// glyphs that are pictures, by face, glyph and size
    pictures: Kept<(usize, u32, u32), Option<GlyphPicture>>,
}

/// `system`: one of the system's fonts, which can be large (16 MB for Chinese): only what's used
/// of it is read. A plugin's is read whole, as the plugin might cut it short later
fn load_face(path: &str, index: u32, system: bool) -> Result<Face, String> {
    let failed = |e| format!("{path}: {e}");
    let bytes: Bytes = if system {
        let file = std::fs::File::open(path).map_err(failed)?;
        // SAFETY: installed fonts are replaced, not written into; other programs map them too
        Arc::new(unsafe { memmap2::Mmap::map(&file) }.map_err(failed)?)
    } else {
        Arc::new(std::fs::read(path).map_err(failed)?)
    };
    let all: &[u8] = (*bytes).as_ref();
    let (asc, desc, upem, pictures, under, strike) = {
        let f = FontRef::from_index(all, index).map_err(|e| format!("{path}: {e}"))?;
        let upem = f.head().map_err(|e| e.to_string())?.units_per_em() as f32;
        let hhea = f.hhea().map_err(|e| e.to_string())?;
        // (where the font wants a line under its letters, and one through them: its top above the
        // baseline, and how thick; some don't say)
        let line = |y: i16, thick: i16, or: [f32; 2]| if thick > 0 { [y as f32 / upem, thick as f32 / upem] } else { or };
        let under = f.post().map_or([-0.1, 0.05], |p| line(p.underline_position().to_i16(), p.underline_thickness().to_i16(), [-0.1, 0.05]));
        let strike = f.os2().map_or([0.3, 0.05], |o| line(o.y_strikeout_position(), o.y_strikeout_size(), [0.3, 0.05]));
        (hhea.ascender().to_i16() as f32 / upem, -(hhea.descender().to_i16() as f32) / upem, upem, !f.bitmap_strikes().is_empty(), under, strike)
    };
    let blob: Blob<u8> = Blob::new(bytes.clone());
    let hr = harfrust::Font::new(bytes.clone(), index).ok_or_else(|| format!("{path}: not a font HarfRust can read"))?;
    Ok(Face { data: FontData::new(blob, index), bytes, index, hr, asc, desc, upem, pictures, under, strike, pixels: 0.0 })
}

impl Fonts {
    pub fn new() -> Self {
        Fonts {
            faces: vec![],
            families: HashMap::new(),
            default_family: None,
            instead: None,
            echo: None,
            sharp: 1.0,
            files: HashMap::new(),
            fallback: HashMap::new(),
            system: HashMap::new(),
            cache: Kept::new(TEXTS),
            ink: HashMap::new(),
            pictures: Kept::new(PICTURES),
        }
    }

    fn add_file(&mut self, path: &str, index: u32, system: bool) -> Result<usize, String> {
        let key = (path.to_string(), index);
        if let Some(i) = self.files.get(&key) {
            return Ok(*i);
        }
        let f = load_face(path, index, system)?;
        self.faces.push(f);
        let i = self.faces.len() - 1;
        self.files.insert(key, i);
        Ok(i)
    }

    /// registers a font file as one weight of a family
    /// `pixels`: it's made of pixels, so many to the em (0: it isn't)
    pub fn add(&mut self, family: &str, path: &str, weight: u16, default: bool, pixels: f32) -> Result<(), String> {
        let i = self.add_file(path, 0, false)?;
        self.faces[i].pixels = pixels;
        let list = self.families.entry(family.to_string()).or_default();
        list.retain(|(w, _)| *w != weight);
        list.push((weight, i));
        if default {
            self.default_family = Some(family.to_string());
        }
        self.cache.clear();
        Ok(())
    }

    /// the families `plugin` wants instead of the default one and of "icons"; None: neither
    pub fn instead(&mut self, plugin: usize, families: Option<(Option<String>, Option<String>)>, echo: Option<Echo>) {
        match families {
            Some((text, icons)) => (self.instead, self.echo) = (Some((plugin, text, icons)), echo),
            None if self.instead.as_ref().is_some_and(|i| i.0 == plugin) => (self.instead, self.echo) = (None, None),
            None => {}
        }
        self.cache.clear();
    }

    pub fn has_pixels(&self) -> bool {
        self.faces.iter().any(|f| f.pixels > 0.0)
    }

    /// a unit is another number of pixels
    pub fn sizes_changed(&mut self) {
        self.cache.clear();
    }

    /// as large as a letter is drawn: a font made of pixels has few sizes. Each of its pixels is a whole number of units, so
    /// it's in proportion to all else at any size of the interface, and that's to quarters of the screen's pixels
    fn fitted(&self, face: usize, em: f32) -> f32 {
        let n = self.faces[face].pixels;
        if n <= 0.0 {
            return em;
        }
        let of = (em / n).round().max(1.0) * self.sharp.max(0.01);
        (4.0 * of).round().max(4.0) / 4.0 / self.sharp.max(0.01) * n
    }

    pub fn has_family(&self, family: &str) -> bool {
        self.families.contains_key(family)
    }

    /// the family's weight nearest to `weight`; without that family the default one, and without a default the
    /// system's font
    fn face(&mut self, family: Option<&str>, weight: u16) -> Option<usize> {
        let instead = self.instead.as_ref().and_then(|i| i.1.as_ref()).and_then(|f| self.families.get(f)).filter(|_| family.is_none());
        let list = instead.or_else(|| family.and_then(|f| self.families.get(f))).or_else(|| self.default_family.as_ref().and_then(|d| self.families.get(d)));
        let found = list.map(|l| l.iter().min_by_key(|(w, _)| (*w as i32 - weight as i32).abs()).map(|(_, i)| *i));
        match found {
            Some(i) => i,
            None => self.system_face(weight),
        }
    }

    /// the system's sans-serif font in about that weight (once per weight)
    fn system_face(&mut self, weight: u16) -> Option<usize> {
        // (fontconfig's weights: regular 80, medium 100, semibold 180, bold 200)
        let fc = match weight { 0..=450 => 80, 451..=550 => 100, 551..=650 => 180, _ => 200 };
        if let Some(v) = self.system.get(&fc) {
            return *v;
        }
        let found = fontconfig::best(&format!("sans-serif:weight={fc}"));
        let idx = found.and_then(|(file, index)| self.add_file(file.to_str()?, index, true).ok());
        self.system.insert(fc, idx);
        idx
    }

    /// a font that has `c`, found by fontconfig (once per character)
    fn fallback_for(&mut self, c: char, weight: u16) -> Option<usize> {
        let key = c as u32;
        if let Some(v) = self.fallback.get(&key) {
            return *v;
        }
        let pat = format!("sans-serif:charset={:x}:weight={}", key, if weight >= 600 { 200 } else { 80 });
        let mut idx = None;
        if let Some((file, index)) = fontconfig::best(&pat) {
            if let Some(i) = file.to_str().and_then(|f| self.add_file(f, index, true).ok()) {
                if self.faces[i].hr.charmap().map_unicode(key).is_some() {
                    idx = Some(i);
                }
            }
        }
        self.fallback.insert(key, idx);
        idx
    }

    // (a run's font, text and place, and where it goes on)
    #[allow(clippy::too_many_arguments)]
    fn shape_run(&mut self, face: usize, s: &str, first: usize, em: f32, tabular: bool, x: &mut f32, out: &mut Shaped) {
        let f = &self.faces[face];
        let shaper = harfrust::ShaperFont::new(&f.hr);
        let mut buf = harfrust::Buffer::new();
        buf.push_str(s);
        buf.guess_segment_properties();
        let feats = [harfrust::Feature::new(harfrust::Tag::new(b"tnum"), 1, ..)];
        let opts = if tabular { harfrust::ShapeOptions::new().features(&feats) } else { harfrust::ShapeOptions::new() };
        if harfrust::shape(&shaper, &mut buf, opts).is_err() {
            return;
        }
        let scale = em / f.upem;
        let mut glyphs = Vec::with_capacity(buf.len());
        let mut clusters: Vec<(usize, f32, f32)> = vec![];
        for (info, pos) in buf.glyph_infos().iter().zip(buf.glyph_positions()) {
            glyphs.push(Glyph { id: info.glyph_id, x: *x + pos.x_offset as f32 * scale, y: -(pos.y_offset as f32) * scale });
            let from = *x;
            *x += pos.x_advance as f32 * scale;
            match clusters.last_mut() {
                Some(c) if c.0 == first + info.cluster as usize => c.2 = *x,
                _ => clusters.push((first + info.cluster as usize, from, *x)),
            }
        }
        if clusters.first().map(|c| c.0) > clusters.last().map(|c| c.0) {
            clusters.reverse();
            for c in &mut clusters {
                (c.1, c.2) = (c.2, c.1);
            }
        }
        out.clusters.extend(clusters);
        let (font, has, pixels) = (f.data.clone(), f.pictures, f.pixels > 0.0);
        let pictures = if !has { vec![] } else {
            glyphs.iter().enumerate().filter_map(|(i, g)| self.picture(face, g.id, em).map(|(p, r)| (i, p, [g.x + r[0], g.y + r[1], r[2], r[3]]))).collect()
        };
        out.runs.push(Run { font, em, glyphs, pictures, span: 0, pixels });
    }

    /// a glyph's picture, if it is one, and where it goes from the glyph's origin
    fn picture(&mut self, face: usize, glyph: u32, em: f32) -> Option<GlyphPicture> {
        let key = (face, glyph, (em * 64.0) as u32);
        if let Some(p) = self.pictures.get(&key) {
            return p;
        }
        let f = &self.faces[face];
        let found = FontRef::from_index((*f.bytes).as_ref(), f.index).ok().and_then(|font| {
            let b = font.bitmap_strikes().glyph_for_size(skrifa::instance::Size::new(em * 2.0), skrifa::GlyphId::new(glyph))?;
            let skrifa::bitmap::BitmapData::Png(png) = b.data else { return None };
            // (fonts keep them big. Twice their size on a plain screen is enough for a fine one,
            // and scales down well)
            let p = super::decode_at_most(png, (em * 2.5).ceil() as u32).ok()?;
            let (kx, ky) = (em / b.ppem_x, em / b.ppem_y);
            let up = match b.placement_origin {
                skrifa::bitmap::Origin::TopLeft => 0.0,
                skrifa::bitmap::Origin::BottomLeft => b.height as f32,
            };
            let unit = em / f.upem;
            let (x, y) = (b.bearing_x * unit + b.inner_bearing_x * kx, -b.bearing_y * unit - (b.inner_bearing_y + up) * ky);
            Some((p, [x, y, b.width as f32 * kx, b.height as f32 * ky]))
        });
        self.pictures.put(key, found.clone());
        found
    }

    /// shapes a piece of text in one style, with fallback fonts for missing characters
    fn shape(&mut self, s: &str, face: usize, em: f32, tabular: bool) -> Arc<Shaped> {
        let em = self.fitted(face, em);
        let key = (s.to_string(), face, (em * 64.0) as u32, tabular);
        if let Some(v) = self.cache.get(&key) {
            return v;
        }
        let mut out = Shaped { runs: vec![], width: 0.0, clusters: vec![] };
        let mut x = 0.0f32;
        let mut cur: Option<(usize, usize)> = None; // (face, start byte)
        let weight = self.families.values().flatten().find(|(_, i)| *i == face).map(|(w, _)| *w).unwrap_or(400);
        // (a font for whole characters: an emoji made of several, or a letter and its accent,
        // only comes together within one)
        for (i, g) in s.grapheme_indices(true) {
            let joins = |c: char| matches!(c, '\u{200c}' | '\u{200d}' | '\u{fe00}'..='\u{fe0f}');
            let lacks = g.chars().find(|c| !c.is_whitespace() && !joins(*c) && self.faces[face].hr.charmap().map_unicode(*c as u32).is_none());
            let f = lacks.and_then(|c| self.fallback_for(c, weight)).unwrap_or(face);
            match cur {
                Some((cf, start)) if cf != f => {
                    self.shape_run(cf, &s[start..i], start, em, tabular, &mut x, &mut out);
                    cur = Some((f, i));
                }
                None => cur = Some((f, i)),
                _ => {}
            }
        }
        if let Some((cf, start)) = cur {
            self.shape_run(cf, &s[start..], start, em, tabular, &mut x, &mut out);
        }
        out.width = x;
        let out = Arc::new(out);
        self.cache.put(key, out.clone());
        out
    }

    /// lays out one line in one style, with the places a caret can go
    pub fn line(&mut self, s: &str, st: &TextStyle) -> Line {
        let height = st.size * st.line_height;
        let Some(face) = self.face(st.family.as_deref(), st.weight) else {
            return Line { laid: TextLayout { runs: vec![], lines: vec![], width: 0.0, height }, stops: vec![(0, 0.0), (s.len(), 0.0)], tall: [0.0, height] };
        };
        let em = self.fitted(face, st.size);
        let (asc, desc) = (self.faces[face].asc * em, self.faces[face].desc * em);
        let base = (height - (asc + desc)) / 2.0 + asc;
        let shaped = self.shape(s, face, st.size, st.tabular);
        let mut stops = vec![];
        let (mut c, all) = (0, &shaped.clusters);
        for (i, _) in s.grapheme_indices(true) {
            while all.get(c + 1).is_some_and(|n| n.0 <= i) {
                c += 1;
            }
            let Some(&(from, a, b)) = all.get(c) else { break };
            // (characters drawn as one, as "fi" can be, share its width)
            let end = all.get(c + 1).map_or(s.len(), |n| n.0);
            let within = |to: usize| s[from..to].graphemes(true).count() as f32;
            stops.push((i, if i <= from { a } else { a + (b - a) * within(i) / within(end) }));
        }
        stops.push((s.len(), shaped.width));
        let runs = shaped.runs.iter().map(|r| (0.0, base, r.clone())).collect();
        Line { laid: TextLayout { runs, lines: vec![], width: shaped.width, height }, stops, tall: [base - asc, base + desc] }
    }

    /// lays out a text of several lines in one style, at most `width` wide, with the places a
    /// caret can go
    pub fn rows(&mut self, s: &str, st: &TextStyle, width: f32) -> Rows {
        let mut out = Rows::default();
        let height = st.size * st.line_height;
        let mut at = 0;
        for par in s.split('\n') {
            let whole = self.line(par, st);
            let cuts = if whole.laid.width > width + 0.5 { breaks(par, &whole.stops, width) } else { vec![] };
            let mut from = 0;
            for (n, to) in cuts.iter().copied().chain([par.len()]).enumerate() {
                let l = if cuts.is_empty() { whole.clone() } else { self.line(&par[from..to], st) };
                // (a space at the end doesn't count for where it goes)
                let wide = if st.align == 0 { 0.0 } else { l.stops.iter().rev().find(|s| s.0 <= par[from..to].trim_end_matches(' ').len()).map_or(0.0, |s| s.1) };
                let dx = ((width - wide) * [0.0, 0.5, 1.0][st.align.min(2) as usize]).max(0.0);
                let y = out.rows.len() as f32 * height;
                out.tall = l.tall;
                out.laid.width = out.laid.width.max(l.laid.width);
                out.laid.runs.extend(l.laid.runs.into_iter().map(|(x, base, r)| (x + dx, base + y, r)));
                out.rows.push(Row { stops: l.stops.iter().map(|(b, x)| (at + from + b, x + dx)).collect(), y, wrapped: n < cuts.len() });
                from = to;
            }
            at += par.len() + 1;
        }
        out.laid.height = out.rows.len() as f32 * height;
        out
    }

    /// lays out styled text, at most `max_width` wide when wrapping or cutting
    pub fn layout(&mut self, spans: &[Span], st: &TextStyle, max_width: Option<f32>) -> TextLayout {
        // pieces: (span, word with its trailing spaces, is a line break)
        struct Piece {
            span: usize,
            face: usize,
            em: f32,
            shaped: Arc<Shaped>,
            newline: bool,
            trailing_space: f32,
        }
        let mut pieces: Vec<Piece> = Vec::new();
        let mut line_em = 0.0f32;
        let mut asc = 0.0f32;
        let mut desc = 0.0f32;
        for (si, sp) in spans.iter().enumerate() {
            let em = sp.size.unwrap_or(st.size);
            let weight = if sp.weight == 0 { st.weight } else { sp.weight };
            let Some(face) = self.face(sp.family.as_deref().or(st.family.as_deref()), weight) else { continue };
            line_em = line_em.max(em);
            let drawn = self.fitted(face, em);
            asc = asc.max(self.faces[face].asc * drawn);
            desc = desc.max(self.faces[face].desc * drawn);
            for (li, line) in sp.text.split('\n').enumerate() {
                if li > 0 {
                    pieces.push(Piece { span: si, face, em, shaped: Arc::new(Shaped { runs: vec![], width: 0.0, clusters: vec![] }), newline: true, trailing_space: 0.0 });
                }
                // words keep their trailing spaces
                let mut start = 0;
                let b = line.as_bytes();
                let mut i = 0;
                while i <= b.len() {
                    let end_word = i == b.len() || (b[i] == b' ' && (i + 1 == b.len() || b[i + 1] != b' '));
                    if end_word && i > start || (i == b.len() && i > start) {
                        let stop = if i < b.len() { i + 1 } else { i };
                        let word = &line[start..stop];
                        let shaped = self.shape(word, face, em, st.tabular);
                        let trimmed = word.trim_end_matches(' ');
                        let tw = if trimmed.len() < word.len() { shaped.width - self.shape(trimmed, face, em, st.tabular).width } else { 0.0 };
                        pieces.push(Piece { span: si, face, em, shaped, newline: false, trailing_space: tw });
                        start = stop;
                        i = stop;
                        continue;
                    }
                    i += 1;
                }
            }
        }
        if line_em == 0.0 {
            line_em = st.size;
            if let Some(f) = self.face(st.family.as_deref(), st.weight) {
                asc = self.faces[f].asc * st.size;
                desc = self.faces[f].desc * st.size;
            }
        }
        let line_h = line_em * st.line_height;
        let limit = if st.wrap || st.ellipsis { max_width } else { None };

        // break into lines: (pieces, width without the last trailing space)
        let mut lines: Vec<(Vec<usize>, f32)> = vec![(vec![], 0.0)];
        let mut x = 0.0f32;
        for (pi, p) in pieces.iter().enumerate() {
            if p.newline {
                lines.push((vec![], 0.0));
                x = 0.0;
                continue;
            }
            let fits = match limit {
                Some(mw) if st.wrap => x + p.shaped.width - p.trailing_space <= mw + 0.5 || lines.last().unwrap().0.is_empty(),
                _ => true,
            };
            if !fits {
                lines.push((vec![], 0.0));
                x = 0.0;
            }
            let l = lines.last_mut().unwrap();
            l.0.push(pi);
            x += p.shaped.width;
            l.1 = x - p.trailing_space;
        }
        let max_lines = if st.max_lines > 0 { st.max_lines as usize } else { usize::MAX };
        let mut cut = lines.len() > max_lines;
        lines.truncate(max_lines);

        let mut out = TextLayout::default();
        let baseline0 = (line_h - (asc + desc)) / 2.0 + asc;
        let nlines = lines.len();
        for (li, (ids, w)) in lines.into_iter().enumerate() {
            let mut runs: Vec<(f32, Run)> = Vec::new();
            let mut marks: Vec<Mark> = Vec::new();
            let mut x = 0.0f32;
            for &pi in &ids {
                let p = &pieces[pi];
                let f = &self.faces[p.face];
                let sp = &spans[p.span];
                for (on, own, [top, thick]) in [(sp.underline != Some(false), sp.underline.is_none(), f.under), (sp.strike.unwrap_or(st.strike), false, f.strike)] {
                    if !on {
                        continue;
                    }
                    let m = Mark { span: p.span, x, y: -top * p.em, width: p.shaped.width, thick: (thick * p.em).max(1.0), line: own.then_some([0.0; 2]) };
                    // (one line for all the words of a piece)
                    match marks.iter_mut().find(|l| l.span == m.span && l.y == m.y && (l.x + l.width - x).abs() < 0.01) {
                        Some(l) => l.width += m.width,
                        None => marks.push(m),
                    }
                }
                for r in &p.shaped.runs {
                    let mut r = r.clone();
                    r.span = p.span;
                    runs.push((x, r));
                }
                x += p.shaped.width;
            }
            let mut width = w;
            // ellipsis: the last line is cut, or a single line is too long
            let last = li + 1 == nlines;
            let too_long = limit.is_some_and(|mw| width > mw + 0.5);
            if st.ellipsis && last && (cut || too_long) {
                if let (Some(mw), Some(&lp)) = (limit.or(Some(f32::MAX)), ids.last()) {
                    let p = &pieces[lp];
                    let dots = self.shape("…", p.face, p.em, false);
                    let room = mw - dots.width;
                    // drop glyphs from the end until the line and the ellipsis fit
                    let mut keep: Vec<(f32, Run)> = Vec::new();
                    let mut end = 0.0f32;
                    'outer: for (ri, (rx, r)) in runs.iter().enumerate() {
                        let run_end = runs.get(ri + 1).map_or(x, |n| n.0) - rx;
                        let mut kept = r.clone();
                        kept.glyphs.clear();
                        for (gi, g) in r.glyphs.iter().enumerate() {
                            let next_x = r.glyphs.get(gi + 1).map_or(run_end, |n| n.x);
                            if rx + next_x > room {
                                if !kept.glyphs.is_empty() {
                                    keep.push((*rx, kept));
                                }
                                break 'outer;
                            }
                            kept.glyphs.push(*g);
                            end = rx + next_x;
                        }
                        keep.push((*rx, kept));
                    }
                    // (no space before the dots, when it ends right after a word)
                    let mut from = 0.0;
                    for &pi in &ids {
                        let (word, to) = (from + pieces[pi].shaped.width - pieces[pi].trailing_space, from + pieces[pi].shaped.width);
                        if end > word && end <= to + 0.01 {
                            end = word;
                        }
                        from = to;
                    }
                    for (_, r) in &mut keep {
                        let n = r.glyphs.len();
                        r.pictures.retain(|p| p.0 < n);
                    }
                    let mut d = dots.runs.first().cloned();
                    if let Some(d) = d.as_mut() {
                        d.span = p.span;
                        keep.push((end, d.clone()));
                    }
                    width = end + dots.width;
                    runs = keep;
                    cut = false;
                }
            }
            let dx = match (st.align, max_width) {
                (1, Some(mw)) => (mw - width) / 2.0,
                (2, Some(mw)) => mw - width,
                _ => 0.0,
            };
            let base = baseline0 + li as f32 * line_h;
            for (rx, r) in runs {
                out.runs.push((rx + dx.max(0.0), base, r));
            }
            for m in marks {
                // (not under the space a line ends with, nor past where it was cut)
                let w = m.width.min(width - m.x);
                if w > 0.0 {
                    let dx = dx.max(0.0);
                    out.lines.push(Mark { x: m.x + dx, y: base + m.y, width: w, line: m.line.map(|_| [dx, dx + width]), ..m });
                }
            }
            out.width = out.width.max(width);
        }
        out.height = nlines as f32 * line_h;
        out
    }

    /// the ink box of an icon (x0, y0, x1, y1 relative to its origin and baseline, y
    /// down), so it can be centred by what's drawn rather than by its advance
    /// (`family`: None is "icons", or what's used instead of it)
    pub fn icon(&mut self, family: Option<&str>, name: &str, size: f32) -> Option<(Run, [f32; 4], f32)> {
        let other = self.instead.as_ref().and_then(|i| i.2.clone()).filter(|f| family.is_none() && self.families.contains_key(f));
        // (an icon that family doesn't have is as it always is)
        other.and_then(|f| self.icon_of(&f, name, size)).or_else(|| self.icon_of(family.unwrap_or("icons"), name, size))
    }

    fn icon_of(&mut self, family: &str, name: &str, size: f32) -> Option<(Run, [f32; 4], f32)> {
        let face = self.face(Some(family), 400)?;
        let size = self.fitted(face, size);
        // icon fonts map names to glyphs by ligature ("play_arrow"), or by a single character
        let shaped = self.shape(name, face, size, false);
        let run = shaped.runs.first()?.clone();
        if run.glyphs.len() != 1 {
            return None;
        }
        let gid = run.glyphs[0].id;
        let key = (face, gid);
        if !self.ink.contains_key(&key) {
            let f = &self.faces[face];
            let b = FontRef::from_index((*f.bytes).as_ref(), f.index).ok().and_then(|fr| {
                let outlines = fr.outline_glyphs();
                let g = outlines.get(skrifa::GlyphId::new(gid))?;
                let mut pen = skrifa::outline::pen::ControlBoundsPen::new();
                g.draw(skrifa::instance::Size::unscaled(), &mut pen).ok()?;
                let bb = pen.bounding_box()?;
                Some([bb.x_min / f.upem, -bb.y_max / f.upem, bb.x_max / f.upem, -bb.y_min / f.upem])
            });
            self.ink.insert(key, b);
        }
        let ink = self.ink[&key]?;
        Some((run, [ink[0] * size, ink[1] * size, ink[2] * size, ink[3] * size], shaped.width))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_shows_stays_kept() {
        let mut k = Kept::new(10);
        for i in 0..100 {
            k.put(i, i);
            // (0 is used all along)
            assert_eq!(k.get(&0), Some(0));
            assert!(k.new.len() + k.old.len() <= 20);
        }
        assert_eq!((k.get(&99), k.get(&50)), (Some(99), None));
    }

    #[test]
    fn places_for_a_caret() {
        let mut f = Fonts::new();
        f.add("Inter", concat!(env!("CARGO_MANIFEST_DIR"), "/src/ui/test_font/Inter-Regular.ttf"), 400, true, 0.0).unwrap();
        let st = TextStyle { family: None, size: 20.0, weight: 400, line_height: 1.25, wrap: false, max_lines: 0, ellipsis: false, glide: Glide::No, tabular: false, align: 0, strike: false };
        // (an accent of its own belongs to its letter)
        let s = "fi e\u{301}t";
        let l = f.line(s, &st);
        assert_eq!(l.stops.iter().map(|s| s.0).collect::<Vec<_>>(), vec![0, 1, 2, 3, 6, 7]);
        assert!(l.stops.windows(2).all(|w| w[0].1 < w[1].1), "{:?}", l.stops);
        assert_eq!(l.stops[0].1, 0.0);
        assert_eq!(l.stops.last().unwrap().1, l.laid.width);
        assert!(l.tall[0] >= 0.0 && l.tall[1] <= 25.0 && l.laid.height == 25.0);
        assert_eq!(f.line("", &st).stops, vec![(0, 0.0)]);
    }

    #[test]
    fn rows_to_type_in() {
        let mut f = Fonts::new();
        f.add("Inter", concat!(env!("CARGO_MANIFEST_DIR"), "/src/ui/test_font/Inter-Regular.ttf"), 400, true, 0.0).unwrap();
        let mut st = TextStyle { family: None, size: 20.0, weight: 400, line_height: 1.25, wrap: false, max_lines: 0, ellipsis: false, glide: Glide::No, tabular: false, align: 0, strike: false };
        let s = "one two three\n\nfour\n";
        let w = f.line("one two", &st).laid.width;
        let at = |r: &Rows| r.rows.iter().map(|r| (r.stops[0].0, r.stops.last().unwrap().0, r.wrapped)).collect::<Vec<_>>();
        // (a space may stand out at the end of a row)
        let r = f.rows(s, &st, w);
        assert_eq!(at(&r), vec![(0, 8, true), (8, 13, false), (14, 14, false), (15, 19, false), (20, 20, false)]);
        assert_eq!((r.laid.height, r.rows[4].y), (125.0, 100.0));
        assert_eq!(at(&f.rows("one", &st, 1000.0)), vec![(0, 3, false)]);
        assert_eq!(at(&f.rows("", &st, 1000.0)), vec![(0, 0, false)]);
        // a word that's too long is cut, and something always fits
        let r = f.rows("wonderfully", &st, w);
        assert!(r.rows.len() == 2 && r.rows[0].wrapped && r.laid.width <= w + 0.5, "{:?}", at(&r));
        assert_eq!(f.rows("abc", &st, 0.0).rows.len(), 3);
        st.align = 2;
        let r = f.rows("one two three", &st, 300.0);
        assert!((r.rows[0].stops.last().unwrap().1 - 300.0).abs() < 0.01);
    }

    #[test]
    fn dots_follow_the_word() {
        let mut f = Fonts::new();
        f.add("Inter", concat!(env!("CARGO_MANIFEST_DIR"), "/src/ui/test_font/Inter-Regular.ttf"), 400, true, 0.0).unwrap();
        let mut st = TextStyle { family: None, size: 20.0, weight: 400, line_height: 1.25, wrap: false, max_lines: 0, ellipsis: false, glide: Glide::No, tabular: false, align: 0, strike: false };
        let span = |t: &str| vec![Span { text: t.into(), family: None, weight: 0, size: None, color: None, opacity: 1.0, underline: None, strike: None }];
        let (words, dots) = (f.layout(&span("some words"), &st, None).width, f.layout(&span("…"), &st, None).width);
        st.ellipsis = true;
        // cut right after a word, by its line and by how much there is: no space in between
        assert!((f.layout(&span("some words more"), &st, Some(words + dots + 6.0)).width - words - dots).abs() < 0.01);
        (st.wrap, st.max_lines) = (true, 1);
        assert!((f.layout(&span("some words wonderfully"), &st, Some(words + dots + 6.0)).width - words - dots).abs() < 0.01);
    }
}

#[cfg(test)]
mod echo {
    #[test]
    fn dark_letters_have_no_echo() {
        let e = super::Echo { x: 1.0, y: 1.0, color: [0.0, 0.0, 0.0, 0.5] };
        assert_eq!(e.under([1.0, 1.0, 0.0, 0.6]), Some([0.0, 0.0, 0.0, 0.3]));
        assert_eq!(e.under([0.25, 0.25, 0.25, 1.0]), None);
    }
}
