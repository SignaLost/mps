//! The interface plugins build: a tree of elements (boxes, text, icons) per window,
//! laid out with flexbox (taffy), with hover and pressed states and animated visual
//! properties. It lives on the plugin host's thread; each change produces a new
//! display list for the interface layer, which runs the animations at the screen's
//! rate on its own.
//!
//! Sizes are interface units: logical pixels at `shell.ui.scale` 1.

pub mod draw;
mod fontconfig;
pub mod input;
pub mod layout;
pub mod look;
pub mod slot;
pub mod text;

use draw::shader;
use input::edit;
use layout::popup;
use look::anim::{self, Anim, Motion};
use look::{moves, size};
use smithay_client_toolkit::seat::pointer::CursorIcon;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use taffy::prelude::*;
use taffy::Overflow;
use text::{Fonts, Span, TextLayout, TextStyle};
use vello_common::kurbo::BezPath;
pub use draw::display::{Blend, FRAME, Frame, Ink, Item, ResolvedGradient, ResolvedStroke};
pub use draw::picture::{decode, decode_at_most, decode_image, Fit, Pixels, Source, Sprite};
pub use input::focus::{FocusKeys, Way};
pub use input::typing::TextInput;
pub use layout::layers::{Layer, SUBS};
pub use layout::scroll::{scroll_at, SCROLL_STEP, Scroll};
pub use layout::Reach;
pub use look::color::{parse_hex, to_hex, ColorSpec, Palette, Tone};
pub use look::{Animated, FillSpec, GradientKind, GradientSpec, ShadowSpec, StrokeSpec, Transitions, VISUAL, Visual};

/// straight (not premultiplied) sRGB colour, 0..1
pub type Rgba = [f32; 4];

pub type Id = u32;

/// a map by element id. Ids are small numbers mps hands out, so they need no protection against
/// collisions on purpose: FxHash's multiply instead of std's SipHash (layouts look up every element)
pub type IdMap<V> = HashMap<Id, V, std::hash::BuildHasherDefault<IdHasher>>;

#[derive(Default, Clone, Copy)]
pub struct IdHasher(u64);

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.write_u64(*b as u64);
        }
    }
    fn write_u32(&mut self, n: u32) {
        self.write_u64(n as u64);
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

// (one in each element, among far more; boxing Shader's would cost a pointer chase at every use)
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
pub enum Kind {
    Box,
    Text { spans: Vec<Span>, style: TextStyle, laid: Arc<TextLayout> },
    /// `tight`: as wide as what's drawn, not `size`
    Icon { family: Option<String>, name: String, size: f32, tight: bool, drawn: Option<Arc<(text::Run, [f32; 4])>> },
    Image {
        /// what the plugin gave (a file or an address), for reading back
        source: Option<Source>,
        pixels: Option<Arc<Pixels>>,
        fit: Fit,
        /// where the picture sits when it doesn't fill the box (fractions)
        align: [f32; 2],
        /// which part of it, and how it's drawn
        sprite: Sprite,
        /// counts loads, so a late answer for an older source is ignored
        generation: u64,
        /// the load whose picture shows, or the first whose picture may: frames of one file come
        /// in their order, and one that's late is better than none while a seek bar is dragged
        welcome: u64,
    },
    Shape {
        path: Arc<BezPath>,
        /// the path's own coordinates: x, y, width, height
        view_box: [f32; 4],
        stroke: Option<StrokeSpec>,
        /// while morphing: the path it comes from, and how far along it is (0 to 1)
        morph: Option<(Arc<BezPath>, Anim<f32>)>,
    },
    /// a plugin's WGSL, drawn into the content box (see draw/shader.rs)
    Shader {
        program: Option<Arc<shader::Program>>,
        /// the file it came from, for reading back
        source: Option<String>,
        /// `Params` by member name
        values: std::collections::BTreeMap<String, shader::ParamVal>,
        /// while params move: where they come from, and how far along (0 to 1)
        from: Option<(Arc<Vec<u32>>, Anim<f32>)>,
        inputs: [Option<Arc<Pixels>>; shader::INPUTS],
        input_sources: [Option<Source>; shader::INPUTS],
        /// counts input loads, so a late answer for older inputs is ignored
        generation: u64,
        running: bool,
        /// seconds run before, and since when it's been running
        clock: (f64, Option<Instant>),
        /// loop iterations per pixel (see shader::add_loop_budget)
        budget: u32,
        /// turned off by mps (too slow, or the card reset under it), and why
        stopped: Option<String>,
        /// reads what's drawn under it (`backdrop`), and how much of it
        backdrop: Option<Behind>,
        /// draws its own box and children into `content`, shown only through the shader
        filter: bool,
        /// layers it reads, as layer0 to layer3
        layers: Vec<String>,
    },
    /// text that's typed into (see input/edit.rs)
    Input(Box<edit::Input>),
}

/// what a shader reads of its backdrop: how far outside its box, in units, and whether it needs it as sharp as it is
/// (if not, it's half as large). `soft`: it wants one softened by a Gaussian of that deviation, too (0: it doesn't)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Behind {
    pub reach: f32,
    pub sharp: bool,
    pub soft: f32,
}
impl Default for Behind {
    fn default() -> Self {
        Behind { reach: f32::INFINITY, sharp: true, soft: 0.0 }
    }
}

/// a property that goes from step to step, once or over and over (`animate` with steps or a `loop`)
pub struct Loop {
    pub id: u64,
    pub key: String,
    pub steps: Vec<LoopStep>,
    /// 0: for ever
    pub times: u32,
    /// it ends where the element belongs, rather than going round (it does so with less motion too)
    pub once: bool,
    pub since: Instant,
    pub ends: Option<Instant>,
}

pub struct LoopStep {
    /// where to (None: the element's own value)
    pub target: Option<Visual>,
    pub motion: Option<Motion>,
    pub pace: anim::Pace,
}

/// the looks an element was given, and those that styles gave it instead
#[derive(Default)]
pub struct Own {
    pub given: HashMap<String, crate::mpv::PVal>,
    pub styled: Vec<(String, crate::mpv::PVal)>,
    /// those that a style works out from what was given
    pub live: Vec<String>,
    /// how to go there, for what its plugin animates
    pub moving: Vec<(String, Option<Motion>)>,
    /// it wasn't shown yet
    pub new: bool,
}

