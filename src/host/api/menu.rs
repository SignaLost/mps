//! The window's two menus. The menu bar (shell.menu) is the desktop's to draw (src/menu_bar). The
//! one for a right click (shell.context_menu) is drawn by a plugin. For both, plugins say what's
//! in them, each its part. Any value can be a function, which is asked when the menu is opened, so
//! nobody has to keep a menu up to date.

use crate::host::api::{handle, St};
use crate::host::api::ui::num;
use crate::host::{log, api::ui::styles, Cmd, State};
use crate::menu_bar::{Ask, News, Node, Opened, Show};
use mlua::{Function, Lua, Table, Value};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// what a plugin put in a menu
struct Part {
    id: u64,
    plugin: usize,
    /// the title in the menu bar it's under; None: it's in the menu for a right click
    title: Option<String>,
    /// what others call it ("base:audio.tracks"), if they may put something else there
    name: Option<String>,
    order: f64,
    /// a line between it and the part before (`line = false`: none)
    line: bool,
    items: Value,
    /// what others put there; the last one counts
    instead: Vec<(u64, Source)>,
}

/// where the items of a menu come from: whose, the list or a function that gives it, and whether a
/// line is between them and what's before
type Source = (usize, Value, bool);

#[derive(Clone, Default)]
struct Item {
    show: Show,
    action: Option<(usize, Function)>,
    sources: Vec<Source>,
    /// its label is worked out, so it's the same item whatever that says
    named_by_fn: bool,
    /// it works while a modal popup is open (`always = true`); everything else is greyed then
    always: bool,
    /// what only a menu drawn by a plugin shows (the bar is the system's to draw)
    extra: Extra,
}

#[derive(Clone, Default, Debug, PartialEq)]
struct Extra {
    icon: Option<String>,
    /// a few words at the right
    hint: Option<String>,
    /// the colour of a dot before the label
    dot: Option<String>,
}

#[derive(Default)]
pub struct Menus {
    parts: Vec<Part>,
    /// what the desktop knows, by its number there. 0 is the bar
    known: HashMap<i32, (Item, Vec<i32>)>,
    /// the menus whose items were read since anything could have changed
    read: HashSet<i32>,
    /// the menus the desktop has read, and is told of changes in: one that opens is as it's known there,
    /// so it needn't be read again. All are to be read anew once the bar is (another reader, or another bar)
    given: HashSet<i32>,
    /// numbers given so far, by the menu they're in and what it is there: an item keeps its own
    /// for as long as it's called the same, and one that's gone does nothing when it's clicked
    ids: HashMap<(i32, String), i32>,
    /// items that left their menu and are still in it, hidden: whether the desktop was given it so.
    /// Plasma's Global Menu (libdbusmenuqt) only `deleteLater`s an item that's gone, which keeps it
    /// in a menu that's open until that closes; one that's hidden goes from sight at once
    ghosts: HashMap<i32, bool>,
    /// the bar is to be read again, not before then
    pub due: Option<Instant>,
    /// when it was, last
    last: Option<Instant>,
    /// what the user clicked since
    clicked: Vec<i32>,
    /// what the plugins' functions read of the player while the bar was read: it's read again when
    /// one of these changes. By the number mpv tells them under
    watched: HashMap<u64, String>,
    /// those functions run now: what's read, if so
    reading: Option<Vec<String>>,
    /// actions chosen in a menu drawn by a plugin
    pub chosen: Vec<(usize, Function)>,
    /// a modal popup is open (ui.modal()): only what's `always` works. As it is, and as the desktop was told last
    modal: bool,
    told_modal: bool,
}

/// How long after a change the bar is read again: several often come together. And no sooner than
/// this after the last time, for what changes all the time
const SOON: Duration = Duration::from_millis(50);
const APART: Duration = Duration::from_millis(500);

const ITEM: [&str; 11] = ["key", "checked", "radio", "enabled", "items", "action", "heading", "always", "icon", "hint", "dot"];

fn wrong<T>(what: String) -> mlua::Result<T> {
    Err(mlua::Error::runtime(what))
}

/// says which call a mistake was in
fn because(call: &str, e: mlua::Error) -> mlua::Error {
    let why = match e {
        mlua::Error::RuntimeError(m) => m,
        e => e.to_string(),
    };
    mlua::Error::runtime(format!("{call}: {why}"))
}

/// the value, or what its function gives; None if it isn't to be called
fn ask(v: Value, call: bool) -> mlua::Result<Option<Value>> {
    match v {
        Value::Function(_) if !call => Ok(None),
        Value::Function(f) => f.call(()).map(Some),
        v => Ok(Some(v)),
    }
}

