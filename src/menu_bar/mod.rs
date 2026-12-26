//! The window's menu bar, given to the desktop to draw: it's told where on D-Bus the menu is (KDE's
//! appmenu protocol), and asks there what's in it (com.canonical.dbusmenu). Plasma shows it in its
//! Global Menu or under a button of the title bar. Where a desktop has nothing for it, nothing
//! here runs.
//!
//! What Plasma asks, and when, is in plasma-workspace's libdbusmenuqt/dbusmenuimporter.cpp: for a
//! menu that opens, AboutToShow and then, if told to, GetLayout, one level deep. Reading an open menu
//! takes all its items out and puts them back, which loses the one that's pointed at (its menu never
//! opens, or stays open), so it's told to only when something in it is different.

pub mod in_window;

use crate::desktop::bus::{self, said, Wake, Woken};
use crate::host::{trust::permission, Cmd, Msg, Out};
use crate::{App, Own};
use dbus::arg::{IterAppend, PropMap, RefArg, Variant};
use dbus::channel::Channel;
use dbus::{Message, MessageType, Path};
use smithay_client_toolkit::dispatch2::Dispatch2;
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};
use wayland_client::{globals::GlobalList, protocol::wl_surface::WlSurface, Connection, Proxy, QueueHandle};
use wayland_protocols_plasma::appmenu::client::{org_kde_kwin_appmenu::OrgKdeKwinAppmenu, org_kde_kwin_appmenu_manager::OrgKdeKwinAppmenuManager};

const PATH: &str = "/MenuBar";
const REGISTRAR: &str = "com.canonical.AppMenu.Registrar";
const MENU: &str = "com.canonical.dbusmenu";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// what an item looks like
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Show {
    pub label: String,
    pub key: Option<String>,
    /// on or off
    pub checked: Option<bool>,
    /// the one that's on, of several
    pub radio: Option<bool>,
    pub enabled: bool,
    /// a line between items
    pub line: bool,
    /// the title of the items after it (its label); it does nothing
    pub heading: bool,
    /// it opens a menu of its own
    pub menu: bool,
    /// it left the menu: it's there, unseen, until the desktop knows (host/api/menu.rs, `note`)
    pub hidden: bool,
}

pub struct Node {
    pub id: i32,
    pub show: Show,
    pub children: Vec<Node>,
}

/// what's different in the menu
#[derive(Default)]
pub struct News {
    /// these have other items, or another order
    pub menus: Vec<i32>,
    /// these look different
    pub items: Vec<(i32, Show)>,
}

/// a menu that opens
pub struct Opened {
    /// the desktop hasn't read it yet
    pub read: bool,
    pub news: News,
}

/// what the desktop wants of the menu; 0 is the bar itself
pub enum Ask {
    /// a menu opens. The answer: what's to be told of it first (None: there's no such menu)
    Opens { id: i32, reply: Sender<Option<Opened>> },
    /// the menus in this one that the desktop hasn't read yet
    Unread { of: i32, reply: Sender<Vec<i32>> },
    Layout { id: i32, depth: i32, reply: Sender<Option<Node>> },
    /// how these look (none named: all there are)
    Items { ids: Vec<i32>, reply: Sender<Vec<(i32, Show)>> },
    Clicked(i32),
}

// ---------------------------------------------------------------- the window's side

#[derive(Default)]
pub struct MenuBar {
    manager: Option<OrgKdeKwinAppmenuManager>,
    menu: Option<OrgKdeKwinAppmenu>,
    /// where it is on D-Bus, once it's there
    address: Option<String>,
    thread: Option<Wake<News>>,
    wanted: bool,
    /// the desktop shows menu bars. Only then is it told of ours: otherwise the bar is in the window
    /// (in_window/mod.rs), and there must never be two
    desktop: bool,
    said: bool,
}