/// sounds of its own for an element (host/api/sounds.rs)
#[derive(Debug, PartialEq)]
pub enum Cues {
    /// none
    Silent,
    /// for these events another's sound, by its name, or none
    Own(Vec<(&'static str, Option<String>)>),
}

pub struct Elem {
    pub kind: Kind,
    pub node: NodeId,
    pub parent: Option<Id>,
    pub children: Vec<Id>,
    /// the plugin that made it (None: a window's root)
    pub owner: Option<usize>,
    pub name: Option<String>,
    /// what it was given, under its styles (one with a name: see host/api/ui/styles.rs)
    pub own: Option<Box<Own>>,
    pub style: Style,
    pub base: Visual,
    pub hover: Visual,
    pub focused: Visual,
    pub pressed: Visual,
    pub transitions: Transitions,
    /// the properties that go round (`animate` with `loop`)
    pub loops: Vec<Loop>,
    /// what's put in it comes in one after another
    pub stagger: Option<moves::Stagger>,
    /// when it began to come in (its `from`), until it's in a box
    came: Option<Instant>,
    /// it lies over this element (see look/moves.rs)
    over: Option<Id>,
    /// the box it was in when it was last laid out
    placed_in: Option<Id>,
    /// text too long for its box: how far along it is, and how far it could go
    gliding: Option<Box<(Anim<[f32; 4]>, f32)>>,
    /// it's on its way out, and removed once it has arrived
    pub leaving: bool,
    pub fps: f32,
    /// (shared with the pictures it's in: made anew only when something in it changes, see
    /// `update_visual`)
    pub anim: Arc<Animated>,
    pub border: f32,
    pub clip: bool,
    pub scroll: Option<Box<Scroll>>,
    /// the point it scales and rotates about, as fractions of its box
    pub origin: [f32; 2],
    pub blend: Option<Blend>,
    /// edges that fade out: top, right, bottom, left, in units
    pub fade: [f32; 4],
    /// text outline: width and colour
    pub outline: Option<(f32, ColorSpec)>,
    /// blurs what's under its box by this radius (units; 0: none): frosted glass
    pub backdrop_blur: f32,
    /// subtitles make room for it while it shows
    pub push_subs: bool,
    /// the gradient fill in effect (from base, hover and pressed)
    pub gradient: Option<GradientSpec>,
    pub visible: bool,
    /// Some(false): it and what's in it let the pointer through; Some(true): it takes
    /// the pointer even with no handlers; None: it does when it has handlers or states
    pub interactive: Option<bool>,
    pub handlers: u32,
    /// the keyboard's focus can be on it
    pub focusable: bool,
    /// the keys that move the focus among what's in it
    pub focus_keys: FocusKeys,
    /// what had the focus in it last
    last_focus: Option<Id>,
    /// the pointer's shape over it
    pub cursor: Option<CursorIcon>,
    /// other sounds than usual for what happens to it, and to what's in it (host/api/sounds.rs)
    pub cues: Option<Box<Cues>>,
    /// it's a popup (see layout/popup.rs)
    pub popup: Option<Box<popup::Popup>>,
    pub is_focused: bool,
    pub is_hovered: bool,
    pub is_pressed: bool,
    /// where layout put it: x, y relative to the parent, and its size
    pub local: [f32; 4],
    pub content: [f32; 4],
    /// the width and height it's to have, and those its state asks for instead of its own
    aimed: [Dimension; 2],
    state_size: [Option<Dimension>; 2],
    /// those that are on their way (see look/size.rs)
    sizing: [Option<size::Sizing>; 2],
    /// the insets it's to have (left, right, top, bottom), and those on their way
    aimed_inset: [LengthPercentageAuto; 4],
    placing: Option<Box<[Option<size::Sizing>; 4]>>,
    /// the size it keeps while the box it's in folds or unfolds
    held: [Option<f32>; 2],
    /// `local` once every size has arrived (while any is on its way)
    rest: [f32; 4],
    /// the last layout had it in the window, so `local` has its size
    sized: bool,
    /// its text or icon has to be laid out again; the width that was done for
    stale: bool,
    laid_for: Option<f32>,
    /// see `Reach` (from the last `publish`)
    pub reach: Reach,
    pub scope: Option<Box<Scope>>,
    /// the colours around it, when its looks were last worked out
    tint: Theme,
    /// layout properties as the plugin gave them (to read them back)
    pub raw: HashMap<String, crate::mpv::PVal>,
}

/// the colours by name
pub type Theme = Arc<Palette>;

/// an element's own colours, for it and everything in it
pub struct Scope {
    pub given: Vec<(String, ColorSpec)>,
    /// with those around it
    all: Theme,
    /// `all` is still what the element had before
    new: bool,
}

/// a picture drawn instead of an icon, what part of it, and the icon size from which it is (each has the largest first)
pub type IconPicture = (Arc<Pixels>, Sprite, f32);

/// what changed and what the pointer is over (from the last hit test)
pub struct Ui {
    pub fonts: Fonts,
    tree: TaffyTree<Id>,
    /// (each on its own: a map of anything this large keeps room for twice the most there were)
    pub elems: IdMap<Box<Elem>>,
    /// the boxes that scroll (some may be gone)
    scrollers: std::collections::BTreeSet<Id>,
    /// what's on its way to another size (see look/size.rs)
    sizers: std::collections::BTreeSet<Id>,
    /// these sizes are due again, though nothing else changed
    sizes_due: bool,
    /// absolutely placed boxes whose style changed, when nothing else did
    placed: Vec<Id>,
    /// the frame they were last worked out for, and when that was
    step_at: Instant,
    stepped: Instant,
    /// a layout is being made as if they had arrived
    bare: bool,
    /// a plugin wants to hear of every frame
    pub frames: bool,
    next: Id,
    pub root: Id,
    pub theme: Theme,
    /// until when colours are on their way (`Palette`), the corners included
    pub(in crate::ui) glides_until: Option<Instant>,
    /// how round corners are in the whole interface (shell.ui.corners): 1 as they're made
    pub(in crate::ui) corners: Anim<f32>,
    /// the elements with colours of their own (some may be gone)
    themed: std::collections::BTreeSet<Id>,
    /// shell.ui.scale where the interface is drawn and laid out now, and where it's going
    /// (`scaling`: on its way, see `set_scale`)
    pub scale: f32,
    pub scale_to: f32,
    density: f32,
    scaling: Option<Anim<f32>>,
    /// the window's size in logical pixels
    pub window: (f32, f32),
    layout_dirty: bool,
    paint_dirty: bool,
    /// every element's `reach` goes by things as they are now (see `fresh_reach`)
    reach_fresh: bool,
    pub hovered: Vec<Id>,
    pub pressed: Vec<Id>,
    /// what has the keyboard's focus, and its parents (innermost first)
    pub focus: Vec<Id>,
    /// the last key or button pressed was a key: a focus given now came by key
    pub by_key: bool,
    /// how what has the focus got it
    focus_by_key: bool,
    /// only a focus that came by key is seen (shell.ui.focus_shows)
    focus_shows_keys: bool,
    /// who got it (true) or lost it since the host last looked
    pub focus_news: Vec<(Id, bool)>,
    /// the open popups, in the order they were opened
    pub popups: Vec<Id>,
    /// every element that's a popup, open or closed
    popup_elems: Vec<Id>,
    /// every element that lies over another, and every text that glides when it's too long
    overs: Vec<Id>,
    gliders: Vec<Id>,
    /// the window and the scale at the last layout
    laid_in: (f32, f32, f32),
    /// those closed by the user or by mps since the host last looked, and why
    pub popup_news: Vec<(Id, &'static str)>,
    /// popups that opened (true) or closed, for their sounds
    pub popup_cues: Vec<(Id, bool)>,
    /// the window has the keyboard
    active: bool,
    /// pictures that are drawn instead of some icons, by the icon's name, and whose they are: the last plugin's counts
    pub icon_pictures: Vec<(usize, HashMap<String, Vec<IconPicture>>)>,
    /// what other plugins can put elements in (see slot.rs)
    pub slots: Vec<slot::Slot>,
    /// render layers, bottom to top (`video` and the two for subtitles are mps's own)
    pub layers: Vec<Layer>,
    /// what's under the video when layers go below it (mpv's background colour, which mpv
    /// then leaves to mps: its own bars are drawn see-through)
    pub below_background: Option<Rgba>,
    /// what neither mpv nor the interface draws shows what's behind the window
    pub transparent: bool,
    /// mpv's own background colour, kept while mps paints it instead
    pub mpv_background: Option<Rgba>,
}

fn default_style() -> Style {
    Style { position: Position::Relative, ..Default::default() }
}

impl Ui {
    pub fn new() -> Ui {
        let mut tree = TaffyTree::new();
        // (see `rounded`)
        tree.disable_rounding();
        let root_style = Style { position: Position::Relative, size: Size { width: Dimension::percent(1.0), height: Dimension::percent(1.0) }, ..Default::default() };
        let node = tree.new_leaf_with_context(root_style.clone(), 1).unwrap();
        let mut ui = Ui {
            fonts: Fonts::new(),
            tree,
            elems: IdMap::default(),
            scrollers: Default::default(),
            sizers: Default::default(),
            sizes_due: false,
            placed: vec![],
            step_at: Instant::now(),
            stepped: Instant::now(),
            frames: false,
            bare: false,
            next: 2,
            root: 1,
            theme: Default::default(),
            themed: Default::default(),
            glides_until: None,
            corners: Anim::still(1.0),
            scale: 1.0,
            scale_to: 1.0,
            density: 1.0,
            scaling: None,
            window: (960.0, 540.0),
            layout_dirty: true,
            paint_dirty: true,
            reach_fresh: false,
            hovered: vec![],
            pressed: vec![],
            focus: vec![],
            by_key: false,
            focus_by_key: false,
            focus_shows_keys: false,
            focus_news: vec![],
            popups: vec![],
            popup_elems: vec![],
            overs: vec![],
            gliders: vec![],
            laid_in: (0.0, 0.0, 0.0),
            popup_news: vec![],
            popup_cues: vec![],
            active: false,
            icon_pictures: vec![],
            slots: vec![],
            layers: vec![
                Layer { name: "video".into(), owner: None, root: None, stuck: None },
                Layer { name: SUBS[0].into(), owner: None, root: None, stuck: None },
                Layer { name: SUBS[1].into(), owner: None, root: None, stuck: None },
            ],
            below_background: None,
            transparent: false,
            mpv_background: None,
        };
        ui.set_theme(vec![("text".into(), [1.0; 4])], None);
        let e = ui.blank(Kind::Box, node, None, root_style);
        ui.elems.insert(1, Box::new(e));
        ui
    }

    fn blank_look(&self) -> Animated {
        Animated {
            opacity: Anim::still(1.0),
            fill: Anim::still([0.0; 4]),
            border_color: Anim::still([0.0; 4]),
            // (none yet, while the first are set)
            color: self.theme.get("text").map_or(Anim::still([1.0; 4]), |_| self.theme.tone(&ColorSpec::Theme("text".into(), 1.0), Instant::now()).anim()),
            radius: Anim::still([0.0; 4]),
            offset_x: Anim::still(0.0),
            offset_y: Anim::still(0.0),
            scale: Anim::still([1.0, 1.0, 0.0, 0.0]),
            rotate: Anim::still(0.0),
            underline: Anim::still(0.0),
            shadow: Anim::still([0.0; 4]),
            shadow_color: Anim::still([0.0; 4]),
            blur: Anim::still([0.0; 4]),
            drop: Anim::still([0.0; 4]),
            drop_color: Anim::still([0.0; 4]),
            place: Anim::still([0.0; 4]),
        }
    }

    fn blank(&self, kind: Kind, node: NodeId, owner: Option<usize>, style: Style) -> Elem {
        Elem {
            kind,
            node,
            parent: None,
            children: vec![],
            owner,
            name: None,
            own: None,
            style,
            base: Visual::default(),
            hover: Visual::default(),
            focused: Visual::default(),
            pressed: Visual::default(),
            transitions: Transitions::default(),
            loops: vec![],
            stagger: None,
            came: None,
            over: None,
            placed_in: None,
            gliding: None,
            leaving: false,
            fps: 0.0,
            anim: Arc::new(self.blank_look()),
            border: 0.0,
            clip: false,
            scroll: None,
            origin: [0.5, 0.5],
            blend: None,
            fade: [0.0; 4],
            outline: None,
            backdrop_blur: 0.0,
            push_subs: false,
            gradient: None,
            visible: true,
            interactive: None,
            handlers: 0,
            focusable: false,
            focus_keys: FocusKeys::default(),
            last_focus: None,
            cursor: None,
            cues: None,
            popup: None,
            aimed: [Dimension::auto(); 2],
            state_size: [None; 2],
            sizing: [None, None],
            aimed_inset: [LengthPercentageAuto::auto(); 4],
            placing: None,
            held: [None; 2],
            rest: [0.0; 4],
            sized: false,
            stale: true,
            laid_for: None,
            is_focused: false,
            is_hovered: false,
            is_pressed: false,
            local: [0.0; 4],
            content: [0.0; 4],
            reach: None,
            scope: None,
            tint: self.theme.clone(),
            raw: HashMap::new(),
        }
    }

    pub fn create(&mut self, kind: Kind, owner: usize) -> Id {
        let id = self.next;
        self.next += 1;
        let style = default_style();
        let node = self.tree.new_leaf_with_context(style.clone(), id).unwrap();
        let e = self.blank(kind, node, Some(owner), style);
        self.elems.insert(id, Box::new(e));
        self.update_visual(id, true);
        id
    }

    /// the id the next new element gets
    pub fn next_id(&self) -> Id {
        self.next
    }

    /// (each has a size below which the icon itself is drawn)
    pub fn icon_picture(&self, name: &str, size: f32) -> Option<&IconPicture> {
        self.icon_pictures.last()?.1.get(name)?.iter().find(|p| size >= p.2)
    }

    /// fonts changed: every text and icon is measured again
    pub fn relayout_text(&mut self) {
        let ids: Vec<Id> = self.elems.iter().filter(|(_, e)| !matches!(e.kind, Kind::Box)).map(|(i, _)| *i).collect();
        for i in ids {
            self.content_changed(i);
        }
    }

    pub fn exists(&self, id: Id) -> bool {
        self.elems.contains_key(&id)
    }

    pub fn dirty_layout(&mut self) {
        self.layout_dirty = true;
        self.dirty_paint();
    }
    pub fn dirty_paint(&mut self) {
        self.paint_dirty = true;
        self.reach_fresh = false;
    }
    /// a layout is due, and the picture changes only if that moves something (`take_layout`)
    fn dirty_size(&mut self) {
        self.layout_dirty = true;
    }

    /// a text or icon's size depends on its content: taffy measures it again
    pub fn content_changed(&mut self, id: Id) {
        if let Some(e) = self.elems.get_mut(&id) {
            let _ = self.tree.mark_dirty(e.node);
            e.stale = true;
        }
        self.dirty_layout();
    }

    pub fn set_style(&mut self, id: Id, f: impl FnOnce(&mut Style)) {
        let Some(e) = self.elems.get_mut(&id) else { return };
        let was = e.style.clone();
        f(&mut e.style);
        if !e.visible {
            e.style.display = Display::None;
        } else if e.style.display == Display::None {
            e.style.display = Display::Flex;
        }
        let mut changed = e.style != was;
        let scrolls = e.scroll.is_some();
        changed |= self.aim_size(id, false);
        changed |= self.aim_insets(id);
        changed |= self.give_style(id);
        if scrolls {
            // (its direction may have changed, which is what its children's shrinking goes by)
            for c in self.elems[&id].children.clone() {
                changed |= self.give_style(c);
            }
        }
        // (the same value again changes nothing; an absolutely placed box changes nothing
        // outside itself, see `only_placed`)
        let e = &self.elems[&id];
        let placed = |s: &Style| s.position == Position::Absolute && s.display != Display::None;
        if changed && placed(&was) && placed(&e.style) && e.popup.is_none() && !self.layout_dirty {
            if !self.placed.contains(&id) {
                self.placed.push(id);
            }
        } else if changed {
            self.dirty_size();
        }
    }

    /// gives taffy an element's style. What's in a scrolling box keeps its size along the
    /// way it scrolls, instead of being squeezed to fit, unless its `shrink` was set.
    /// (whether taffy has a new style now)
    fn give_style(&mut self, id: Id) -> bool {
        let Some(e) = self.elems.get(&id) else { return false };
        let mut st = e.style.clone();
        if e.clip && e.scroll.is_none() {
            // (what's cut off is nothing to scroll to)
            st.overflow = taffy::Point { x: Overflow::Clip, y: Overflow::Clip };
        }
        if let Some(p) = e.parent.and_then(|p| self.elems.get(&p)) {
            if let Some(s) = &p.scroll {
                let along = matches!(p.style.flex_direction, FlexDirection::Column | FlexDirection::ColumnReverse) as usize;
                if s.axes[along] && !e.raw.contains_key("shrink") {
                    st.flex_shrink = 0.0;
                }
            }
        }
        self.sizing_style(id, &mut st);
        if let Some(p) = &e.popup {
            st.position = Position::Absolute;
            let [w, h] = self.popup_room(p);
            for (d, room) in [(&mut st.max_size.width, w), (&mut st.max_size.height, h)] {
                if d.resolve_to_option(room + 2.0 * p.edge_gap, |_, _| 0.0).is_none_or(|l| l > room) {
                    *d = LengthPercentageAuto::length(room);
                }
            }
        }
        // (what stays as it is needn't be laid out again)
        if self.tree.style(e.node).is_ok_and(|s| *s == st) {
            return false;
        }
        let _ = self.tree.set_style(e.node, st);
        true
    }

    /// in a window and not hidden (layout gives anything else no size)
    fn laid_out(&self, mut id: Id) -> bool {
        loop {
            let Some(e) = self.elems.get(&id) else { return false };
            if !e.visible {
                return false;
            }
            match e.parent {
                Some(p) => id = p,
                None => return id == self.root,
            }
        }
    }

    pub fn set_visible(&mut self, id: Id, v: bool) {
        if let Some(e) = self.elems.get_mut(&id) {
            e.visible = v;
        }
        self.set_style(id, |_| {});
        self.dirty_paint();
    }

    /// puts `child` into `parent` at `index` (the end if None), taking it out of where it was
    pub fn adopt(&mut self, parent: Id, child: Id, index: Option<usize>) -> Result<(), String> {
        if parent == child || self.is_inside(parent, child) {
            return Err("an element can't go inside itself".into());
        }
        if !self.elems.contains_key(&child) {
            return Err("that element was removed".into());
        }
        if child == self.root {
            return Err("a window's root can't be moved".into());
        }
        if self.is_layer_root(child) {
            return Err("a layer's root can't be moved".into());
        }
        let is_popup = self.elems.get(&child).is_some_and(|e| e.popup.is_some());
        if is_popup && !self.is_layer_root(parent) {
            return Err("a popup goes in a layer, not in an element (at = element puts it beside one)".into());
        }
        self.leave_slots(child, Some(parent));
        self.detach(child);
        // (popups stay last: they're drawn over the rest)
        let last = if is_popup { usize::MAX } else { self.elems.get(&parent).map_or(0, |p| p.children.iter().filter(|c| self.elems.get(c).is_none_or(|e| e.popup.is_none())).count()) };
        let p = self.elems.get_mut(&parent).ok_or("that parent was removed")?;
        let i = index.unwrap_or(p.children.len()).min(p.children.len()).min(last);
        p.children.insert(i, child);
        self.arrange_slot(parent);
        self.relink(parent);
        self.elems.get_mut(&child).unwrap().parent = Some(parent);
        if !Arc::ptr_eq(&self.around(child), &self.elems[&child].tint) {
            self.recolour(child, None);
        }
        self.give_style(child);
        self.take_turn(child);
        self.dirty_layout();
        Ok(())
    }

    /// gives taffy an element's children again
    pub fn relink(&mut self, id: Id) {
        let Some(p) = self.elems.get(&id) else { return };
        let nodes: Vec<NodeId> = p.children.iter().filter_map(|c| self.elems.get(c).map(|e| e.node)).collect();
        let _ = self.tree.set_children(p.node, &nodes);
    }

    fn is_inside(&self, mut id: Id, ancestor: Id) -> bool {
        while let Some(p) = self.elems.get(&id).and_then(|e| e.parent) {
            if p == ancestor {
                return true;
            }
            id = p;
        }
        false
    }

    /// takes an element out of the tree (it stays, undrawn, until it's put back)
    pub fn detach(&mut self, child: Id) {
        let Some(old) = self.elems.get(&child).and_then(|e| e.parent) else { return };
        if let Some(p) = self.elems.get_mut(&old) {
            p.children.retain(|c| *c != child);
            self.relink(old);
        }
        self.elems.get_mut(&child).unwrap().parent = None;
        self.dirty_layout();
    }

    /// removes an element and everything in it; returns their ids
    pub fn remove(&mut self, id: Id) -> Vec<Id> {
        if id == self.root || self.is_layer_root(id) || !self.elems.contains_key(&id) {
            return vec![];
        }
        self.close_popup(id, None);
        self.save_slots(id);
        self.detach(id);
        let mut gone = vec![];
        let mut stack = vec![id];
        while let Some(i) = stack.pop() {
            if let Some(e) = self.elems.remove(&i) {
                let _ = self.tree.remove(e.node);
                self.themed.remove(&i);
                stack.extend(e.children);
                gone.push(i);
            }
        }
        self.hovered.retain(|h| !gone.contains(h));
        self.pressed.retain(|h| !gone.contains(h));
        self.popup_elems.retain(|h| !gone.contains(h));
        self.overs.retain(|h| !gone.contains(h));
        self.gliders.retain(|h| !gone.contains(h));
        self.clean_slots();
        self.dirty_layout();
        gone
    }

    /// removes what a plugin made (when it stops)
    pub fn remove_owned_by(&mut self, plugin: usize) {
        let ids: Vec<Id> = self.elems.iter().filter(|(_, e)| e.owner == Some(plugin)).map(|(i, _)| *i).collect();
        for i in ids {
            self.remove(i);
        }
        self.remove_slots_of(plugin);
    }

    /// works out the element's visual values from its base, hover, focused and pressed sets, and
    /// moves its animations there (`instant`: no transition)
    pub fn update_visual(&mut self, id: Id, instant: bool) {
        self.recolour_visual(id, instant, None);
    }

    /// the same after a change of the colours by name, which `moves` them all together
    fn recolour_visual(&mut self, id: Id, instant: bool, moves: crate::ui::look::color::Moves) {
        let now = Instant::now();
        let around = self.around(id);
        let shows_focus = self.shows_focus(id);
        let Some(e) = self.elems.get_mut(&id) else { return };
        e.tint = around.clone();
        let theme = &*e.scope.as_ref().map_or(around, |s| s.all.clone());
        let mut v = e.base.clone();
        if e.is_hovered {
            v.over(&e.hover);
        }
        if shows_focus {
            v.over(&e.focused);
        }
        if e.is_pressed {
            v.over(&e.pressed);
        }
        if let Some(p) = e.popup.as_ref().filter(|p| !p.open) {
            v.over(&p.closed);
            v.opacity = Some(0.0);
        }
        let text_default = ColorSpec::Theme("text".into(), 1.0);
        let tr = &e.transitions;
        let motion = |p: &str| if instant { None } else { tr.get(p) };
        let fps = e.fps;
        e.loops.retain(|l| l.ends.is_none_or(|t| now < t));
        // (with less motion nothing goes round: the values stay where they'd be without it)
        let round = tr.amount().loops();
        let loops = &e.loops;
        // (each property's value, worked out from these looks; one that goes round does so
        // between that and its target)
        // (on a copy: the shared one is replaced only if something in it changed)
        let mut anim = (*e.anim).clone();
        let mut changed = false;
        macro_rules! go {
            ($f:ident, $p:expr, |$v:ident| $val:expr) => { go!($f, $p, |$v| $val, motion($p), now) };
            ($f:ident, $p:expr, |$v:ident| $val:expr, $motion:expr, $now:expr) => {{
                let a = &mut anim.$f;
                a.fps = fps;
                let val = |$v: &Visual| $val;
                let to = val(&v);
                match loops.iter().find(|l| l.key == $p && (l.once || round)) {
                    Some(l) => {
                        let stops = l.steps.iter().map(|s| {
                            let to = s.target.as_ref().map_or(to, |t| {
                                let mut w = v.clone();
                                w.over(t);
                                val(&w)
                            });
                            anim::Stop { to, motion: s.motion, pace: s.pace }
                        });
                        let r = anim::Round { begin: to, rest: to, stops: stops.collect(), times: l.times };
                        match &a.round {
                            Some(was) if a.start == l.since => {
                                if **was != r {
                                    a.to = r.stops[0].to;
                                    a.round = Some(Arc::new(r));
                                }
                            }
                            _ => a.go_round(r, l.since, now),
                        }
                    }
                    None => a.retarget(to, $motion, $now),
                }
                changed |= !a.same(&e.anim.$f);
            }};
        }
        // (a colour goes with the others, and one that's there at once goes on as its name does)
        macro_rules! hue {
            ($f:ident, $p:expr, |$v:ident| $spec:expr, $none:expr) => {{
                let (how, at) = match moves {
                    Some((m, t)) if !instant => (Some(m), t),
                    _ => (motion($p), now),
                };
                let spec = |$v: &Visual| -> Option<ColorSpec> { $spec };
                go!($f, $p, |v| spec(v).map_or($none, |c| c.resolve(theme)), how, at);
                let a = &mut anim.$f;
                if how.is_none() && a.round.is_none() && a.to != e.anim.$f.to {
                    if let Some(t @ Tone::Moves(..)) = spec(&v).map(|c| theme.tone(&c, now)) {
                        *a = Anim { fps, ..t.anim() };
                    }
                }
            }};
        }
        go!(opacity, "opacity", |v| v.opacity.unwrap_or(1.0).clamp(0.0, 1.0));
        hue!(fill, "fill", |v| match &v.fill {
            Some(FillSpec::Color(c)) => Some(c.clone()),
            _ => None,
        }, [0.0; 4]);
        hue!(border_color, "border_color", |v| v.border_color.clone(), [0.0; 4]);
        hue!(color, "color", |v| Some(v.color.as_ref().unwrap_or(&text_default).clone()), [0.0; 4]);
        go!(radius, "radius", |v| v.radius.unwrap_or([0.0; 4]).map(|r| r.max(0.0)));
        go!(offset_x, "offset_x", |v| v.offset_x.unwrap_or(0.0));
        go!(offset_y, "offset_y", |v| v.offset_y.unwrap_or(0.0));
        go!(scale, "scale", |v| v.scale.map_or([1.0, 1.0, 0.0, 0.0], |s| [s[0], s[1], 0.0, 0.0]));
        go!(underline, "underline", |v| v.underline.unwrap_or(0.0));
        go!(rotate, "rotate", |v| v.rotate.unwrap_or(0.0));
        // (no shadow: the same shadow, see-through, so it fades rather than snaps)
        let (geo, hue) = (e.anim.shadow.to, e.anim.shadow_color.to);
        go!(shadow, "shadow", |v| v.shadow.as_ref().map_or(geo, |s| [s.x, s.y, s.blur.max(0.0), s.spread]));
        hue!(shadow_color, "shadow", |v| v.shadow.as_ref().map(|s| s.color.clone()), [hue[0], hue[1], hue[2], 0.0]);
        go!(blur, "blur", |v| v.blur.map_or([0.0; 4], |b| [b[0].max(0.0), b[1].max(0.0), 0.0, 0.0]));
        let (geo, hue) = (e.anim.drop.to, e.anim.drop_color.to);
        go!(drop, "drop_shadow", |v| v.drop_shadow.as_ref().map_or(geo, |s| [s.x, s.y, s.blur.max(0.0), 0.0]));
        hue!(drop_color, "drop_shadow", |v| v.drop_shadow.as_ref().map(|s| s.color.clone()), [hue[0], hue[1], hue[2], 0.0]);
        if changed {
            e.anim = Arc::new(anim);
        }
        // (the fill in use: a gradient isn't animated, it's drawn as it is)
        e.gradient = match &v.fill {
            Some(FillSpec::Gradient(g)) => Some(g.clone()),
            _ => None,
        };
        e.state_size = v.size;
        self.dirty_paint();
        if self.aim_size(id, instant) {
            self.give_style(id);
            self.dirty_layout();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// a window of 400x400 with a 200x100 box that scrolls down over ten 30-high rows
    fn list() -> (Ui, Id, Vec<Id>) {
        let mut ui = Ui::new();
        ui.set_window(400.0, 400.0);
        let size = |w: f32, h: f32| move |s: &mut Style| s.size = Size { width: Dimension::length(w), height: Dimension::length(h) };
        let list = ui.create(Kind::Box, 0);
        ui.set_style(list, size(200.0, 100.0));
        ui.set_style(list, |s| s.flex_direction = FlexDirection::Column);
        ui.set_scroll(list, [false, true]);
        let rows: Vec<Id> = (0..10)
            .map(|_| {
                let r = ui.create(Kind::Box, 0);
                ui.set_style(r, size(200.0, 30.0));
                ui.adopt(list, r, None).unwrap();
                r
            })
            .collect();
        let root = ui.root;
        ui.adopt(root, list, None).unwrap();
        ui.layout();
        (ui, list, rows)
    }
    fn to(ui: &Ui, id: Id) -> f32 {
        ui.elems[&id].scroll.as_ref().unwrap().to[1]
    }

    #[test]
    fn rows_keep_their_size_and_the_end_is_found() {
        let (ui, list, rows) = list();
        assert_eq!(ui.elems[&rows[9]].local, [0.0, 270.0, 200.0, 30.0]);
        assert_eq!(ui.elems[&list].scroll.as_ref().unwrap().max, [0.0, 200.0]);
    }

    #[test]
    fn what_shows_nothing_is_empty() {
        let (mut ui, list, rows) = list();
        let empty = |ui: &Ui, at: Duration| {
            let mut items = vec![];
            ui.emit(ui.root, &mut items, &ui.theme);
            draw::paint::empty(&items, [false; 2], Instant::now() + at)
        };
        let opacity = |ui: &mut Ui, v| Arc::make_mut(&mut ui.elems.get_mut(&rows[2]).unwrap().anim).opacity = v;
        // (boxes without a fill)
        assert!(empty(&ui, Duration::ZERO));
        Arc::make_mut(&mut ui.elems.get_mut(&rows[2]).unwrap().anim).fill = Anim::still([1.0; 4]);
        assert!(!empty(&ui, Duration::ZERO));
        // fading out: only once it has
        let mut fade = Anim::still(1.0);
        fade.retarget(0.0, Some(Motion::Spring { duration: 0.2, bounce: 0.0, delay: 0.0 }), Instant::now());
        opacity(&mut ui, fade);
        assert!(!empty(&ui, Duration::ZERO));
        assert!(empty(&ui, Duration::from_secs(5)));
        opacity(&mut ui, Anim::still(1.0));
        ui.elems.get_mut(&list).unwrap().visible = false;
        assert!(empty(&ui, Duration::ZERO));
        assert!(draw::paint::empty(&[Item::Subtitles(1)], [true, false], Instant::now()));
        assert!(!draw::paint::empty(&[Item::Subtitles(1)], [false, true], Instant::now()));
    }

    #[test]
    fn scrolling_stops_at_the_ends() {
        let (mut ui, list, _) = list();
        assert!(ui.scroll_by(list, [0.0, 150.0], Some(None)));
        assert!(ui.scroll_by(list, [0.0, 150.0], Some(None)));
        assert_eq!(to(&ui, list), 200.0);
        assert!(!ui.scroll_by(list, [0.0, 10.0], Some(None)));
        assert!(!ui.scroll_by(list, [10.0, 0.0], Some(None)));
        assert!(ui.scroll_by(list, [0.0, -500.0], Some(None)));
        assert_eq!(to(&ui, list), 0.0);
    }

    #[test]
    fn positions_and_the_pointer_follow() {
        let (mut ui, list, rows) = list();
        ui.elems.get_mut(&rows[3]).unwrap().interactive = Some(true);
        assert_eq!(ui.hit(10.0, 10.0)[0], list);
        ui.scroll_to(list, [0.0, 90.0], Some(None));
        assert_eq!(ui.hit(10.0, 10.0)[0], rows[3]);
        assert_eq!(ui.absolute(rows[3]).unwrap(), [0.0, 0.0, 200.0, 30.0]);
        // (scrolled out of the box: not there for the pointer)
        ui.scroll_to(list, [0.0, 0.0], Some(None));
        ui.elems.get_mut(&rows[4]).unwrap().interactive = Some(true);
        assert!(ui.hit(10.0, 130.0).is_empty());
    }

    #[test]
    fn places() {
        let (mut ui, list, rows) = list();
        let at = |ui: &mut Ui, r: usize, p: &str| ui.scroll_place(list, rows[r], None, p).unwrap()[1];
        assert_eq!(at(&mut ui, 1, "nearest"), 0.0);
        assert_eq!(at(&mut ui, 5, "nearest"), 80.0);
        assert_eq!(at(&mut ui, 5, "start"), 150.0);
        assert_eq!(at(&mut ui, 5, "center"), 115.0);
        ui.scroll_to(list, [0.0, 200.0], Some(None));
        assert_eq!(at(&mut ui, 5, "nearest"), 150.0);
        assert_eq!(ui.scroll_place(rows[0], list, None, "start"), None);
        ui.elems.get_mut(&list).unwrap().fade = [10.0, 0.0, 0.0, 0.0];
        assert_eq!(ui.scroll_place(list, rows[5], None, "start").unwrap()[1], 140.0);
    }

    #[test]
    fn a_hidden_list_keeps_its_place_and_a_shorter_one_goes_back() {
        let (mut ui, list, rows) = list();
        ui.scroll_to(list, [0.0, 200.0], Some(None));
        ui.set_visible(list, false);
        ui.layout();
        ui.set_visible(list, true);
        ui.layout();
        assert_eq!(to(&ui, list), 200.0);
        for r in &rows[5..] {
            ui.remove(*r);
        }
        ui.layout();
        assert_eq!(to(&ui, list), 50.0);
        // (set in the same breath as more rows: held back only once they count)
        let r = ui.create(Kind::Box, 0);
        ui.set_style(r, |s| s.size.height = Dimension::length(100.0));
        ui.adopt(list, r, None).unwrap();
        ui.scroll_to(list, [0.0, 9999.0], Some(None));
        ui.layout();
        assert_eq!(to(&ui, list), 150.0);
    }

    #[test]
    fn how_far_drawing_reaches() {
        let (mut ui, list, rows) = list();
        // (a row's child hangs out of it by 25; a shadow reaches further than its box)
        let big = ui.create(Kind::Box, 0);
        ui.set_style(big, |s| s.size = Size { width: Dimension::length(10.0), height: Dimension::length(55.0) });
        ui.set_style(big, |s| s.flex_shrink = 0.0);
        ui.adopt(rows[2], big, None).unwrap();
        let e = ui.elems.get_mut(&rows[4]).unwrap();
        e.base.shadow = Some(ShadowSpec { x: 0.0, y: 2.0, blur: 10.0, spread: 1.0, color: ColorSpec::Fixed([0.0, 0.0, 0.0, 1.0]) });
        ui.elems.get_mut(&rows[6]).unwrap().base.scale = Some([1.2, 1.2]);
        for r in &rows {
            ui.update_visual(*r, true);
        }
        ui.layout();
        ui.measure(ui.root, Instant::now());
        assert_eq!(ui.elems[&rows[1]].reach, Some([0.0, 30.0, 200.0, 60.0]));
        assert_eq!(ui.elems[&rows[2]].reach, Some([0.0, 60.0, 200.0, 115.0]));
        assert_eq!(ui.elems[&rows[4]].reach, Some([-16.0, 102.0, 216.0, 168.0]));
        // (scaled about its centre)
        let r = ui.elems[&rows[6]].reach.unwrap();
        assert!(r.iter().zip([-20.0, 177.0, 220.0, 213.0]).all(|(a, b)| (a - b).abs() < 0.01), "{r:?}");
        // (it cuts off what's in it)
        assert_eq!(ui.elems[&list].reach, Some([0.0, 0.0, 200.0, 100.0]));
    }

    #[test]
    fn what_goes_round_out_of_sight_is_known() {
        let (mut ui, _, rows) = list();
        let now = Instant::now();
        let e = ui.elems.get_mut(&rows[8]).unwrap();
        e.base.scale = Some([1.0, 0.5]);
        let way = Some(Motion::Ease { duration: 1.0, ease: anim::Ease::InOut, delay: 0.0 });
        e.loops.push(Loop {
            id: 1,
            key: "offset_x".into(),
            steps: [Some(Visual { offset_x: Some(-40.0), ..Default::default() }), None]
                .into_iter()
                .map(|target| LoopStep { target, motion: way, pace: anim::Pace::of(way, 0.0) })
                .collect(),
            times: 0,
            once: false,
            since: now,
            ends: None,
        });
        ui.update_visual(rows[8], true);
        ui.layout();
        ui.measure(ui.root, now);
        assert_eq!(ui.elems[&rows[8]].reach, Some([-40.0, 240.0, 200.0, 270.0]));
        // (it counts as being where it belongs)
        assert_eq!(ui.absolute(rows[8]).unwrap()[0], 0.0);
        assert!(ui.elems[&rows[8]].anim.moving(now + std::time::Duration::from_secs(60)).0);
    }

    #[test]
    fn colours_go_by_what_an_element_is_in() {
        let (mut ui, list, rows) = list();
        let name = |n: &str| ColorSpec::Theme(n.into(), 1.0);
        let grey = |v: f32| [v, v, v, 1.0];
        ui.set_theme(vec![("panel".into(), grey(0.1))], None);
        for r in &rows {
            ui.elems.get_mut(r).unwrap().base.fill = Some(FillSpec::Color(name("panel")));
            ui.update_visual(*r, true);
        }
        let fill = |ui: &Ui, i: usize| ui.elems[&rows[i]].anim.fill.to;
        assert_eq!(fill(&ui, 0), grey(0.1));
        ui.set_scope(list, vec![("panel".into(), ColorSpec::Fixed(grey(0.9)))], None);
        assert_eq!(fill(&ui, 0), grey(0.9));
        // a nearer one, going by the ones around it, also when those change
        ui.set_theme(vec![("accent".into(), grey(0.3))], None);
        ui.set_scope(rows[1], vec![("panel".into(), name("accent"))], None);
        assert_eq!((fill(&ui, 0), fill(&ui, 1)), (grey(0.9), grey(0.3)));
        ui.set_theme(vec![("accent".into(), grey(0.4))], None);
        assert_eq!(fill(&ui, 1), grey(0.4));
        ui.set_scope(list, vec![("accent".into(), ColorSpec::Fixed(grey(0.7)))], None);
        assert_eq!((fill(&ui, 0), fill(&ui, 1)), (grey(0.1), grey(0.7)));
        // put elsewhere, it takes the colours there
        ui.adopt(ui.root, rows[1], None).unwrap();
        assert_eq!(fill(&ui, 1), grey(0.4));
        ui.set_scope(rows[1], vec![], None);
        assert_eq!(fill(&ui, 1), grey(0.1));
        ui.adopt(list, rows[1], None).unwrap();
        ui.set_scope(list, vec![("panel".into(), ColorSpec::Fixed(grey(0.2)))], None);
        ui.remove(list);
        assert!(ui.themed.is_empty());
    }

    #[test]
    fn touchpad_steps_add_up() {
        let (mut ui, list, _) = list();
        for _ in 0..10 {
            ui.scroll_by(list, [0.0, 0.3], Some(None));
        }
        assert!((to(&ui, list) - 3.0).abs() < 0.001);
        assert_eq!(ui.elems[&list].scroll.as_ref().unwrap().at(Instant::now()), [0.0, 3.0]);
    }

    /// a box of `size` at `at` in `parent` that takes the focus
    fn spot(ui: &mut Ui, parent: Id, at: [f32; 2], size: [f32; 2]) -> Id {
        let b = ui.create(Kind::Box, 0);
        ui.set_style(b, move |s| {
            s.position = Position::Absolute;
            s.inset.left = LengthPercentageAuto::length(at[0]);
            s.inset.top = LengthPercentageAuto::length(at[1]);
            s.size = Size { width: Dimension::length(size[0]), height: Dimension::length(size[1]) };
        });
        ui.elems.get_mut(&b).unwrap().focusable = true;
        ui.adopt(parent, b, None).unwrap();
        b
    }

    #[test]
    fn arrows_go_by_place() {
        let mut ui = Ui::new();
        let r = ui.root;
        // two rows: three wide, then two narrower ones
        let top: Vec<Id> = (0..3).map(|i| spot(&mut ui, r, [i as f32 * 110.0, 0.0], [100.0, 50.0])).collect();
        let low: Vec<Id> = (0..2).map(|i| spot(&mut ui, r, [i as f32 * 60.0, 60.0], [50.0, 50.0])).collect();
        assert_eq!(ui.beside(r, top[0], Way::Right), Some(top[1]));
        assert_eq!(ui.beside(r, top[0], Way::Left), None);
        assert_eq!(ui.beside(r, top[0], Way::Down), Some(low[0]));
        // (nothing under it: the nearest of the shorter row; but never sideways into another row)
        assert_eq!(ui.beside(r, top[2], Way::Down), Some(low[1]));
        assert_eq!(ui.beside(r, low[1], Way::Right), None);
        assert_eq!(ui.beside(r, low[1], Way::Up), Some(top[0]));
        ui.set_visible(top[1], false);
        assert_eq!(ui.beside(r, top[0], Way::Right), Some(top[2]));
    }

    #[test]
    fn tab_goes_by_order() {
        let mut ui = Ui::new();
        let r = ui.root;
        let a = spot(&mut ui, r, [0.0, 0.0], [10.0, 10.0]);
        let list = ui.create(Kind::Box, 0);
        ui.adopt(r, list, None).unwrap();
        ui.elems.get_mut(&list).unwrap().focus_keys.arrows = true;
        let rows: Vec<Id> = (0..3).map(|i| spot(&mut ui, list, [0.0, i as f32 * 20.0], [10.0, 10.0])).collect();
        let z = spot(&mut ui, r, [0.0, 90.0], [10.0, 10.0]);
        assert_eq!(ui.tab(r, a, false, false), Some(rows[0]));
        ui.set_focus(Some(rows[1]));
        // (the list is one stop, at the row that had the focus last)
        assert_eq!(ui.tab(r, rows[1], false, false), Some(z));
        assert_eq!(ui.tab(r, z, true, false), Some(rows[1]));
        assert_eq!(ui.tab(r, z, false, false), None);
        assert_eq!(ui.tab(r, z, false, true), Some(a));
        assert_eq!(ui.tab(r, a, true, true), Some(z));
        assert_eq!(ui.focus_target(list), Some(rows[0]));
    }

    #[test]
    fn a_clicks_focus_can_stay_unseen() {
        let mut ui = Ui::new();
        let r = ui.root;
        let (a, b) = (spot(&mut ui, r, [0.0, 0.0], [10.0, 10.0]), spot(&mut ui, r, [0.0, 20.0], [10.0, 10.0]));
        ui.set_focus(Some(a));
        assert!(ui.shows_focus(a));
        ui.set_focus_shows(true);
        assert!(ui.elems[&a].is_focused && !ui.shows_focus(a));
        ui.by_key = true;
        ui.set_focus(Some(b));
        assert!(ui.shows_focus(b) && !ui.shows_focus(a));
        // (pressed by the pointer where it already was)
        ui.by_key = false;
        ui.set_focus(Some(b));
        assert!(ui.elems[&b].is_focused && !ui.shows_focus(b));
        // what's typed into always shows it
        let style = TextStyle { family: None, size: 10.0, weight: 400, line_height: 1.0, wrap: false, max_lines: 0, ellipsis: false, glide: Default::default(), tabular: false, align: 0, strike: false };
        let input = ui.create(Kind::Input(Box::new(input::edit::Input::new(style))), 0);
        ui.adopt(r, input, None).unwrap();
        ui.set_focus(Some(input));
        assert!(ui.shows_focus(input) && ui.shows_focus(r));
    }

    #[test]
    fn focus_follows_the_tree() {
        let (mut ui, list, rows) = list();
        ui.elems.get_mut(&rows[8]).unwrap().focusable = true;
        ui.set_focus(Some(rows[8]));
        assert!(ui.elems[&list].is_focused && ui.elems[&rows[8]].is_focused);
        assert_eq!(std::mem::take(&mut ui.focus_news), vec![(ui.root, true), (list, true), (rows[8], true)]);
        ui.reveal(rows[8]);
        assert_eq!(to(&ui, list), 170.0);
        // moved out of the list: the list loses it, the row keeps it
        let root = ui.root;
        ui.adopt(root, rows[8], None).unwrap();
        ui.check_focus();
        assert_eq!(std::mem::take(&mut ui.focus_news), vec![(list, false)]);
        assert_eq!(ui.focus, vec![rows[8], root]);
        ui.remove(rows[8]);
        ui.check_focus();
        assert!(ui.focus.is_empty() && !ui.elems[&root].is_focused);
    }
    #[test]
    fn a_stuck_layer_stays_next_to_its_layer() {
        let mut ui = Ui::new();
        ui.add_layer_stuck("dim", 0, Some("subs-2"), None, true).unwrap();
        ui.add_layer("bar", 1, Some("subs-2"), None).unwrap();
        ui.add_layer_stuck("glow", 1, Some("subs-2"), None, true).unwrap();
        ui.add_layer("panel", 2, Some("subs-2"), None).unwrap();
        ui.add_layer_stuck("shade", 2, None, Some("subs-1"), true).unwrap();
        ui.add_layer("under", 2, None, Some("subs-1")).unwrap();
        // (a layer put by a stuck one goes right next to that one, as any other; stuck to it, it's passed too)
        ui.add_layer_stuck("sign", 2, Some("dim"), None, true).unwrap();
        ui.add_layer("over_dim", 2, Some("dim"), None).unwrap();
        ui.add_layer("late", 3, Some("subs-2"), None).unwrap();
        let names: Vec<&str> = ui.layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["video", "under", "shade", "subs-1", "subs-2", "dim", "sign", "late", "over_dim", "glow", "panel", "bar"]);
    }
    #[test]
    fn absolute_ones_can_go() {
        for hidden in [false, true] {
            let mut ui = Ui::new();
            let layer = ui.add_layer("x", 0, Some("subs-2"), None).unwrap();
            let panel = ui.create(Kind::Box, 0);
            ui.adopt(layer, panel, None).unwrap();
            let make = |ui: &mut Ui, parent: Id| {
                let b = ui.create(Kind::Box, 0);
                ui.set_style(b, |s| {
                    s.position = Position::Absolute;
                    s.size = Size { width: Dimension::length(10.0), height: Dimension::length(10.0) };
                });
                ui.adopt(parent, b, None).unwrap();
                b
            };
            let b = make(&mut ui, panel);
            make(&mut ui, b);
            let moved = make(&mut ui, panel);
            ui.layout();
            ui.set_visible(panel, !hidden);
            ui.remove(b);
            // (and one that goes elsewhere is where it is now)
            let other = make(&mut ui, layer);
            ui.set_style(other, |s| s.inset.left = LengthPercentageAuto::length(100.5));
            ui.adopt(other, moved, None).unwrap();
            ui.layout();
            ui.set_visible(panel, true);
            ui.layout();
            assert_eq!(ui.absolute(moved), Some([101.0, 0.0, 10.0, 10.0]));
        }
    }
}