/// a text of the item called `label`, None if it has none; `what` it is, for a mistake
fn words(t: &Table, label: &str, k: &str, what: &str, call: bool) -> mlua::Result<Option<String>> {
    match ask(t.raw_get(k)?, call)? {
        None | Some(Value::Nil) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.to_string_lossy().to_string())),
        Some(v) => wrong(format!("menu item \"{label}\": {k} is {what}, not {}", v.type_name())),
    }
}

impl Extra {
    fn read(t: &Table, label: &str, call: bool) -> mlua::Result<Extra> {
        let dot = words(t, label, "dot", "a colour", call)?;
        if let Some(d) = dot.as_ref().filter(|d| !crate::host::api::settings::colour(d)) {
            return wrong(format!("menu item \"{label}\": dot is a colour (\"#rrggbb\", or the name of one of the theme's), not \"{d}\""));
        }
        Ok(Extra { icon: words(t, label, "icon", "the name of an icon", call)?, hint: words(t, label, "hint", "text", call)?, dot })
    }
}

/// reads an item of a plugin's; `call`: its functions too (else it's only checked)
fn item(st: &St, plugin: usize, v: &Value, call: bool) -> mlua::Result<Item> {
    let t = match v {
        Value::String(s) if s.as_bytes() == b"-" => return Ok(Item { show: Show { line: true, ..Default::default() }, ..Default::default() }),
        Value::Table(t) => t,
        v => return wrong(format!("a menu's items are tables, or \"-\" for a line, not {}", v.type_name())),
    };
    for pair in t.pairs::<Value, Value>() {
        match pair?.0 {
            Value::Integer(1) | Value::Number(1.0) => {}
            Value::String(k) if ITEM.contains(&&*k.to_string_lossy()) => {}
            k => return wrong(format!("a menu item has no {} (it has a label first, then {})", k.to_string()?, ITEM.join(", "))),
        }
    }
    let named_by_fn = t.raw_get::<Value>(1)?.is_function();
    let label = match ask(t.raw_get(1)?, call)? {
        Some(Value::String(s)) => s.to_string_lossy().to_string(),
        Some(Value::Nil) => return wrong("a menu item begins with its label: { \"Play\", action = fn }".into()),
        Some(v) => return wrong(format!("a menu item's label is text, not {}", v.type_name())),
        None => String::new(),
    };
    let flag = |k: &str| -> mlua::Result<Option<bool>> {
        match ask(t.raw_get(k)?, call)? {
            None | Some(Value::Nil) => Ok(None),
            Some(Value::Boolean(b)) => Ok(Some(b)),
            Some(v) => wrong(format!("menu item \"{label}\": {k} is true or false, not {}", v.type_name())),
        }
    };
    let mut key = words(t, &label, "key", "the name of a key", call)?;
    let extra = Extra::read(t, &label, call)?;
    let (checked, radio, enabled) = (flag("checked")?, flag("radio")?, flag("enabled")?);
    let always = match t.raw_get("always")? {
        Value::Nil => false,
        Value::Boolean(b) => b,
        v => return wrong(format!("menu item \"{label}\": always is true or false, not {}", v.type_name())),
    };
    let heading = match t.raw_get("heading")? {
        Value::Nil => false,
        Value::Boolean(b) => b,
        v => return wrong(format!("menu item \"{label}\": heading is true or false, not {}", v.type_name())),
    };
    if heading && ["key", "checked", "radio", "items", "action", "always", "icon", "hint", "dot"].into_iter().map(|k| t.contains_key(k)).collect::<mlua::Result<Vec<_>>>()?.contains(&true) {
        return wrong(format!("menu item \"{label}\": a heading has only its label: {{ \"{label}\", heading = true }}"));
    }
    if t.contains_key("checked")? && t.contains_key("radio")? {
        return wrong(format!("menu item \"{label}\": either checked (on or off) or radio (one of several), not both"));
    }
    let action = match t.raw_get("action")? {
        Value::Nil => None,
        Value::Function(f) => Some((plugin, f)),
        // (one the user can give other keys: it may be made later than the menu)
        Value::String(name) if call => {
            let name = name.to_string_lossy();
            let (a, its) = crate::host::api::settings::action(st, plugin, &name).map_err(|e| mlua::Error::runtime(format!("menu item \"{label}\": {e}")))?;
            key = key.or(its);
            Some(a)
        }
        Value::String(_) => None,
        v => return wrong(format!("menu item \"{label}\": action is a function, or the name of an action (shell.keys.add), not {}", v.type_name())),
    };
    let items: Value = t.raw_get("items")?;
    let sources = match &items {
        Value::Nil => vec![],
        _ if action.is_some() => return wrong(format!("menu item \"{label}\": either an action or items, not both")),
        Value::Table(_) | Value::Function(_) => vec![(plugin, items, true)],
        v => return wrong(format!("menu item \"{label}\": items is a list or a function, not {}", v.type_name())),
    };
    let show = Show {
        // (a line of text that does nothing is greyed)
        enabled: enabled.unwrap_or(true) && (action.is_some() || !sources.is_empty()),
        menu: !sources.is_empty(),
        line: false,
        heading,
        label,
        key,
        checked,
        radio,
        hidden: false,
    };
    Ok(Item { show, action, sources, named_by_fn, always, extra })
}