impl MenuBar {
    pub fn new(globals: &GlobalList, qh: &QueueHandle<App>) -> MenuBar {
        MenuBar { manager: globals.bind(qh, 1..=2, Own).ok(), ..Default::default() }
    }

    /// there's a menu, and this is new in it; or there's none
    pub fn set(&mut self, news: Option<News>, to_host: &Sender<Msg>, out: &Out, window: &WlSurface, qh: &QueueHandle<App>) {
        self.wanted = news.is_some();
        if self.manager.is_none() {
            // (then nothing but the window can show it)
            if !std::mem::replace(&mut self.said, true) {
                out.send(Cmd::GlobalMenu(false));
            }
            return;
        }
        match (&self.thread, news) {
            (Some(w), Some(news)) => {
                w.send(news);
            }
            (None, Some(_)) => {
                let (wake, woken) = bus::wake();
                self.thread = Some(wake);
                let (to_host, out) = (to_host.clone(), out.clone());
                let _ = std::thread::Builder::new().name("menu".into()).spawn(move || {
                    if let Err(e) = serve(&to_host, &out, woken) {
                        eprintln!("[mps] no menu bar from the desktop: {e}");
                        out.send(Cmd::GlobalMenu(false));
                    }
                });
            }
            (_, None) => {}
        }
        self.show(window, qh);
    }

    /// the menu can be asked at this address on D-Bus
    pub fn at(&mut self, address: String, window: &WlSurface, qh: &QueueHandle<App>) {
        self.address = Some(address);
        self.show(window, qh);
    }

    /// whether the desktop shows menu bars now
    pub fn desktop(&mut self, shows: bool, window: &WlSurface, qh: &QueueHandle<App>) {
        self.desktop = shows;
        self.show(window, qh);
    }

    fn show(&mut self, window: &WlSurface, qh: &QueueHandle<App>) {
        match (&self.manager, &self.address, &self.menu) {
            (Some(m), Some(a), None) if self.wanted && self.desktop => {
                let menu = m.create(window, qh, Own);
                menu.set_address(a.clone(), PATH.into());
                self.menu = Some(menu);
            }
            (_, _, Some(menu)) if !(self.wanted && self.desktop) => {
                menu.release();
                self.menu = None;
            }
            _ => {}
        }
    }
}

