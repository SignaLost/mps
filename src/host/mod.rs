//! The plugin host: one thread that owns every plugin's Luau state, delivers events to
//! them, runs their timers, and passes what they ask of the window to the main thread.
//!
//! Everything a plugin does happens on this thread, one callback at a time, so a plugin
//! never sees two of its callbacks run at once.

pub mod api;
pub mod plugins;
pub mod trust;
mod input;
mod msg;
mod state;

use crate::host::plugins::watchdog;
use crate::host::trust::loads;
use crate::mpv::Handle;
use crate::ui::TextInput;
use input::pointer::{Selecting, UiDrag, UiPress, UiPull, VideoPress};
use mlua::{Function, Lua, MultiValue};
use smithay_client_toolkit::seat::pointer::CursorIcon;
use state::Incoming;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};
pub use msg::{Cmd, Initial, Msg, Out, Paths, PointerKind, Wake, WinState};
pub(crate) use state::{log, Bind, HookHandler, State, Topic};

/// the longest a stream of messages may hold up the work that goes by the layout (`after_batch`)
const BATCH: Duration = Duration::from_millis(4);

struct Host {
    st: Rc<RefCell<State>>,
    luas: Vec<Option<Lua>>,
    quit_done: bool,
    /// the pointer in interface units
    ui_ptr: (f32, f32),
    ui_inside: bool,
    /// the buttons held down over elements, the first one first
    presses: Vec<UiPress>,
    drag: Option<UiDrag>,
    pull: Option<UiPull>,
    /// the box the wheel scrolled last, and when
    wheel: Option<(crate::ui::Id, Instant)>,
    last_click: Option<(crate::ui::Id, Option<&'static str>, Instant)>,
    selecting: Option<Selecting>,
    /// the last press on the video itself
    video_press: Option<VideoPress>,
    /// the frame plugins last heard of
    frame_at: Option<Instant>,
    /// this button's press closed a popup: its release does nothing
    swallowed: Option<&'static str>,
    /// whether the pointer's position is known (the window may have moved under it)
    whereabouts: input::pointer::Whereabouts,
    /// what's dragged over the window from another program
    incoming: Option<Incoming>,
    /// the last press in an input: when, and the how manieth in a row
    last_press: Option<(crate::ui::Id, Instant, u32)>,
    /// the last press was for what's under it: it closed a popup, or an element there has something for that button
    press_used: bool,
    /// the mouse buttons held down as keys, by their codes
    mouse_keys: Vec<u32>,
    /// keys whose press the interface took (their release isn't for anyone else either)
    keys_taken: Vec<u32>,
    /// what the window was told last
    told_cursor: CursorIcon,
    /// nothing has happened since the last picture but the playing position moving on
    only_position: bool,
    told_input: Option<TextInput>,
    /// the interface's size in units, as plugins were told it
    told_size: (f32, f32),
    /// the window as plugins last heard of it
    told_window: msg::WinState,
    /// when plugins may hear of another size (see `tell_sizes`)
    next_size: Instant,
}

pub fn run(mpv: Handle, rx: Receiver<Msg>, to_host: std::sync::mpsc::Sender<Msg>, out: Out, paths: Paths, args: Vec<String>) {
    watchdog::on_host_thread();
    let trust = trust::permission::Trust::load(&paths.config);
    let st = Rc::new(RefCell::new(State {
        mpv,
        out: out.clone(),
        paths,
        args,
        start: Instant::now(),
        next_id: 0,
        plugins: Vec::new(),
        subs: Vec::new(),
        binds: Vec::new(),
        timers: BTreeMap::new(),
        timer_info: HashMap::new(),
        observers: HashMap::new(),
        position: Default::default(),
        replies: HashMap::new(),
        channel_queue: VecDeque::new(),
        window: WinState { scale: 1.0, ..Default::default() },
        shared_pictures: HashMap::new(),
        initial: Initial::default(),
        loading: true,
        pointer: (-1.0, -1.0, false),
        quit_requested: false,
        held: None,
        repeat: (Duration::from_millis(600), Some(Duration::from_millis(40))),
        ui: crate::ui::Ui::new(),
        ui_handlers: Vec::new(),
        styles: Vec::new(),
        finders: Vec::new(),
        named: Vec::new(),
        unsettled: Vec::new(),
        menus: Default::default(),
        settings: Default::default(),
        awake: Default::default(),
        loads: Default::default(),
        titled: None,
        hooks: HashMap::new(),
        pending_hooks: HashMap::new(),
        trust,
        prompted: false,
        to_host,
        notes: HashMap::new(),
        plugin_queue: vec![],
        icons: Default::default(),
        ready: false,
        answers: HashMap::new(),
        picked: vec![],
        workers: Default::default(),
        programs: Default::default(),
        watches: Default::default(),
        requests: Default::default(),
        pictures: Default::default(),
        dialog: None,
        window_handle: None,
        color_scheme: crate::desktop::scheme::now(),
        now_playing: Default::default(),
        sounds: Default::default(),
        images: HashMap::new(),
        video_shaders: Default::default(),
        ahead: None,
        shaders: Default::default(),
    }));
    // Files and folders given on the command line count as picked by the user, as dropped ones do: the paths
    // that exist, canonical (an address like "https://..." or "dvd://" is no file)
    let given: Vec<std::path::PathBuf> = st.borrow().args.iter().filter(|a| !a.contains("://")).filter_map(|a| std::fs::canonicalize(a).ok()).collect();
    for p in given {
        st.borrow_mut().pick(None, &p.to_string_lossy(), false);
    }
    // (what mpv opens for plugins keeps to their rights: trust/loads.rs)
    {
        let s = st.borrow();
        for (id, name) in [(loads::ON_LOAD, "on_load"), (loads::ON_LOAD_FAIL, "on_load_fail")] {
            if let Err(e) = s.mpv.hook_add(id, name, loads::PRIORITY) {
                log("mps", "error", &format!("couldn't watch what mpv opens ({name}): {e}"));
            }
        }
    }
    {
        let mut s = st.borrow_mut();
        let args = s.args.clone();
        loads::users(&mut s, &args);
        loads::setup(&mut s);
    }
    let mut host = Host { st, luas: Vec::new(), quit_done: false, ui_ptr: (-1.0, -1.0), ui_inside: false, presses: vec![], drag: None, pull: None, wheel: None, video_press: None, frame_at: None, last_click: None,
        selecting: None, swallowed: None, whereabouts: Default::default(), incoming: None, last_press: None, press_used: false, mouse_keys: vec![], keys_taken: vec![], told_cursor: CursorIcon::Default, only_position: true, told_input: None, told_size: (0.0, 0.0), told_window: Default::default(), next_size: Instant::now() };
    host.load_plugins();
    api::ui::update_under(&mut host.st.borrow_mut());
    let initial = {
        let mut s = host.st.borrow_mut();
        s.loading = false;
        let i = s.initial.clone();
        s.window.width = i.width;
        s.window.height = i.height;
        s.window.normal_width = i.width;
        s.window.normal_height = i.height;
        s.window.maximized = i.maximized;
        s.window.fullscreen = i.fullscreen;
        s.ui.set_window(i.width as f32, i.height as f32);
        i
    };
    // (plugins read the size while loading: what changes it from here on is news)
    host.told_size = host.st.borrow().ui.size();
    host.told_window = host.st.borrow().window.clone();
    out.send(Cmd::Initial(initial));
    if !host.st.borrow().awake.is_empty() {
        out.send(Cmd::KeepAwake(true));
    }
    host.run_loop(rx);
    host.st.borrow_mut().video_shaders.clean_up();
    // (the plugins' states go before the player does)
    host.st.borrow_mut().subs.clear();
    host.st.borrow_mut().menus = Default::default();
    host.luas.clear();
}

impl Host {
    /// true if it returned something other than false or nil
    fn call(&self, plugin: usize, func: &Function, args: impl FnOnce(&Lua) -> mlua::Result<MultiValue>) -> bool {
        let Some(Some(lua)) = self.luas.get(plugin) else { return false };
        let r = {
            let _running = watchdog::running(plugin);
            // (a mistake in mps that a plugin ran into isn't the end of all of them)
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| args(lua).and_then(|a| func.call::<mlua::Value>(a))))
                .unwrap_or_else(|_| Err(mlua::Error::runtime("this ran into a mistake in mps (the lines above say where)")))
        };
        watchdog::after(lua, plugin, &r);
        match r {
            Ok(v) => !matches!(v, mlua::Value::Nil | mlua::Value::Boolean(false)),
            Err(e) => {
                log(&self.plugin_name(plugin), "error", &e.to_string());
                false
            }
        }
    }

    /// calls every subscriber of a topic (args are built for each plugin's own state)
    fn fire(&self, topic: &Topic, args: impl Fn(&Lua) -> mlua::Result<MultiValue>) {
        self.fire_some(topic, None, args)
    }

    /// (`only`: just these plugins hear it)
    fn fire_some(&self, topic: &Topic, only: Option<&[usize]>, args: impl Fn(&Lua) -> mlua::Result<MultiValue>) {
        self.fire_each(topic, only, |lua, _| args(lua))
    }

    /// the same, with args made for each plugin that hears it (what it may know)
    fn fire_each(&self, topic: &Topic, only: Option<&[usize]>, args: impl Fn(&Lua, usize) -> mlua::Result<MultiValue>) {
        let mut subs: Vec<(i64, u64, usize, Function)> = self
            .st
            .borrow()
            .subs
            .iter()
            .filter(|s| s.topic.hears(topic) && only.is_none_or(|o| o.contains(&s.plugin)))
            .map(|s| (s.priority, s.id, s.plugin, s.func.clone()))
            .collect();
        subs.sort_by_key(|s| std::cmp::Reverse(s.0));
        // (one that returned true stops those of a lower priority)
        let mut stop = None;
        for (priority, id, p, f) in subs {
            if stop.is_some_and(|s| priority < s) {
                break;
            }
            // (an earlier callback may have removed this one)
            if !self.st.borrow().subs.iter().any(|s| s.id == id) {
                continue;
            }
            if self.call(p, &f, |lua| args(lua, p)) {
                stop = Some(priority);
            }
        }
    }

    fn no_args(_: &Lua) -> mlua::Result<MultiValue> {
        Ok(MultiValue::new())
    }

    fn run_loop(&mut self, rx: Receiver<Msg>) {
        let mut waiting: VecDeque<Msg> = VecDeque::new();
        // (a steady stream of messages mustn't hold up the picture)
        let mut batched = Instant::now();
        loop {
            self.after_callbacks();
            waiting.extend(rx.try_iter());
            if waiting.is_empty() || batched.elapsed() >= BATCH {
                self.after_batch();
                batched = Instant::now();
            }
            let size = (!self.quit_done && self.size_waits()).then_some(self.next_size);
            let deadline = {
                let st = self.st.borrow();
                let t = st.timers.keys().next().map(|k| k.0);
                let r = st.held.as_ref().filter(|h| st.repeats_every(h.code).is_some()).map(|h| h.next);
                // (while something scrolls, what's under a still pointer changes)
                let s = (self.ui_inside && st.ui.scrolling()).then(|| Instant::now() + Duration::from_millis(16));
                [t, r, s, size, st.ui.step_due(), st.menus.due, st.settings.due].into_iter().flatten().min()
            };
            waiting.extend(rx.try_iter());
            let msg = match deadline {
                _ if !waiting.is_empty() => waiting.pop_front(),
                Some(d) => match rx.recv_timeout(d.saturating_duration_since(Instant::now())) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => return,
                },
            };
            if let Some(m) = msg {
                // (a mouse can move up to 1000 times a second: one that has moved on since is
                // only followed to where it is now)
                if matches!(m, Msg::Pointer { kind: PointerKind::Move, .. }) {
                    waiting.extend(rx.try_iter());
                    let next = waiting.iter().find_map(|w| if let Msg::Pointer { kind, .. } = w { Some(*kind) } else { None });
                    if next == Some(PointerKind::Move) {
                        continue;
                    }
                }
                if matches!(m, Msg::Step { .. }) {
                    waiting.extend(rx.try_iter());
                    if waiting.iter().any(|w| matches!(w, Msg::Step { .. })) {
                        continue;
                    }
                }
                if matches!(m, Msg::DropOver { .. }) {
                    waiting.extend(rx.try_iter());
                    if let Some(Msg::DropOver { .. }) = waiting.front() {
                        continue;
                    }
                }
                if matches!(m, Msg::Exit) {
                    return;
                }
                if !self.quit_done {
                    self.only_position &= matches!(m, Msg::Property { id, .. } if self.st.borrow().position.contains(&id));
                    self.handle(m);
                    self.stop_runaways();
                } else if let Msg::Hook { id, .. } = m {
                    // (after quitting, nothing handles hooks: the player must not wait)
                    self.st.borrow().mpv.hook_continue(id);
                }
            }
            if !self.quit_done {
                self.run_timers();
                self.run_repeat();
                self.stop_runaways();
                let mut st = self.st.borrow_mut();
                let now = Instant::now();
                if st.ui.step_due().is_some_and(|d| d <= now) {
                    st.ui.step(now);
                }
            }
        }
    }

    /// the elements that want to hear of frames and can be seen
    fn framers(st: &State, now: Instant) -> Vec<crate::ui::Id> {
        let mut ids: Vec<crate::ui::Id> = vec![];
        for h in st.ui_handlers.iter().filter(|h| h.event == "frame") {
            if !ids.contains(&h.elem) && st.ui.on_screen(h.elem, now) {
                ids.push(h.elem);
            }
        }
        ids
    }

    /// tells plugins about the frame that will be drawn at `at`
    fn frame(&mut self, at: Instant, period: Duration) {
        let last = self.frame_at.unwrap_or(at);
        if at <= last && self.frame_at.is_some() {
            return;
        }
        // (after a pause it starts anew: no leap over the time nobody saw)
        let gap = at - last;
        let dt = if gap.is_zero() || gap > Duration::from_millis(250) { period } else { gap }.as_secs_f64();
        self.frame_at = Some(at);
        let (time, ids) = {
            let st = self.st.borrow();
            (at.saturating_duration_since(st.start).as_secs_f64(), Self::framers(&st, at))
        };
        self.fire(&Topic::Shell("frame".into()), |lua| {
            let e = lua.create_table()?;
            e.set("dt", dt)?;
            e.set("time", time)?;
            Ok(MultiValue::from_vec(vec![mlua::Value::Table(e)]))
        });
        for id in ids {
            self.ui_fire(&[id], "frame", false, &|_, e| {
                e.set("dt", dt)?;
                e.set("time", time)
            });
        }
    }

    /// work queued by a callback, done before the next message is handled: messages between
    /// plugins, chosen menu items, settings that changed, a quit request, elements that were looked
    /// for, popups that closed and the focus. The rest waits for `after_batch`
    fn after_callbacks(&mut self) {
        // a message sent by a settings observer or a menu item goes out now, not with the next
        // message (rounds are bounded, so plugins answering each other can't hold the host)
        for _ in 0..16 {
            loop {
                let next = self.st.borrow_mut().channel_queue.pop_front();
                let Some((chan, msg, data)) = next else { break };
                let topic = Topic::Channel(chan, msg);
                self.fire(&topic, |lua| {
                    Ok(MultiValue::from_vec(vec![api::settings::plain(lua, &data)?]))
                });
            }
            let chosen = std::mem::take(&mut self.st.borrow_mut().menus.chosen);
            for (p, f) in chosen {
                self.call(p, &f, Self::no_args);
            }
            api::settings::news(self);
            let st = self.st.borrow();
            if st.channel_queue.is_empty() && st.menus.chosen.is_empty() {
                break;
            }
        }
        if self.st.borrow().settings.due.is_some_and(|d| d <= Instant::now()) {
            api::settings::write(&mut self.st.borrow_mut());
        }
        if self.st.borrow().quit_requested && !self.quit_done {
            self.quit();
        }
        if self.quit_done {
            return;
        }
        if std::mem::take(&mut self.st.borrow_mut().prompted) {
            // (a press or release may have been dropped while the prompt was open)
            self.presses.clear();
            self.drag = None;
            self.pull = None;
            self.selecting = None;
            self.swallowed = None;
            self.mouse_keys_lost();
            self.st.borrow_mut().ui.set_pressed(vec![]);
        }
        // (one that's looked for may be made in such a function)
        for _ in 0..4 {
            let news = api::ui::styles::news(&mut self.st.borrow_mut());
            if news.is_empty() {
                break;
            }
            for (p, f, id) in news {
                if self.st.borrow().ui.exists(id) {
                    self.call(p, &f, |lua| Ok(MultiValue::from_vec(vec![api::ui::el(lua, &self.st, p, id)?])));
                }
            }
        }
        self.ui_popup_news();
        self.ui_focus_news();
    }

    /// what goes by the layout, once the messages there are have been handled: style functions,
    /// scrolling, what's under the pointer, the cursor, and the picture for the drawing thread
    /// the interface's size in units changed: the window's size, or shell.ui.scale
    fn ui_resized(&mut self) {
        // (a handler may change the scale again)
        // (a new scale tells once it's there)
        if self.st.borrow_mut().ui.scale_moving() {
            return;
        }
        for _ in 0..4 {
            let now = self.st.borrow().ui.size();
            if now == self.told_size {
                return;
            }
            self.told_size = now;
            self.fire(&Topic::Ui("resize".into()), |_| Ok(MultiValue::from_vec(vec![mlua::Value::Number(now.0 as f64), mlua::Value::Number(now.1 as f64)])));
        }
    }

    /// plugins hear how the window is now
    fn tell_window(&mut self) {
        let w = self.st.borrow().window.clone();
        let old = std::mem::replace(&mut self.told_window, w.clone());
        if old == w {
            return;
        }
        let mut changed: Vec<&str> = Vec::new();
        macro_rules! cmp {
            ($($f:ident),*) => { $( if old.$f != w.$f { changed.push(stringify!($f)); } )* };
        }
        cmp!(width, height, scale, maximized, fullscreen, focused, resizing, tiled, suspended, normal_width, normal_height, bounds, screen, screen_refresh, on_top, shown);
        if old.width != w.width || old.height != w.height {
            self.fire(&Topic::Window("resize".into()), |_| {
                Ok(MultiValue::from_vec(vec![mlua::Value::Number(w.width as f64), mlua::Value::Number(w.height as f64)]))
            });
        }
        self.fire(&Topic::Window("change".into()), |lua| {
            let t = lua.create_table()?;
            for c in &changed {
                t.set(*c, true)?;
            }
            Ok(MultiValue::from_vec(vec![mlua::Value::Table(t)]))
        });
    }

    /// a size is waiting for plugins to hear of it
    fn size_waits(&self) -> bool {
        let mut st = self.st.borrow_mut();
        st.window != self.told_window || !st.ui.scale_moving() && st.ui.size() != self.told_size
    }

    /// Plugins hear of another size no more often than they can keep up with: what they do then takes a third of the time at
    /// most (else the watchdog stops one that lays much out while the window is resized), and there's no use in more
    /// than two for each picture on the screen. The last size always gets there.
    fn tell_sizes(&mut self) {
        if Instant::now() < self.next_size || !self.size_waits() {
            return;
        }
        let began = Instant::now();
        self.tell_window();
        self.ui_resized();
        let took = began.elapsed();
        let period = Duration::from_secs_f64(1.0 / self.st.borrow().window.screen_refresh.filter(|hz| *hz >= 1.0).unwrap_or(60.0));
        self.next_size = began + (period / 2).max(took * 3);
    }

    fn after_batch(&mut self) {
        {
            // (the menu bar's items are greyed while a modal popup is open)
            let mut st = self.st.borrow_mut();
            let modal = st.ui.modal();
            st.menus.modal(modal);
        }
        api::menu::news(&self.st);
        api::now_playing::news(&mut self.st.borrow_mut());
        if self.quit_done {
            return;
        }
        api::ui::styles::settle(&self.st, &self.luas);
        self.tell_sizes();
        self.ui_popup_news();
        self.ui_focus_news();
        // (a handler may scroll or add something again)
        for _ in 0..4 {
            let moved = self.st.borrow_mut().ui.scrolled();
            if moved.is_empty() {
                break;
            }
            for id in moved {
                self.ui_scrolled(id);
            }
        }
        // (things moved under a still pointer: hover follows them)
        for _ in 0..4 {
            if !self.ui_inside || !self.whereabouts.known() || self.drag.is_some() || self.pull.as_ref().is_some_and(|p| p.pulling.is_some()) {
                break;
            }
            let chain = {
                let mut st = self.st.borrow_mut();
                st.ui.layout();
                // (what doesn't reach the pointer is skipped; the picture uses it too)
                st.ui.fresh_reach();
                st.ui.hit(self.ui_ptr.0, self.ui_ptr.1)
            };
            if chain == self.st.borrow().ui.hovered {
                break;
            }
            self.ui_hover(chain);
        }
        self.ui_focus_news();
        let (shape, input) = {
            let mut st = self.st.borrow_mut();
            let over = if let Some(s) = &self.selecting { vec![s.elem] } else if let Some(d) = &self.drag { vec![d.elem] } else { st.ui.hovered.clone() };
            let shape = over.iter().find_map(|i| st.ui.elems.get(i)?.cursor).unwrap_or(CursorIcon::Default);
            (shape, st.ui.text_input())
        };
        if shape != self.told_cursor {
            self.told_cursor = shape;
            self.st.borrow().out.send(Cmd::CursorShape(shape));
        }
        if input != self.told_input {
            self.told_input = input.clone();
            self.st.borrow().out.send(Cmd::TextInput(input));
        }
        api::ui::styles::settle(&self.st, &self.luas);
        let mut st = self.st.borrow_mut();
        let mut news = st.ui.publish();
        // (what can be seen goes by the layout)
        let wanted = st.subs.iter().any(|s| matches!(&s.topic, Topic::Shell(n) if n == "frame")) || !Self::framers(&st, Instant::now()).is_empty();
        if wanted != st.ui.frames {
            st.ui.frames = wanted;
            st.ui.dirty_paint();
            news |= st.ui.publish();
        }
        if news {
            if self.only_position {
                crate::render::invalidate_with_video();
            } else {
                crate::render::interface_changed();
            }
        }
        drop(st);
        self.only_position = true;
    }

    /// calls the handlers of `event` on each element of the chain, innermost first,
    /// until one returns true (only the first element unless `bubble`); true if one did
    fn ui_fire(&self, chain: &[crate::ui::Id], event: &str, bubble: bool, extra: &dyn Fn(&Lua, &mlua::Table) -> mlua::Result<()>) -> bool {
        self.ui_fire_button(chain, event, "left", bubble, extra)
    }

    /// the same for an event of one of the mouse's buttons
    fn ui_fire_button(&self, chain: &[crate::ui::Id], event: &str, button: &str, bubble: bool, extra: &dyn Fn(&Lua, &mlua::Table) -> mlua::Result<()>) -> bool {
        let Some(&target) = chain.first() else { return false };
        chain.iter().take(if bubble { chain.len() } else { 1 }).any(|&id| self.ui_fire_button_on(id, target, event, button, extra))
    }

    /// calls the handlers of `event` on one element; true if one returned true
    fn ui_fire_on(&self, id: crate::ui::Id, target: crate::ui::Id, event: &str, extra: &dyn Fn(&Lua, &mlua::Table) -> mlua::Result<()>) -> bool {
        // (handlers of events that have no button count as the left one's)
        self.ui_fire_button_on(id, target, event, "left", extra)
    }

    fn ui_fire_button_on(&self, id: crate::ui::Id, target: crate::ui::Id, event: &str, button: &str, extra: &dyn Fn(&Lua, &mlua::Table) -> mlua::Result<()>) -> bool {
        let mut hs: Vec<(i64, u64, usize, Function)> =
            self.st.borrow().ui_handlers.iter().filter(|h| h.elem == id && h.event == event && h.hears(button)).map(|h| (h.priority, h.id, h.plugin, h.func.clone())).collect();
        // (the highest priority first, then in the order they were made)
        hs.sort_by_key(|h| std::cmp::Reverse(h.0));
        let rect = self.st.borrow().ui.absolute(id).unwrap_or_default();
        // (one that returned true stops those of a lower priority)
        let mut stop = None;
        for (priority, hid, p, f) in hs {
            if stop.is_some_and(|s| priority < s) {
                break;
            }
            if !self.st.borrow().ui_handlers.iter().any(|h| h.id == hid) {
                continue;
            }
            let Some(Some(lua)) = self.luas.get(p) else { continue };
            let _running = watchdog::running(p);
            let r = (|| -> mlua::Result<mlua::Value> {
                let e = lua.create_table()?;
                e.set("element", api::ui::el(lua, &self.st, p, id)?)?;
                e.set("target", api::ui::el(lua, &self.st, p, target)?)?;
                e.set("x", self.ui_ptr.0 - rect[0])?;
                e.set("y", self.ui_ptr.1 - rect[1])?;
                e.set("width", rect[2])?;
                e.set("height", rect[3])?;
                extra(lua, &e)?;
                f.call::<mlua::Value>(e)
            })();
            match r {
                Ok(mlua::Value::Nil | mlua::Value::Boolean(false)) => {}
                Ok(_) => stop = Some(priority),
                Err(e) => log(&self.plugin_name(p), "error", &e.to_string()),
            }
        }
        stop.is_some()
    }

    fn has_handler(&self, id: crate::ui::Id, events: &[&str]) -> bool {
        self.st.borrow().ui_handlers.iter().any(|h| h.elem == id && events.contains(&h.event.as_str()))
    }

    fn quit(&mut self) {
        if self.quit_done {
            return;
        }
        self.fire(&Topic::Shell("quit".into()), Self::no_args);
        for (p, lua) in self.luas.iter().enumerate() {
            let Some(lua) = lua else { continue };
            let unload = lua.globals().get::<mlua::Table>("plugin").and_then(|t| t.get::<Function>("unload"));
            if let Ok(f) = unload {
                let _running = watchdog::running(p);
                if let Err(e) = f.call::<()>(()) {
                    log(&self.plugin_name(p), "error", &e.to_string());
                }
            }
        }
        self.quit_done = true;
        // (what plugins needed this time, against the limits)
        for (p, longest, busiest, most) in watchdog::stats() {
            log(
                &self.plugin_name(p),
                "info",
                &format!(
                    "longest call {:.1} ms (limit {} s), busiest {} s {:.2} s (limit {} s), most memory {:.1} MiB (limit {} MiB)",
                    longest.as_secs_f64() * 1000.0,
                    watchdog::TIME.as_secs(),
                    watchdog::WINDOW.as_secs(),
                    busiest.as_secs_f64(),
                    watchdog::SHARE.as_secs(),
                    most as f64 / 1048576.0,
                    watchdog::MEMORY >> 20
                ),
            );
        }
        let mut st = self.st.borrow_mut();
        api::settings::write(&mut st);
        st.held = None;
        st.hooks.clear();
        let waiting: Vec<u64> = st.pending_hooks.keys().copied().collect();
        for id in waiting {
            st.continue_hook(id);
        }
        st.programs.stop(None);
        let rest = st.workers.rest();
        let downloads = st.requests.close();
        if let Some((_, _, d)) = &st.dialog {
            d.close();
        }
        drop(st);
        downloads();
        if !rest() {
            log("mps", "warn", "closing without waiting for files that plugins are still working on");
        }
        self.st.borrow().out.send(Cmd::QuitReady);
    }

    fn run_timers(&mut self) {
        loop {
            let now = Instant::now();
            let due = {
                let mut st = self.st.borrow_mut();
                let first = st.timers.keys().next().copied();
                match first {
                    Some(k) if k.0 <= now => {
                        self.only_position = false;
                        st.timers.remove(&k);
                        let id = k.1;
                        let (plugin, func, every) = {
                            let (_, t) = &st.timer_info[&id];
                            (t.plugin, t.func.clone(), t.every)
                        };
                        match every {
                            Some(p) => {
                                // (keeps its rhythm; after a stall it starts again from now)
                                let next = if k.0 + p > now { k.0 + p } else { now + p };
                                st.timers.insert((next, id), ());
                                st.timer_info.get_mut(&id).unwrap().0 = (next, id);
                            }
                            None => {
                                st.timer_info.remove(&id);
                            }
                        }
                        Some((plugin, func))
                    }
                    _ => None,
                }
            };
            let Some((plugin, func)) = due else { break };
            self.call(plugin, &func, Self::no_args);
            self.after_callbacks();
        }
    }

    fn run_hook(&mut self, handler: u64, name: String, id: u64) {
        if handler == loads::ON_LOAD || handler == loads::ON_LOAD_FAIL {
            loads::on_load(&mut self.st.borrow_mut());
            self.st.borrow().mpv.hook_continue(id);
            return;
        }
        let h = self.st.borrow().hooks.get(&handler).map(|h| (h.plugin, h.func.clone()));
        let Some((plugin, func)) = h else {
            // (a removed handler, or one from a plugin that stopped)
            self.st.borrow().mpv.hook_continue(id);
            return;
        };
        let done = Rc::new(std::cell::Cell::new(false));
        let opening = name == "on_load" || name == "on_load_fail";
        self.st.borrow_mut().pending_hooks.insert(id, (plugin, done.clone(), opening));
        let Some(Some(lua)) = self.luas.get(plugin) else {
            self.st.borrow_mut().continue_hook(id);
            return;
        };
        let st = self.st.clone();
        let _running = watchdog::running(plugin);
        let r = (|| -> mlua::Result<()> {
            let t = lua.create_table()?;
            t.set("name", name.as_str())?;
            let d = done.clone();
            let nm = name.clone();
            t.set(
                "continue",
                lua.create_function(move |_, _this: mlua::Value| {
                    if d.get() {
                        return Err(mlua::Error::runtime(format!("hook \"{nm}\" was already continued")));
                    }
                    st.borrow_mut().continue_hook(id);
                    Ok(())
                })?,
            )?;
            func.call::<()>(t)
        })();
        if let Err(e) = r {
            // (a failed handler must not leave the player waiting)
            log(&self.plugin_name(plugin), "error", &format!("hook \"{name}\": {e} (continued)"));
            self.st.borrow_mut().continue_hook(id);
        }
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Key { code, name, text, down } => {
                if down {
                    self.key_down(code, name, text);
                } else {
                    self.key_up(code, name, text);
                }
            }
            Msg::KeyRepeat { code } => {
                if self.st.borrow().held.as_ref().is_some_and(|h| h.code == code) {
                    self.repeat_held();
                }
            }
            Msg::KeyboardLeave => {
                self.keys_taken.clear();
                self.st.borrow_mut().held = None;
            }
            Msg::Paste { elem, text } => {
                let pasted = self.st.borrow_mut().ui.input_mut(elem).is_some_and(|i| i.field.insert(&text, false));
                if pasted {
                    self.ui_changed(elem);
                }
            }
            Msg::Compose { before, after, commit, preedit } => {
                let Some(id) = self.st.borrow().ui.focus.first().copied() else { return };
                let changed = match self.st.borrow_mut().ui.input_mut(id) {
                    Some(i) => {
                        i.preedit = None;
                        let c = i.field.compose(before, after, &commit, preedit.is_some());
                        i.preedit = preedit;
                        c
                    }
                    None => return,
                };
                if changed {
                    self.ui_changed(id);
                } else {
                    self.st.borrow_mut().ui.touch_input(id);
                }
            }
            Msg::RepeatInfo { delay, interval } => self.st.borrow_mut().repeat = (delay, interval),
            Msg::PointerLost => {
                // (what was under it may be elsewhere now: nothing is hovered, as when it leaves)
                if self.whereabouts.lose() && self.ui_inside && self.drag.is_none() && self.pull.is_none() && self.selecting.is_none() {
                    self.ui_hover(vec![]);
                }
            }
            Msg::PointerSettled => self.whereabouts.settled(),
            Msg::Pointer { kind, x, y, button, dx, dy, fine, mods } => {
                let heed = self.whereabouts.heed(kind, button.unwrap_or("left"));
                if heed == input::pointer::Heed::No {
                    // (a key isn't about what's under the pointer)
                    self.mouse_key(kind, button, &mods, false);
                    return;
                }
                {
                    let mut st = self.st.borrow_mut();
                    match kind {
                        PointerKind::Leave => st.pointer = (st.pointer.0, st.pointer.1, false),
                        PointerKind::Scroll => {}
                        _ => st.pointer = (x, y, true),
                    }
                }
                // (a move from before the window moved still goes on with a drag, but changes nothing under it)
                let held = self.drag.is_some() || self.pull.is_some() || self.selecting.is_some();
                let over_ui = (heed == input::pointer::Heed::Yes || held) && self.ui_pointer(kind, x, y, button, dx, dy, fine, mods.shift);
                let name = match kind {
                    PointerKind::Enter => "enter",
                    PointerKind::Leave => "leave",
                    PointerKind::Move => "move",
                    PointerKind::Press => "press",
                    PointerKind::Release => "release",
                    PointerKind::Scroll => "scroll",
                };
                let which = button.unwrap_or("left");
                let clicks = self.video_click(kind, which, x, y, over_ui);
                let tell = |name: &str| self.fire(&Topic::Pointer(name.into(), which), |lua| {
                    let e = lua.create_table()?;
                    e.set("x", x)?;
                    e.set("y", y)?;
                    e.set("button", button)?;
                    e.set("over_ui", over_ui)?;
                    if kind == PointerKind::Scroll {
                        e.set("dx", dx)?;
                        e.set("dy", dy)?;
                    }
                    Ok(MultiValue::from_vec(vec![mlua::Value::Table(e)]))
                });
                tell(name);
                if let Some(c) = clicks {
                    tell(c);
                }
                self.mouse_key(kind, button, &mods, self.press_used);
            }
            Msg::Window(w) => {
                {
                    let mut st = self.st.borrow_mut();
                    st.ui.set_window(w.width as f32, w.height as f32);
                    st.ui.set_density(w.scale as f32);
                    st.ui.set_active(w.focused);
                }
                let old = std::mem::replace(&mut self.st.borrow_mut().window, w.clone());
                if old == w {
                    return;
                }
                if old.maximized != w.maximized || old.fullscreen != w.fullscreen {
                    self.st.borrow_mut().menus.changed();
                }
                if old.fullscreen != w.fullscreen && self.st.borrow().ready {
                    self.st.borrow_mut().sounds.tell(if w.fullscreen { "fullscreen" } else { "windowed" });
                }
                // (another size waits for its turn: `tell_sizes`)
                let same = msg::WinState { width: w.width, height: w.height, normal_width: w.normal_width, normal_height: w.normal_height, ..old };
                if same != w {
                    self.tell_window();
                }
            }
            Msg::DropOver { x, y, text } => self.drop_over(x, y, text),
            Msg::DropLeave => {
                self.drop_leave();
            }
            Msg::Dropped(d) => self.dropped(d),
            Msg::CloseRequested => {
                self.fire(&Topic::Window("close".into()), Self::no_args);
                self.quit();
            }
            Msg::Ready => {
                self.st.borrow_mut().ready = true;
                self.st.borrow_mut().sounds.tell("ready");
                self.fire(&Topic::Shell("ready".into()), Self::no_args)
            }
            Msg::Plugins => {
                let names = std::mem::take(&mut self.st.borrow_mut().plugin_queue);
                if !names.is_empty() {
                    self.refresh(&names);
                }
            }
            // (what the plugins asked of the window for it was sent before this)
            Msg::Settled => self.st.borrow().out.send(Cmd::Show),
            Msg::PlayerEvent { name, data } => {
                if name == "start-file" {
                    self.st.borrow_mut().now_playing.next_track();
                }
                self.st.borrow_mut().sounds.player_event(&name, &data);
                self.fire(&Topic::Player(name), |lua| Ok(MultiValue::from_vec(vec![api::player::convert::to_lua(lua, &data)?])));
            }
            Msg::Property { id, value } => {
                {
                    let st = &mut *self.st.borrow_mut();
                    if st.menus.property(id) || st.sounds.property(st.mpv, id, &value, st.ready) {
                        return;
                    }
                }
                let o = self.st.borrow().observers.get(&id).map(|(p, f)| (*p, f.clone()));
                if let Some((p, f)) = o {
                    self.call(p, &f, |lua| Ok(MultiValue::from_vec(vec![api::player::convert::to_lua(lua, &value)?])));
                }
            }
            Msg::CommandReply { id, result } => {
                let r = self.st.borrow_mut().replies.remove(&id);
                if let Some((p, f)) = r {
                    self.call(p, &f, |lua| match &result {
                        Ok(v) => Ok(MultiValue::from_vec(vec![mlua::Value::Boolean(true), api::player::convert::to_lua(lua, v)?])),
                        Err(e) => Ok(MultiValue::from_vec(vec![mlua::Value::Boolean(false), mlua::Value::String(lua.create_string(e)?)])),
                    });
                }
            }
            Msg::Hook { handler, name, id } => self.run_hook(handler, name, id),
            Msg::ImageLoaded { elem, slot: Some(slot), generation, key, result } => {
                let current = {
                    let mut st = self.st.borrow_mut();
                    let ok = matches!(st.ui.elems.get(&elem).map(|e| &e.kind), Some(crate::ui::Kind::Shader { generation: g, .. }) if *g == generation);
                    if ok {
                        if let (Some(k), Ok(p)) = (&key, &result) {
                            st.images.retain(|_, w| w.strong_count() > 0);
                            st.images.insert(k.clone(), Arc::downgrade(p));
                        }
                        if let (Ok(p), Some(e)) = (&result, st.ui.elems.get_mut(&elem)) {
                            if let crate::ui::Kind::Shader { inputs, .. } = &mut e.kind {
                                inputs[slot] = Some(p.clone());
                            }
                        }
                        st.ui.dirty_paint();
                    }
                    ok
                };
                if current {
                    let input = slot + 1;
                    match &result {
                        Ok(p) => {
                            let (w, h) = (p.width, p.height);
                            self.ui_fire(&[elem], "load", false, &|_, e| {
                                e.set("input", input)?;
                                e.set("natural_width", w)?;
                                e.set("natural_height", h)
                            });
                        }
                        Err(msg) => {
                            let m = msg.clone();
                            self.ui_fire(&[elem], "error", false, &|_, e| {
                                e.set("input", input)?;
                                e.set("message", m.as_str())
                            });
                        }
                    }
                }
            }
            Msg::ImageLoaded { elem, slot: None, generation, key, result } => {
                // (`latest`: of the source it has now, not one it had before)
                let mut latest = false;
                let current = {
                    let mut st = self.st.borrow_mut();
                    let ok = match st.ui.elems.get_mut(&elem).map(|e| &mut e.kind) {
                        // (an older one's picture, not its failure)
                        Some(crate::ui::Kind::Image { generation: g, welcome, .. }) if generation == *g || (result.is_ok() && generation >= *welcome) => {
                            latest = generation == *g;
                            *welcome = generation;
                            true
                        }
                        _ => false,
                    };
                    if ok {
                        if let (Some(k), Ok(p)) = (&key, &result) {
                            st.images.retain(|_, w| w.strong_count() > 0);
                            st.images.insert(k.clone(), Arc::downgrade(p));
                        }
                        if let (Ok(p), Some(e)) = (&result, st.ui.elems.get_mut(&elem)) {
                            if let crate::ui::Kind::Image { pixels, .. } = &mut e.kind {
                                *pixels = Some(p.clone());
                            }
                        }
                        st.ui.content_changed(elem);
                    }
                    ok
                };
                if current {
                    match &result {
                        Ok(p) => {
                            let (w, h) = (p.width, p.height);
                            self.ui_fire(&[elem], "load", false, &|_, e| {
                                e.set("current", latest)?;
                                e.set("natural_width", w)?;
                                e.set("natural_height", h)
                            });
                        }
                        Err(msg) => {
                            let m = msg.clone();
                            self.ui_fire(&[elem], "error", false, &|_, e| e.set("message", m.as_str()));
                        }
                    }
                }
            }
            Msg::FileReply { id, gives, result } => {
                let r = self.st.borrow_mut().answers.remove(&id);
                if let Some((p, f)) = r {
                    self.call(p, &f, |lua| api::files::results(lua, gives, &result));
                }
            }
            Msg::Picked { id, plugin, save, many, result } => {
                let r = {
                    let mut st = self.st.borrow_mut();
                    st.dialog.take_if(|d| d.0 == id);
                    for p in result.iter().flatten() {
                        st.pick(Some(plugin), p, save);
                    }
                    st.answers.remove(&id)
                };
                if let Some((p, f)) = r {
                    self.call(p, &f, |lua| {
                        let nil = mlua::Value::Nil;
                        Ok(MultiValue::from_vec(match &result {
                            Ok(l) if l.is_empty() => vec![nil],
                            Ok(l) if many => vec![mlua::Value::Table(lua.create_sequence_from(l.iter().map(|p| p.as_str()))?)],
                            Ok(l) => vec![mlua::Value::String(lua.create_string(&l[0])?)],
                            Err(e) => vec![nil, mlua::Value::String(lua.create_string(e)?)],
                        }))
                    });
                }
            }
            Msg::Opened { id, plugin, result } => {
                let r = self.st.borrow_mut().answers.remove(&id);
                let result = result.map(|yes| if yes { api::files::Done::Yes } else { api::files::Done::No });
                match (r, &result) {
                    (Some((p, f)), _) => {
                        self.call(p, &f, |lua| api::files::results(lua, false, &result));
                    }
                    (None, Err(e)) => log(&self.plugin_name(plugin), "warn", &format!("shell.open: {e}")),
                    _ => {}
                }
            }
            Msg::Menu(a) => {
                if let Some((p, f)) = api::menu::answer(&self.st, a) {
                    self.call(p, &f, Self::no_args);
                }
            }
            Msg::FolderGiven { id, plugin, of, write, result } => {
                let (r, given) = {
                    let mut st = self.st.borrow_mut();
                    st.dialog.take_if(|d| d.0 == id);
                    let r = st.answers.remove(&id);
                    // (the plugin that asked was turned off meanwhile: nobody waits for it)
                    let given = result.and_then(|l| match l.first() {
                        Some(folder) if r.is_some() => {
                            let scope = crate::host::trust::paths::to_give(&st, plugin, folder, write)?;
                            st.give(&of, if write { trust::permission::Kind::WriteFiles } else { trust::permission::Kind::ReadFiles }, scope);
                            Ok(api::files::Done::Bytes(folder.clone().into_bytes()))
                        }
                        _ => Ok(api::files::Done::No),
                    });
                    (r, given)
                };
                if let Some((p, f)) = r {
                    self.call(p, &f, |lua| api::files::results(lua, false, &given));
                }
            }
            Msg::ColorScheme => {
                // (told by the time it's handled: two changes in a row are one)
                let now = crate::desktop::scheme::now();
                if self.st.borrow().color_scheme == now {
                    return;
                }
                self.st.borrow_mut().color_scheme = now;
                self.fire(&Topic::Ui("color_scheme".into()), |lua| {
                    Ok(MultiValue::from_vec(vec![match now {
                        Some(name) => mlua::Value::String(lua.create_string(name)?),
                        None => mlua::Value::Nil,
                    }]))
                });
            }
            Msg::MediaPress(p) => {
                let (name, value) = api::now_playing::event(&p);
                self.fire(&Topic::NowPlaying(name.into()), |_| Ok(MultiValue::from_iter(value.map(mlua::Value::Number))));
            }
            Msg::WindowHandle(h) => self.st.borrow_mut().window_handle = Some(h),
            Msg::DbReply { id, result } => {
                let r = self.st.borrow_mut().answers.remove(&id);
                if let Some((p, f)) = r {
                    self.call(p, &f, |lua| api::db::results(lua, &result));
                }
            }
            Msg::ProgramDone { id, result } => {
                let r = {
                    let mut st = self.st.borrow_mut();
                    st.programs.done(id);
                    st.answers.remove(&id)
                };
                if let Some((p, f)) = r {
                    self.call(p, &f, |lua| match &result {
                        Ok(r) => Ok(MultiValue::from_vec(vec![mlua::Value::Table(api::programs::table_of(lua, r)?)])),
                        Err(e) => Ok(MultiValue::from_vec(vec![mlua::Value::Nil, mlua::Value::String(lua.create_string(e)?)])),
                    });
                }
            }
            Msg::Changed { id, paths } => {
                let w = self.st.borrow().watches.of(id);
                if let Some((p, f)) = w {
                    if paths.is_err() {
                        self.st.borrow_mut().watches.stop(id);
                    }
                    self.call(p, &f, |lua| api::files::watch::results(lua, &paths));
                }
            }
            Msg::SoundOver { id, ended } => {
                let r = self.st.borrow_mut().answers.remove(&id);
                if let Some((p, f)) = r.filter(|_| ended) {
                    self.call(p, &f, |_| Ok(MultiValue::new()));
                }
            }
            Msg::Clipboard { id, text } => {
                let r = self.st.borrow_mut().answers.remove(&id);
                if let Some((p, f)) = r {
                    self.call(p, &f, |lua| Ok(MultiValue::from_iter([text.as_ref().map(|t| lua.create_string(t)).transpose()?.map_or(mlua::Value::Nil, mlua::Value::String)])));
                }
            }
            Msg::HttpReply { id, result } => {
                let r = {
                    let mut st = self.st.borrow_mut();
                    st.requests.done(id);
                    st.answers.remove(&id)
                };
                if let Some((p, f)) = r {
                    self.call(p, &f, |lua| match &result {
                        Ok(r) => Ok(MultiValue::from_vec(vec![mlua::Value::Table(api::web::table_of(lua, r)?)])),
                        Err(e) => Ok(MultiValue::from_vec(vec![mlua::Value::Nil, mlua::Value::String(lua.create_string(e)?)])),
                    });
                }
            }
            Msg::HttpMay { id, plugin, what, shown, want, tell } => {
                let mut st = self.st.borrow_mut();
                let r = if id.is_some_and(|id| !st.requests.under_way(id)) {
                    Err("stopped".into())
                } else {
                    st.permit(plugin, crate::host::trust::permission::Kind::Network, what, &shown, want)
                };
                let _ = tell.send(r);
            }
            Msg::HttpProgress { id, done, total } => {
                let f = self.st.borrow().requests.progress(id);
                if let Some((p, f)) = f {
                    self.call(p, &f, |lua| {
                        let t = lua.create_table()?;
                        t.set("done", done as f64)?;
                        t.set("total", total.map(|t| t as f64))?;
                        Ok(MultiValue::from_vec(vec![mlua::Value::Table(t)]))
                    });
                }
            }
            Msg::Step { at, period, shown } => {
                self.st.borrow_mut().ui.step(at);
                if shown {
                    self.frame(at, period);
                }
            }
            Msg::ShaderStopped { elem, why } => {
                let current = {
                    let mut st = self.st.borrow_mut();
                    match st.ui.elems.get_mut(&elem).map(|e| &mut e.kind) {
                        Some(crate::ui::Kind::Shader { stopped, .. }) => {
                            *stopped = Some(why.clone());
                            st.ui.dirty_paint();
                            true
                        }
                        _ => false,
                    }
                };
                if current {
                    self.ui_fire(&[elem], "error", false, &|_, e| {
                        e.set("stopped", true)?;
                        e.set("message", why.as_str())
                    });
                }
            }
            Msg::PlayerShutdown => {
                self.fire(&Topic::Player("shutdown".into()), Self::no_args);
                self.quit();
            }
            Msg::Exit => {}
        }
    }
}