/// finds mistakes in a list where it's given, as far as no function has to be called for it
fn check(st: &St, plugin: usize, items: &Value) -> mlua::Result<()> {
    match items {
        Value::Function(_) => Ok(()),
        Value::Table(t) => {
            for v in t.sequence_values::<Value>() {
                for (p, v, _) in item(st, plugin, &v?, false)?.sources {
                    check(st, p, &v)?;
                }
            }
            Ok(())
        }
        v => wrong(format!("a menu's items are a list or a function that gives one, not {}", v.type_name())),
    }
}

/// what's in a menu now: each source's items, with a line between two. Plugins' functions are
/// called, so nothing may be borrowed
fn read(st: &St, sources: &[Source]) -> Vec<Item> {
    let mut out: Vec<Item> = vec![];
    let line = || Item { show: Show { line: true, ..Default::default() }, ..Default::default() };
    for (plugin, items, between) in sources {
        if !st.borrow().plugins[*plugin].alive {
            continue;
        }
        let tell = |e: mlua::Error| log(&st.borrow().plugins[*plugin].name, "error", &format!("shell.menu: {e}"));
        // (the plugin's functions run: they count against its time)
        let _running = crate::host::plugins::watchdog::running(*plugin);
        if *between {
            out.push(line());
        }
        let list = match ask(items.clone(), true) {
            Ok(Some(Value::Table(t))) => t,
            Ok(Some(Value::Nil) | None) => continue,
            Ok(Some(v)) => {
                tell(mlua::Error::runtime(format!("a menu's items are a list, not {}", v.type_name())));
                continue;
            }
            Err(e) => {
                tell(e);
                continue;
            }
        };
        for v in list.sequence_values::<Value>() {
            match v.and_then(|v| item(st, *plugin, &v, true)) {
                Ok(i) => out.push(i),
                Err(e) => tell(e),
            }
        }
    }
    tidy(out)
}

/// No line at the ends and never two together (what was between them may be left out). A heading
/// has its own line, so none goes right before it; one with nothing under it is left out
fn tidy(list: Vec<Item>) -> Vec<Item> {
    let mut out: Vec<Item> = vec![];
    // (from the end: what's after each is known)
    for i in list.into_iter().rev() {
        let next = out.last().map(|n| (n.show.line, n.show.heading));
        let group_ends = matches!(next, None | Some((true, _)) | Some((_, true)));
        if (i.show.line || i.show.heading) && group_ends {
            continue;
        }
        out.push(i);
    }
    out.reverse();
    while out.first().is_some_and(|i| i.show.line) {
        out.remove(0);
    }
    out
}

impl Part {
    /// where its items come from now
    fn source(&self) -> Source {
        let (plugin, items) = self.instead.last().map_or_else(|| (self.plugin, self.items.clone()), |i| (i.1.0, i.1.1.clone()));
        (plugin, items, self.line)
    }
}

/// the bar's menus: a title is where its first part is. One with nothing in it is left out
fn bar(st: &St) -> Vec<(Item, Vec<Item>)> {
    let mut menus: Vec<Item> = vec![];
    for p in &st.borrow().menus.parts {
        let Some(title) = &p.title else { continue };
        match menus.iter_mut().find(|m| m.show.label == *title) {
            Some(m) => m.sources.push(p.source()),
            None => menus.push(Item { show: Show { label: title.clone(), enabled: true, menu: true, ..Default::default() }, sources: vec![p.source()], ..Default::default() }),
        }
    }
    menus.into_iter().map(|m| (read(st, &m.sources), m)).filter(|(i, _)| !i.is_empty()).map(|(i, m)| (m, i)).collect()
}

// ---------------------------------------------------------------- for the desktop