impl Dispatch2<OrgKdeKwinAppmenuManager, App> for Own {
    fn event(&self, _: &mut App, _: &OrgKdeKwinAppmenuManager, _: <OrgKdeKwinAppmenuManager as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}
impl Dispatch2<OrgKdeKwinAppmenu, App> for Own {
    fn event(&self, _: &mut App, _: &OrgKdeKwinAppmenu, _: <OrgKdeKwinAppmenu as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}

// ---------------------------------------------------------------- D-Bus

/// answers the desktop until the connection goes
fn serve(to_host: &Sender<Msg>, out: &Out, news: Woken<News>) -> Result<(), String> {
    let bus = bus::open()?;
    let name = bus.unique_name().ok_or("the session bus gave no name")?.to_string();
    out.send(Cmd::MenuAt(name));
    // Whether anything shows it. The same question as Qt's (isDBusGlobalMenuAvailable in
    // qgenericunixtheme.cpp): Plasma has this name while a panel has the Global Menu, or a title bar
    // the button for it (its appmenu.cpp)
    let rule = format!("type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{REGISTRAR}'");
    let ask = |method: &str, arg: &str| Message::new_method_call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", method).unwrap().append1(arg);
    let wait = Duration::from_secs(2);
    bus.send_with_reply_and_block(ask("AddMatch", &rule), wait).map_err(said)?;
    let shown = bus.send_with_reply_and_block(ask("NameHasOwner", REGISTRAR), wait).map_err(said)?;
    out.send(Cmd::GlobalMenu(shown.read1().unwrap_or(false)));
    let mut menu = Menu { to_host, bus: &bus, revision: 1, bar_answered: None, held: vec![] };
    loop {
        while let Some(m) = bus.pop_message() {
            if m.msg_type() == MessageType::Signal && m.member().as_deref() == Some("NameOwnerChanged") {
                if let Ok((REGISTRAR, _, owner)) = m.read3::<&str, &str, &str>() {
                    out.send(Cmd::GlobalMenu(!owner.is_empty()));
                }
            }
            menu.handle(&m);
        }
        let wait = menu.release();
        for n in news.wait(&bus, wait) {
            menu.tell(n);
        }
        bus::pump(&bus)?;
    }
}

struct Menu<'a> {
    to_host: &'a Sender<Msg>,
    bus: &'a Channel,
    /// goes up with every change
    revision: u32,
    /// when the desktop was last answered about the bar itself opening
    bar_answered: Option<Instant>,
    /// answers to that which wait (`hold`), and until when
    held: Vec<(Instant, Message)>,
}

/// Plasma's Global Menu asks whether the bar itself (0) opens again as soon as it's answered, without an
/// end: once two of its menus were opened, the first counts as the bar (appmenuapplet.cpp, `trigger`: the
/// default action of `m_currentMenu`, which has no number, gets the menu), and an answer about the bar has
/// it ask about each menu in it (appmenumodel.cpp, `menuUpdated`). Any program's menu goes round so, some 600
/// times a second, and its buttons are made anew each time. Nothing waits for the answer, so one asked for
/// this soon after the last is kept for a while (QtDBus gives up after 25 s, which counts as an answer)
const AGAIN: Duration = Duration::from_secs(2);
const HOLD: Duration = Duration::from_secs(20);

impl Menu<'_> {
    /// asks the plugins' thread. None: it's busy with something else (it waits while a permission
    /// prompt is open)
    fn ask<T>(&self, what: impl FnOnce(Sender<T>) -> Ask) -> Option<T> {
        let (tx, rx) = channel();
        self.to_host.send(Msg::Menu(what(tx))).ok()?;
        rx.recv_timeout(Duration::from_secs(3)).ok()
    }

    /// an answer about the bar itself: now, or later if it was only just given
    fn hold(&mut self, answer: Message) -> Option<Message> {
        let now = Instant::now();
        if self.bar_answered.is_some_and(|t| now < t + AGAIN) {
            self.held.push((now + HOLD, answer));
            return None;
        }
        self.bar_answered = Some(now);
        Some(answer)
    }

    /// sends the answers that have waited long enough. Gives how long the next one still has to, in ms (-1: none)
    fn release(&mut self) -> i32 {
        let now = Instant::now();
        for (_, answer) in self.held.extract_if(.., |h| h.0 <= now) {
            self.bar_answered = Some(now);
            let _ = self.bus.send(answer);
        }
        self.held.iter().map(|h| (h.0 - now).as_millis() as i32 + 1).min().unwrap_or(-1)
    }

    fn tell(&mut self, news: News) {
        if !news.items.is_empty() {
            self.looks(&news.items);
        }
        for id in news.menus {
            self.changed(id);
        }
    }

    /// A menu opens: what's different in it is told, and the answer is whether it's to be read (None: there's no
    /// such menu). Then the signal for that is to follow: Plasma leaves out the next one after a yes
    fn opens(&mut self, id: i32) -> Option<bool> {
        let mut o = self.ask(|reply| Ask::Opens { id, reply }).flatten()?;
        let read = o.read || o.news.menus.contains(&id);
        o.news.menus.retain(|m| *m != id);
        self.tell(o.news);
        Some(read)
    }

    /// what's in a menu is to be asked for again
    fn changed(&mut self, id: i32) {
        self.revision += 1;
        let m = Message::new_signal(PATH, MENU, "LayoutUpdated").unwrap().append2(self.revision, id);
        let _ = self.bus.send(m);
    }