/// notes what's in menu `at`, and gives the numbers
fn note(s: &mut State, at: i32, items: Vec<Item>) -> Vec<i32> {
    let mut seen: HashMap<String, u32> = HashMap::new();
    let mut ids = vec![];
    for i in items {
        // (what an item is can't change in the desktop's menu, only what it says)
        let kind = match &i.show {
            s if s.line => '-',
            s if s.heading => 'h',
            s if s.menu => 'm',
            s if s.checked.is_some() => 'c',
            s if s.radio.is_some() => 'r',
            _ => 'i',
        };
        let what = if i.named_by_fn { format!("{kind}()") } else { format!("{kind} {}", i.show.label) };
        let nth = seen.entry(what.clone()).or_default();
        *nth += 1;
        let next = s.menus.ids.len() as i32 + 1;
        let id = *s.menus.ids.entry((at, format!("{nth}{what}"))).or_insert(next);
        s.menus.ghosts.remove(&id);
        let inside = s.menus.known.remove(&id).map(|k| k.1).unwrap_or_default();
        s.menus.known.insert(id, (i, inside));
        ids.push(id);
    }
    let before = s.menus.known.get(&at).map(|m| m.1.clone()).unwrap_or_default();
    // What left stays at the end, hidden, until the desktop was given it so; then it goes
    let mut all = ids.clone();
    for id in before.into_iter().filter(|id| !ids.contains(id)) {
        match s.menus.ghosts.get(&id) {
            Some(true) => {
                s.menus.ghosts.remove(&id);
                drop_item(s, id);
            }
            Some(false) => all.push(id),
            None => {
                let Some(k) = s.menus.known.get_mut(&id) else { continue };
                // (nothing of a plugin's is kept for it: it does nothing, and isn't read again)
                k.0 = Item { show: Show { hidden: true, ..k.0.show.clone() }, ..Default::default() };
                s.menus.ghosts.insert(id, false);
                all.push(id);
            }
        }
    }
    match s.menus.known.get_mut(&at) {
        Some(m) => m.1 = all,
        None => {
            let bar = Show { enabled: true, menu: true, ..Default::default() };
            s.menus.known.insert(at, (Item { show: bar, ..Default::default() }, all));
        }
    }
    s.menus.read.insert(at);
    ids
}

fn drop_item(s: &mut State, id: i32) {
    s.menus.ghosts.remove(&id);
    s.menus.given.remove(&id);
    for i in s.menus.known.remove(&id).map(|k| k.1).unwrap_or_default() {
        drop_item(s, i);
    }
}

/// asks the plugins what's in a menu now, and watches what they went by. False: there's no such menu
fn look(st: &St, id: i32) -> bool {
    st.borrow_mut().menus.reading = Some(vec![]);
    let there = look_up(st, id);
    let mut s = st.borrow_mut();
    for name in s.menus.reading.take().unwrap_or_default() {
        if !s.menus.watched.values().any(|w| *w == name) {
            let id = s.id();
            if s.mpv.observe(id, &name).is_ok() {
                s.menus.watched.insert(id, name);
            }
        }
    }
    there
}

fn look_up(st: &St, id: i32) -> bool {
    if id == 0 {
        let menus = bar(st);
        let mut s = st.borrow_mut();
        let (titles, inside): (Vec<Item>, Vec<Vec<Item>>) = menus.into_iter().unzip();
        let ids = note(&mut s, 0, titles);
        for (id, items) in ids.into_iter().zip(inside) {
            note(&mut s, id, items);
        }
        return true;
    }
    let Some(sources) = st.borrow().menus.known.get(&id).map(|k| k.0.sources.clone()) else { return false };
    if sources.is_empty() {
        return false;
    }
    let items = read(st, &sources);
    note(&mut st.borrow_mut(), id, items);
    true
}

/// an item and what's in it, `depth` levels down (-1: all of them)
fn node(st: &St, id: i32, depth: i32) -> Option<Node> {
    let read = st.borrow().menus.read.contains(&id);
    if depth != 0 && !read {
        look(st, id);
    }
    let (show, inside) = {
        let s = st.borrow();
        let m = &s.menus;
        (m.shown(id, m.modal)?, m.known.get(&id)?.1.clone())
    };
    if depth != 0 {
        let mut s = st.borrow_mut();
        if id == 0 {
            s.menus.given.clear();
        }
        s.menus.given.insert(id);
        // (those that left are known to be hidden now)
        for i in &inside {
            s.menus.ghosts.entry(*i).and_modify(|told| *told = true);
        }
    }
    let children = if depth == 0 { vec![] } else { inside.iter().filter_map(|i| node(st, *i, depth - 1)).collect() };
    Some(Node { id, show, children })
}

impl Menus {
    /// whether an item works while a modal popup is open: it's `always`, or a menu with such an item in it
    fn lasts(&self, id: i32, depth: u8) -> bool {
        self.known.get(&id).is_some_and(|(i, inside)| i.always || (i.show.menu && depth < 32 && inside.iter().any(|c| self.lasts(*c, depth + 1))))
    }
    /// an item as the desktop is to show it: greyed while a modal popup is open (`modal`), unless it lasts. The bar
    /// itself (0) never is
    fn shown(&self, id: i32, modal: bool) -> Option<Show> {
        let (item, _) = self.known.get(&id)?;
        let mut show = item.show.clone();
        if modal && id != 0 && !show.line && !show.heading && !self.lasts(id, 0) {
            show.enabled = false;
        }
        Some(show)
    }
    /// the menus as the desktop has them (greyed or not as it was told), and what's in each
    fn told(&self) -> HashMap<i32, (Show, Vec<i32>)> {
        self.known.iter().filter_map(|(i, k)| Some((*i, (self.shown(*i, self.told_modal)?, k.1.clone())))).collect()
    }
    /// what's different from `before`
    fn since(&self, before: &HashMap<i32, (Show, Vec<i32>)>, modal: bool) -> News {
        let mut news = News::default();
        for (id, (_, inside)) in &self.known {
            // (one that's new: the menu it's in is different, then)
            let Some((show, was)) = before.get(id) else { continue };
            // (one that left and was hidden first is no news: unseen, it goes when the menu is next read. Being
            // read anew costs an open menu the item that's pointed at)
            if !was.iter().filter(|i| self.known.contains_key(i)).eq(inside) {
                news.menus.push(*id);
            }
            if let Some(now) = self.shown(*id, modal).filter(|now| now != show) {
                news.items.push((*id, now));
            }
        }
        news
    }
    /// a modal popup opened or closed
    pub fn modal(&mut self, on: bool) {
        if self.modal != on {
            self.modal = on;
            self.changed();
        }
    }
}

/// answers the desktop; gives what's to be run
pub fn answer(st: &St, a: Ask) -> Option<(usize, Function)> {
    match a {
        Ask::Opens { id, reply } => {
            let before = st.borrow().menus.told();
            let there = look(st, id);
            let m = &st.borrow().menus;
            // (whether a modal popup is open is told by `news`, of all menus at once)
            let _ = reply.send(there.then(|| Opened { read: !m.given.contains(&id), news: m.since(&before, m.told_modal) }));
        }
        Ask::Layout { id, depth, reply } => {
            let _ = reply.send(node(st, id, depth));
        }
        Ask::Unread { of, reply } => {
            let m = &st.borrow().menus;
            let menus = |id: &i32| m.known.get(id).filter(|(i, _)| i.show.menu && !i.show.hidden && !m.given.contains(id)).map(|_| *id);
            let _ = reply.send(m.known.get(&of).map(|k| k.1.iter().filter_map(menus).collect()).unwrap_or_default());
        }
        Ask::Items { ids, reply } => {
            let s = st.borrow();
            let all = |i: &&i32| ids.is_empty() || ids.contains(i);
            let m = &s.menus;
            let _ = reply.send(m.known.keys().filter(|i| all(i)).filter_map(|i| Some((*i, m.shown(*i, m.modal)?))).collect());
        }
        Ask::Clicked(id) => {
            let mut s = st.borrow_mut();
            // (it may change something mps doesn't hear of)
            s.menus.changed();
            s.menus.clicked.push(id);
            // (worked out now, with the modal popup in it: the desktop may click a copy from before)
            let works = s.menus.shown(id, s.menus.modal).is_some_and(|sh| sh.enabled);
            return s.menus.known.get(&id).filter(|_| works).and_then(|k| k.0.action.clone());
        }
    }
    None
}

impl Menus {
    /// a plugin's function reads this of the player
    pub fn reads(&mut self, property: &str) {
        if let Some(r) = self.reading.as_mut().filter(|r| !r.iter().any(|p| p == property)) {
            r.push(property.into());
        }
    }
    pub fn tells(&self) -> bool {
        self.reading.is_some()
    }
    /// something the bar may go by changed
    pub fn changed(&mut self) {
        let last = self.last;
        self.due.get_or_insert_with(|| last.map(|l| l + APART).max(Some(Instant::now() + SOON)).unwrap());
    }
    /// mpv told of this
    pub fn property(&mut self, id: u64) -> bool {
        let ours = self.watched.contains_key(&id);
        if ours {
            self.changed();
        }
        ours
    }
}