    /// these items look different
    fn looks(&self, items: &[(i32, Show)]) {
        let now: Vec<(i32, PropMap)> = items.iter().map(|(id, s)| (*id, look(s, &[]))).collect();
        let gone: Vec<(i32, Vec<&str>)> = now.iter().filter(|(_, p)| !p.contains_key("shortcut")).map(|(id, _)| (*id, vec!["shortcut"])).collect();
        let _ = self.bus.send(Message::new_signal(PATH, MENU, "ItemsPropertiesUpdated").unwrap().append2(now, gone));
    }

    fn clicked(&self, id: i32, event: &str) {
        if event == "clicked" && id & LINE == 0 && !permission::INPUT_BLOCKED.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = self.to_host.send(Msg::Menu(Ask::Clicked(id)));
        }
    }

    fn handle(&mut self, m: &Message) {
        if m.msg_type() != MessageType::MethodCall {
            return;
        }
        let (interface, member) = (m.interface(), m.member());
        let refuse = |name: &str, why: &str| m.error(&name.into(), &std::ffi::CString::new(why).unwrap_or_default());
        let bad = || refuse("org.freedesktop.DBus.Error.InvalidArgs", "those aren't its arguments");
        let gone = || refuse("org.freedesktop.DBus.Error.Failed", "there's no such menu now");
        let member = member.as_deref().unwrap_or_default();
        let mut then = vec![];
        let reply = match (interface.as_deref().unwrap_or(MENU), member) {
            _ if m.path() != Some(Path::from(PATH)) => refuse("org.freedesktop.DBus.Error.UnknownObject", "the menu is at /MenuBar"),
            (MENU, "AboutToShow") => match m.read1() {
                Ok(id) => {
                    let read = self.opens(id).unwrap_or(false);
                    if read {
                        then.push(id);
                    }
                    let answer = m.method_return().append1(read);
                    match if id == 0 && !read { self.hold(answer) } else { Some(answer) } {
                        Some(a) => a,
                        None => return,
                    }
                }
                Err(_) => bad(),
            },
            (MENU, "AboutToShowGroup") => match m.read1::<Vec<i32>>() {
                Ok(ids) => {
                    let opened: Vec<(i32, Option<bool>)> = ids.into_iter().map(|id| (id, self.opens(id))).collect();
                    let which = |what: Option<bool>| opened.iter().filter(|o| o.1 == what).map(|o| o.0).collect::<Vec<_>>();
                    then = which(Some(true));
                    m.method_return().append2(which(Some(true)), which(None))
                }
                Err(_) => bad(),
            },
            (MENU, "GetLayout") => match m.read3::<i32, i32, Vec<String>>() {
                Ok((id, depth, only)) => match self.ask(|reply| Ask::Layout { id, depth, reply }).flatten() {
                    Some(n) => {
                        // The menus in it are told to be read as well, once, so they're there at once when
                        // the pointer gets to them, and Plasma's search finds what's in them
                        if depth == 1 {
                            then = self.ask(|reply| Ask::Unread { of: id, reply }).unwrap_or_default();
                        }
                        let mut r = m.method_return().append1(self.revision);
                        layout(&mut IterAppend::new(&mut r), &n, &only);
                        r
                    }
                    None => gone(),
                },
                Err(_) => bad(),
            },
            (MENU, "GetGroupProperties") => match m.read2::<Vec<i32>, Vec<String>>() {
                Ok((ids, only)) => {
                    let (lines, mut ids): (Vec<i32>, Vec<i32>) = ids.into_iter().partition(|id| id & LINE != 0);
                    let asked = ids.clone();
                    // (a line goes with its heading)
                    ids.extend(lines.iter().map(|id| id & !LINE).filter(|id| !asked.contains(id)));
                    let all = self.ask(|reply| Ask::Items { ids, reply }).unwrap_or_default();
                    let mut out: Vec<(i32, PropMap)> =
                        all.iter().filter(|(id, _)| asked.contains(id) || asked.is_empty() && lines.is_empty()).map(|(id, s)| (*id, look(s, &only))).collect();
                    let hidden = |id: i32| all.iter().any(|(i, s)| *i == id & !LINE && s.hidden);
                    out.extend(lines.into_iter().map(|id| (id, line(hidden(id), &only))));
                    m.method_return().append1(out)
                }
                Err(_) => bad(),
            },
            (MENU, "GetProperty") => match m.read2::<i32, String>() {
                Ok((id, name)) => {
                    let s = self.ask(|reply| Ask::Items { ids: vec![id & !LINE], reply }).and_then(|mut v| v.pop());
                    let s = if id & LINE != 0 { s.map(|(_, s)| (id, Show { line: true, hidden: s.hidden, ..Default::default() })) } else { s };
                    match s.and_then(|(_, s)| look(&s, std::slice::from_ref(&name)).remove(&name)) {
                        Some(v) => m.method_return().append1(v),
                        None => gone(),
                    }
                }
                Err(_) => bad(),
            },
            (MENU, "Event") => {
                let mut i = m.iter_init();
                match (i.read::<i32>(), i.read::<String>()) {
                    (Ok(id), Ok(event)) => {
                        self.clicked(id, &event);
                        m.method_return()
                    }
                    _ => bad(),
                }
            }
            (MENU, "EventGroup") => match m.read1::<Vec<(i32, String, Variant<Box<dyn RefArg>>, u32)>>() {
                Ok(events) => {
                    for (id, event, _, _) in events {
                        self.clicked(id, &event);
                    }
                    m.method_return().append1(Vec::<i32>::new())
                }
                Err(_) => bad(),
            },
            (PROPERTIES, "GetAll") => m.method_return().append1(about()),
            (PROPERTIES, "Get") => match m.read2::<String, String>().ok().and_then(|(_, k)| about().remove(&k)) {
                Some(v) => m.method_return().append1(v),
                None => refuse("org.freedesktop.DBus.Error.UnknownProperty", "the menu has Version, Status, TextDirection and IconThemePath"),
            },
            ("org.freedesktop.DBus.Peer", "Ping") => m.method_return(),
            ("org.freedesktop.DBus.Introspectable", "Introspect") => m.method_return().append1(include_str!("dbusmenu.xml")),
            _ => refuse("org.freedesktop.DBus.Error.UnknownMethod", "the menu has no such method"),
        };
        if !m.get_no_reply() {
            let _ = self.bus.send(reply);
        }
        for id in then {
            self.changed(id);
        }
    }
}