/// reads the bar again if it's time to, and tells the desktop what's different
pub fn news(st: &St) {
    let now = Instant::now();
    {
        let mut s = st.borrow_mut();
        if s.loading || s.menus.due.is_none_or(|d| d > now) {
            return;
        }
        s.menus.due = None;
        s.menus.last = Some(now);
        if s.menus.parts.iter().all(|p| p.title.is_none()) {
            s.menus.known.clear();
            s.menus.read.clear();
            s.menus.given.clear();
            s.out.send(Cmd::Menu(None));
            return;
        }
    }
    let (menus, before) = {
        let s = st.borrow();
        let m = &s.menus;
        let mut menus: Vec<i32> = m.read.iter().copied().collect();
        menus.sort();
        (menus, m.told())
    };
    // (a menu's number can be lower than that of the one it's in, but reading both does no harm;
    // those right in the bar come with it)
    let top: Vec<i32> = before.get(&0).map(|b| b.1.clone()).unwrap_or_default();
    for id in menus.iter().filter(|i| !top.contains(i)) {
        look(st, *id);
    }
    // (while a modal popup is open, a menu is greyed unless something in it lasts: every menu is read to know)
    for _ in 0..8 {
        let unread: Vec<i32> = {
            let s = st.borrow();
            if !s.menus.modal {
                break;
            }
            s.menus.known.iter().filter(|(i, k)| k.0.show.menu && !k.0.show.hidden && !s.menus.read.contains(i)).map(|(i, _)| *i).collect()
        };
        if unread.is_empty() {
            break;
        }
        for id in unread {
            look(st, id);
        }
    }
    let mut s = st.borrow_mut();
    let modal = s.menus.modal;
    let mut news = s.menus.since(&before, modal);
    // A click on something that can be checked changes it in the desktop's menu right away, whatever
    // came of it: that's told how it is in any case
    for id in std::mem::take(&mut s.menus.clicked) {
        if !news.items.iter().any(|i| i.0 == id) {
            news.items.extend(s.menus.shown(id, modal).map(|now| (id, now)));
        }
    }
    s.menus.told_modal = modal;
    if menus.is_empty() {
        news.menus.push(0);                                 // (nobody asked yet, or it's another menu altogether)
    }
    if !news.menus.is_empty() || !news.items.is_empty() {
        s.out.send(Cmd::Menu(Some(news)));
    }
}

/// takes a plugin's parts out
pub fn forget(s: &mut State, plugin: usize) {
    let theirs = |p: &Part| p.plugin == plugin || p.instead.iter().any(|i| i.1.0 == plugin);
    if s.menus.parts.iter().any(theirs) {
        s.menus.parts.retain(|p| p.plugin != plugin);
        for p in &mut s.menus.parts {
            p.instead.retain(|i| i.1.0 != plugin);
        }
        // (what the desktop has stays known, so what's gone leaves as any item does: `note`)
        for (item, _) in s.menus.known.values_mut() {
            item.sources.retain(|i| i.0 != plugin);
            item.action = item.action.take().filter(|a| a.0 != plugin);
        }
        s.menus.read.clear();
        s.menus.changed();
    }
}

// ---------------------------------------------------------------- for plugins

/// items as `shell.menu.add` takes them, with everything asked already; what's in another menu
/// is asked once that is wanted
fn tables(lua: &Lua, st: &St, items: Vec<Item>) -> mlua::Result<Table> {
    let out = lua.create_table()?;
    for i in items {
        if i.show.line {
            out.raw_push("-")?;
            continue;
        }
        let t = lua.create_table()?;
        if i.show.heading {
            t.raw_push(i.show.label)?;
            t.raw_set("heading", true)?;
            out.raw_push(t)?;
            continue;
        }
        t.raw_push(i.show.label)?;
        t.raw_set("key", i.show.key)?;
        t.raw_set("checked", i.show.checked)?;
        t.raw_set("radio", i.show.radio)?;
        t.raw_set("enabled", i.show.enabled)?;
        t.raw_set("icon", i.extra.icon)?;
        t.raw_set("hint", i.extra.hint)?;
        t.raw_set("dot", i.extra.dot)?;
        if !i.sources.is_empty() {
            let (st, sources) = (st.clone(), i.sources);
            t.raw_set("items", lua.create_function(move |lua, ()| tables(lua, &st, read(&st, &sources)))?)?;
        }
        if let Some(a) = i.action {
            let st = st.clone();
            // (run in its own plugin, once this one is done)
            t.raw_set("action", lua.create_function(move |_, ()| {
                st.borrow_mut().menus.chosen.push(a.clone());
                Ok(())
            })?)?;
        }
        out.raw_push(t)?;
    }
    Ok(out)
}

/// puts a part in one of the menus: `title` None is the one for a right click
fn add(lua: &Lua, st: &St, plugin: usize, title: Option<String>, items: Value, opts: Option<Table>) -> mlua::Result<Table> {
    let call = title.as_ref().map_or("context_menu.add".into(), |t| format!("menu.add(\"{t}\")"));
    let fail = |e| because(&call, e);
    let no = |what: String| Err(fail(mlua::Error::runtime(what)));
    let (mut order, mut name, mut line) = (None, None, true);
    for pair in opts.iter().flat_map(|o| o.pairs::<String, Value>()) {
        match pair? {
            (k, v) if k == "order" => match num(&v).filter(|n| n.is_finite()) {
                Some(n) => order = Some(n),
                None => return no("order must be a number".into()),
            },
            (k, Value::String(n)) if k == "name" => {
                let (owner, _, full) = styles::full_name(st, plugin, &n.to_string_lossy()).map_err(|e| fail(mlua::Error::runtime(format!("name: {e}"))))?;
                if owner != plugin || st.borrow().menus.parts.iter().any(|p| p.name.as_ref() == Some(&full) && p.title.is_some() == title.is_some()) {
                    return no(format!("the name \"{full}\" is taken"));
                }
                name = Some(full);
            }
            (k, _) if k == "name" => return no("name must be text".into()),
            (k, Value::Boolean(b)) if k == "line" => line = b,
            (k, _) if k == "line" => return no("line is true or false".into()),
            (k, _) => return no(format!("unknown option \"{k}\" (it takes order, name and line)")),
        }
    }
    check(st, plugin, &items).map_err(fail)?;
    let mut s = st.borrow_mut();
    let id = s.id();
    let at = order.unwrap_or(0.0);
    if let Some(other) = s.menus.parts.iter().find(|p| p.order == at && p.plugin != plugin && p.title.is_some() == title.is_some()) {
        let first = &s.plugins[other.plugin].name;
        log(&s.plugins[plugin].name, "warn", &format!("{call}: {first} has a part with the order {at} too, which comes first because it was made first; another order settles it"));
    }
    let after = s.menus.parts.partition_point(|p| p.order <= at);
    let in_bar = title.is_some();
    s.menus.parts.insert(after, Part { id, plugin, title, name, order: at, line, items, instead: vec![] });
    if in_bar {
        s.menus.changed();
    }
    drop(s);
    let st = st.clone();
    handle(lua, "remove", move || {
        let mut s = st.borrow_mut();
        s.menus.parts.retain(|p| p.id != id);
        if in_bar {
            s.menus.changed();
        }
    })
}

/// puts other items where a part with a name is (of the bar, or of the menu for a right click)
fn replace(lua: &Lua, st: &St, plugin: usize, in_bar: bool, name: String, items: Value) -> mlua::Result<Table> {
    let call = format!("{}.replace(\"{name}\")", if in_bar { "menu" } else { "context_menu" });
    let fail = |e| because(&call, e);
    let (owner, _, full) = styles::full_name(st, plugin, &name).map_err(|e| fail(mlua::Error::runtime(e)))?;
    check(st, plugin, &items).map_err(fail)?;
    let mut s = st.borrow_mut();
    let id = s.id();
    let Some(p) = s.menus.parts.iter_mut().find(|p| p.name.as_ref() == Some(&full) && p.title.is_some() == in_bar) else {
        let names: Vec<&str> = s.menus.parts.iter().filter(|p| p.plugin == owner && p.title.is_some() == in_bar).filter_map(|p| p.name.as_deref()).collect();
        return Err(fail(mlua::Error::runtime(format!("there's no such part (there {})", if names.is_empty() { "are none with a name".into() } else { format!("are {}", names.join(", ")) }))));
    };
    let before = p.instead.last().map(|i| i.1.0).filter(|p| *p != plugin);
    p.instead.push((id, (plugin, items, true)));
    if in_bar {
        s.menus.changed();
    }
    if let Some(b) = before {
        log(&s.plugins[plugin].name, "warn", &format!("{call}: {} replaced it too; this one counts, as it came last", s.plugins[b].name));
    }
    drop(s);
    let st = st.clone();
    handle(lua, "remove", move || {
        let mut s = st.borrow_mut();
        for p in &mut s.menus.parts {
            p.instead.retain(|i| i.0 != id);
        }
        if in_bar {
            s.menus.changed();
        }
    })
}

/// `shell.menu`, the bar
pub fn install(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    let menu = lua.create_table()?;
    let s = st.clone();
    menu.set("add", lua.create_function(move |lua, (title, items, opts): (String, Value, Option<Table>)| add(lua, &s, plugin, Some(title), items, opts))?)?;
    let s = st.clone();
    menu.set("replace", lua.create_function(move |lua, (name, items): (String, Value)| replace(lua, &s, plugin, true, name, items))?)?;
    let s = st.clone();
    menu.set("in_window", lua.create_function(move |_, on: bool| {
        s.borrow().out.send(Cmd::MenuInWindow(on));
        Ok(())
    })?)?;
    let s = st.clone();
    menu.set("update", lua.create_function(move |_, ()| {
        s.borrow_mut().menus.changed();
        Ok(())
    })?)?;
    Ok(menu)
}