fn v(x: impl RefArg + 'static) -> Variant<Box<dyn RefArg>> {
    Variant(Box::new(x))
}

/// the menu's own properties
fn about() -> PropMap {
    let p = [("Version", v(3u32)), ("Status", v("normal".to_string())), ("TextDirection", v("ltr".to_string())), ("IconThemePath", v(Vec::<String>::new()))];
    p.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// an item's properties (`only`: these, if any are named). What's left out is as usual: enabled,
/// visible, no menu
fn look(s: &Show, only: &[String]) -> PropMap {
    let mut p = PropMap::new();
    let mut set = |k: &str, x| {
        if only.is_empty() || only.iter().any(|o| o == k) {
            p.insert(k.into(), x);
        }
    };
    // (always said: an item that comes back must be shown again)
    set("visible", v(!s.hidden));
    if s.line {
        set("type", v("separator".to_string()));
        return p;
    }
    // (a heading is a greyed item after a line, numbered LINE + its own: dbusmenu has no titles, and a
    // line with a label, which Qt draws as a section, loses the title in styles such as Kvantum)
    if s.heading {
        set("label", v(s.label.replace('_', "__")));
        set("enabled", v(false));
        return p;
    }
    // (a single _ would underline the letter after it)
    if !s.label.is_empty() {
        set("label", v(s.label.replace('_', "__")));
    }
    if s.menu {
        set("children-display", v("submenu".to_string()));
    }
    set("enabled", v(s.enabled));
    let mark = |kind: &str| v(kind.to_string());
    if let Some(on) = s.checked.or(s.radio) {
        set("toggle-type", mark(if s.checked.is_some() { "checkmark" } else { "radio" }));
        set("toggle-state", v(on as i32));
    }
    if let Some(k) = s.key.as_deref().and_then(shortcut) {
        set("shortcut", v(vec![k]));
    }
    p
}

/// the line before a heading: its number with this added
const LINE: i32 = 1 << 30;

/// the line before a heading, hidden with it
fn line(hidden: bool, only: &[String]) -> PropMap {
    look(&Show { line: true, hidden, ..Default::default() }, only)
}

/// writes an item and what's in it: (ia{sv}av)
fn layout(to: &mut IterAppend, n: &Node, only: &[String]) {
    to.append_struct(|i| {
        i.append(n.id);
        i.append(look(&n.show, only));
        i.append_array(&"v".into(), |i| {
            for (k, c) in n.children.iter().enumerate() {
                if c.show.heading && k > 0 {
                    i.append_variant(&"(ia{sv}av)".into(), |i| {
                        i.append_struct(|i| {
                            i.append(LINE | c.id);
                            i.append(line(c.show.hidden, only));
                            i.append_array(&"v".into(), |_| {});
                        })
                    });
                }
                i.append_variant(&"(ia{sv}av)".into(), |i| layout(i, c, only));
            }
        });
    });
}

/// a key as the desktop writes it ("Ctrl+S" for us is Control, Shift, s there); None for one Qt has
/// no name for. Its names: QKeySequence's, but for the ones in dbusmenushortcut_p.cpp
pub fn shortcut(key: &str) -> Option<Vec<String>> {
    let mut out = vec![];
    let mut rest = key;
    while let Some((m, r)) = rest.split_once('+').filter(|(_, r)| !r.is_empty()) {
        out.push(match m {
            "Ctrl" => "Control",
            "Alt" | "Shift" | "Super" => m,
            _ => return None,
        }.to_string());
        rest = r;
    }
    let mut chars = rest.chars();
    let one = chars.next().filter(|_| chars.next().is_none());
    let name = match (one, rest) {
        (Some('+'), _) => "plus".into(),
        (Some('-'), _) => "minus".into(),
        (Some(c), _) => {
            if c.is_uppercase() {
                out.push("Shift".into());
            }
            c.to_uppercase().to_string()
        }
        (_, "Enter") => "Return".into(),
        (_, "Escape") => "Esc".into(),
        (_, "Delete") => "Del".into(),
        (_, "Insert") => "Ins".into(),
        (_, "PageUp") => "PgUp".into(),
        (_, "PageDown") => "PgDown".into(),
        (_, "Space" | "Tab" | "Backspace" | "Home" | "End" | "Left" | "Right" | "Up" | "Down" | "Menu" | "Print" | "Pause") => rest.into(),
        (_, k) if k.strip_prefix('F').is_some_and(|n| n.parse::<u8>().is_ok()) => rest.into(),
        _ => return None,
    };
    out.push(name);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_as_the_desktop_writes_them() {
        let k = |s| shortcut(s).map(|v| v.join(" "));
        assert_eq!(k("Space").unwrap(), "Space");
        assert_eq!(k("s").unwrap(), "S");
        assert_eq!(k("S").unwrap(), "Shift S");
        assert_eq!(k("Ctrl+o").unwrap(), "Control O");
        assert_eq!(k("Ctrl++").unwrap(), "Control plus");
        assert_eq!(k("+").unwrap(), "plus");
        assert_eq!(k("Ctrl+Alt+Shift+PageUp").unwrap(), "Control Alt Shift PgUp");
        assert_eq!(k("F11").unwrap(), "F11");
        assert_eq!(k("#").unwrap(), "#");
        assert_eq!(k("MediaPlayPause"), None);
        assert_eq!(k("Keysym:0x1008ff12"), None);
    }
}