/// `shell.context_menu`, for a right click
pub fn install_context(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    let menu = lua.create_table()?;
    let s = st.clone();
    menu.set("add", lua.create_function(move |lua, (items, opts): (Value, Option<Table>)| add(lua, &s, plugin, None, items, opts))?)?;
    let s = st.clone();
    menu.set("replace", lua.create_function(move |lua, (name, items): (String, Value)| replace(lua, &s, plugin, false, name, items))?)?;
    let s = st.clone();
    menu.set("items", lua.create_function(move |lua, ()| {
        let sources: Vec<Source> = s.borrow().menus.parts.iter().filter(|p| p.title.is_none()).map(Part::source).collect();
        tables(lua, &s, read(&s, &sources))
    })?)?;
    Ok(menu)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(s: &str) -> Vec<Item> {
        s.chars().map(|c| Item { show: Show { line: c == '-', heading: c == 'H', label: c.to_string(), ..Default::default() }, ..Default::default() }).collect()
    }
    fn said(v: Vec<Item>) -> String {
        v.iter().map(|i| i.show.label.as_str()).collect()
    }

    #[test]
    fn lines_and_headings() {
        assert_eq!(said(tidy(of("-a--b-"))), "a-b");
        assert_eq!(said(tidy(of("a-Hb"))), "aHb"); // (a heading has its own line)
        assert_eq!(said(tidy(of("Ha-H-b"))), "Ha-b"); // (one over nothing goes)
        assert_eq!(said(tidy(of("aH"))), "a");
        assert_eq!(said(tidy(of("HHa"))), "Ha");
        assert_eq!(said(tidy(of("-Ha"))), "Ha");
    }

    #[test]
    fn what_only_a_drawn_menu_shows() {
        let lua = Lua::new();
        let read = |code: &str, call: bool| Extra::read(&lua.load(code).eval::<Table>().unwrap(), "Speed", call);
        let some = |s: &str| Some(s.to_string());
        assert_eq!(read("{ 'Speed' }", true).unwrap(), Extra::default());
        assert_eq!(read("{ icon = 'speed', hint = function() return '2×' end, dot = 'accent' }", true).unwrap(), Extra { icon: some("speed"), hint: some("2×"), dot: some("accent") });
        // (where it's given, no function is called)
        assert_eq!(read("{ icon = 'speed', hint = function() error('called') end }", false).unwrap(), Extra { icon: some("speed"), ..Default::default() });
        for bad in ["{ icon = 5 }", "{ hint = true }", "{ dot = {} }", "{ dot = '#zz' }", "{ dot = function() return 'a colour' end }"] {
            assert!(read(bad, true).is_err(), "{bad}");
        }
    }

    #[test]
    fn modal_greys_all_but_always() {
        let item = |label: &str, menu: bool, always: bool| Item { show: Show { label: label.into(), enabled: true, menu, ..Default::default() }, always, ..Default::default() };
        let mut m = Menus::default();
        // the bar (0): File (1) › Plugins (3) › Quit (4, always), Open (5); Playback (2) › Next (6)
        m.known.insert(0, (item("", true, false), vec![1, 2]));
        m.known.insert(1, (item("File", true, false), vec![3, 5]));
        m.known.insert(2, (item("Playback", true, false), vec![6]));
        m.known.insert(3, (item("More", true, false), vec![4]));
        m.known.insert(4, (item("Quit", false, true), vec![]));
        m.known.insert(5, (item("Open", false, false), vec![]));
        m.known.insert(6, (item("Next", false, false), vec![]));
        let on = |m: &Menus, id: i32, modal: bool| m.shown(id, modal).unwrap().enabled;
        for id in 0..=6 {
            assert!(on(&m, id, false), "{id} without a modal popup");
        }
        let lasting: Vec<i32> = (0..=6).filter(|id| on(&m, *id, true)).collect();
        assert_eq!(lasting, vec![0, 1, 3, 4]);
        // (a disabled item stays so; a line and a heading aren't touched)
        m.known.get_mut(&4).unwrap().0.show.enabled = false;
        assert!(!on(&m, 4, true));
        m.known.insert(7, (Item { show: Show { line: true, ..Default::default() }, ..Default::default() }, vec![]));
        assert_eq!(m.shown(7, true).unwrap(), m.shown(7, false).unwrap());
    }
}
