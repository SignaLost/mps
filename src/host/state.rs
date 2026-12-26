//! What the plugins share on the host's thread: subscriptions, keys, hooks, timers, the plugins themselves.

use crate::host::msg::{Cmd, Initial, Msg, Out, Paths, WinState};
use crate::host::plugins::version::Version;
use crate::host::{api, trust};
use crate::mpv::Handle;
use mlua::Function;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Topic {
    Shell(String),
    Window(String),
    /// shell.ui's
    Ui(String),
    /// (and whose: a mouse button, or "any"; "left" for the events without one)
    Pointer(String, &'static str),
    Keys(String),
    Player(String),
    Channel(String, String),
    Settings(String),
    /// shell.now_playing's: what was pressed in the desktop's media controls
    NowPlaying(String),
}

impl Topic {
    /// a handler for this is one for what `happened`
    pub(super) fn hears(&self, happened: &Topic) -> bool {
        match (self, happened) {
            (Topic::Pointer(a, want), Topic::Pointer(b, button)) => a == b && (want == button || *want == "any"),
            _ => self == happened,
        }
    }

    /// an event that doesn't exist would be waited for in vain
    pub(super) fn check(&self) -> mlua::Result<()> {
        let (what, name, known): (&str, &String, &[&str]) = match self {
            Topic::Shell(n) => ("shell", n, &["ready", "quit", "frame", "plugins"]),
            Topic::Window(n) => ("shell.window", n, &["change", "resize", "close", "drop_enter", "drop_leave", "drop"]),
            Topic::Ui(n) => ("shell.ui", n, &["resize", "color_scheme"]),
            Topic::Pointer(n, _) => ("shell.pointer", n, &["enter", "leave", "move", "press", "release", "click", "double_click", "scroll"]),
            Topic::Keys(n) => ("shell.keys", n, &["press", "release"]),
            Topic::Settings(n) => ("shell.settings", n, &["change"]),
            Topic::NowPlaying(n) => ("shell.now_playing", n, &api::now_playing::EVENTS),
            Topic::Player(n) => {
                // (mpv's own names; client.h numbers its events from 0, with gaps)
                if (1..=32).any(|id| crate::mpv::event_name(id) == *n) {
                    return Ok(());
                }
                return Err(mlua::Error::runtime(format!("player has no \"{n}\" event (they're mpv's: start-file, file-loaded, end-file, seek, playback-restart, shutdown, ...)")));
            }
            Topic::Channel(..) => return Ok(()),
        };
        if known.contains(&name.as_str()) {
            return Ok(());
        }
        Err(mlua::Error::runtime(format!("{what} has no \"{name}\" event (it has {})", known.join(", "))))
    }
}

pub(crate) struct Sub {
    pub(super) id: u64,
    pub(super) plugin: usize,
    pub(super) topic: Topic,
    /// higher ones run first (shell.pointer, shell.now_playing)
    pub(super) priority: i64,
    pub(super) func: Function,
}

pub(crate) struct Bind {
    pub(super) id: u64,
    pub(super) plugin: usize,
    pub(super) key: String,
    pub(super) func: Function,
    pub(super) repeat: bool,
    /// None: left out, which counts as 0
    pub(super) priority: Option<i64>,
}

/// a player hook handler (`player.hook`)
pub(crate) struct HookHandler {
    pub plugin: usize,
    pub func: Function,
}

pub(crate) struct Timer {
    pub(super) plugin: usize,
    pub(super) func: Function,
    pub(super) every: Option<Duration>,
}

pub(crate) struct PluginInfo {
    pub name: String,
    pub version: Version,
    pub dir: PathBuf,
    /// the plugins it names as its dependencies, and the modules others may use
    pub deps: Vec<String>,
    pub exports: crate::host::plugins::manifest::Exports,
    /// the permissions it says it needs
    pub declared: crate::host::plugins::manifest::Declared,
    pub alive: bool,
    pub settings: Option<serde_json::Map<String, serde_json::Value>>,
}

pub(crate) struct Held {
    pub(super) code: u32,
    pub(super) name: String,
    pub(super) text: Option<String>,
    pub(super) next: Instant,
    /// the bindings that ran on the press (repeats go to them); None: the interface took it
    pub(super) binds: Option<Vec<u64>>,
}

/// what the API functions of every plugin share (only touched on the host thread)
/// something dragged over the window from another program
pub(super) struct Incoming {
    /// the elements under it that take drops, and what they're in
    pub(super) chain: Vec<crate::ui::Id>,
    pub(super) text: bool,
    pub(super) takes: bool,
    /// the window itself can have it: no modal popup is in the way
    pub(super) window: bool,
    /// in the window, in logical pixels
    pub(super) x: f64,
    pub(super) y: f64,
}

pub(crate) struct State {
    pub mpv: Handle,
    pub out: Out,
    pub paths: Paths,
    pub args: Vec<String>,
    pub start: Instant,
    pub(super) next_id: u64,
    pub plugins: Vec<PluginInfo>,
    pub subs: Vec<Sub>,
    pub binds: Vec<Bind>,
    pub timers: BTreeMap<(Instant, u64), ()>,
    pub timer_info: HashMap<u64, ((Instant, u64), Timer)>,
    pub observers: HashMap<u64, (usize, Function)>,
    /// those of the playing position, which changes with every frame of the video
    pub(super) position: std::collections::HashSet<u64>,
    pub replies: HashMap<u64, (usize, Function)>,
    pub channel_queue: VecDeque<(String, String, serde_json::Value)>,
    pub window: WinState,
    pub initial: Initial,
    pub loading: bool,
    pub pointer: (f64, f64, bool),
    pub quit_requested: bool,
    pub(crate) held: Option<Held>,
    pub(super) repeat: (Duration, Option<Duration>),
    pub ui: crate::ui::Ui,
    pub ui_handlers: Vec<api::ui::UiHandler>,
    /// looks for named elements, who looks for them, and those that are new (api/ui/styles.rs)
    pub styles: Vec<api::ui::styles::Style>,
    pub finders: Vec<api::ui::styles::Finder>,
    pub menus: api::menu::Menus,
    pub settings: api::settings::Settings,
    pub named: Vec<crate::ui::Id>,
    /// elements whose styles have functions that are to be called
    pub unsettled: Vec<crate::ui::Id>,
    /// the plugins that want the screen to stay on (shell.window.keep_awake)
    pub awake: std::collections::BTreeSet<usize>,
    /// what mpv opened for whom (trust/loads.rs)
    pub loads: trust::loads::Loads,
    /// the file a plugin gave a title (its path), and what it was called before
    pub(super) titled: Option<(String, String)>,
    pub hooks: HashMap<u64, HookHandler>,
    pub trust: trust::permission::Trust,
    /// a permission prompt was shown (the pointer's press and drag state is stale)
    pub prompted: bool,
    /// the host's own inbox (for work finished on other threads)
    pub to_host: std::sync::mpsc::Sender<Msg>,
    /// why plugins that are on aren't running, by folder
    pub notes: HashMap<PathBuf, api::plugins::Note>,
    /// plugins to start, stop or load again, once the plugin that asked is done
    pub plugin_queue: Vec<String>,
    /// plugins' pictures (plugin.toml's icon): any plugin may read them
    pub icons: std::collections::HashSet<PathBuf>,
    /// the window is there (the event "ready" was sent)
    pub ready: bool,
    /// who gets the result of a web request, a file call or a dialog
    pub answers: HashMap<u64, (usize, Function)>,
    /// what the user picked or dropped: free to read, or to write
    pub picked: Vec<api::files::Picked>,
    pub workers: api::files::Workers,
    pub programs: api::programs::Programs,
    pub watches: api::files::watch::Watches,
    pub requests: api::web::Requests,
    /// reads pictures out of media files
    pub pictures: crate::media::Pictures,
    /// the file dialog that's open: whose answer it is, and which plugin's
    pub dialog: Option<(u64, usize, crate::desktop::dialog::Open)>,
    pub window_handle: Option<String>,
    /// the desktop is "dark" or "light" (desktop/scheme.rs), as plugins were told it
    pub color_scheme: Option<&'static str>,
    /// what the desktop's media controls show
    pub now_playing: api::now_playing::NowPlaying,
    /// the sounds of what happens (shell.sounds)
    pub sounds: api::sounds::Sounds,
    /// pictures by where they came from, while any element still shows them
    pub images: HashMap<String, std::sync::Weak<crate::ui::Pixels>>,
    /// pictures plugins share with all of them, by "plugin/name", and whose they are
    pub shared_pictures: HashMap<String, (usize, std::sync::Arc<crate::ui::Pixels>)>,
    /// hook events a plugin hasn't continued yet: id -> (plugin, continued)
    /// hooks a plugin holds: whose, whether it went on, and whether it's one where a file is about to be opened
    /// (on_load, on_load_fail: only then may it set stream-open-filename)
    pub pending_hooks: HashMap<u64, (usize, Rc<std::cell::Cell<bool>>, bool)>,
    /// plugins' code, compiled ahead while they load
    pub ahead: Option<crate::host::plugins::code::Ahead>,
    /// shaders that were checked
    pub shaders: api::ui::shaders::Checked,
    /// plugins' video shaders (player.shaders)
    pub video_shaders: api::player::shaders::VideoShaders,
}

impl State {
    /// the screen stays on while any plugin wants it to
    pub fn keep_awake(&mut self, plugin: usize, on: bool) {
        let was = !self.awake.is_empty();
        if on { self.awake.insert(plugin) } else { self.awake.remove(&plugin) };
        // (before there's a window, `run` sends it)
        if was == self.awake.is_empty() && !self.loading {
            self.out.send(Cmd::KeepAwake(!was));
        }
    }
    /// the user picked this: it's free for the plugin, or for all of them
    pub(super) fn pick(&mut self, plugin: Option<usize>, path: &str, write: bool) {
        let Ok(path) = api::files::real(std::path::Path::new(path)) else { return };
        if !self.picked.iter().any(|p| p.plugin == plugin && p.path == path && p.write >= write) {
            self.picked.push(api::files::Picked { plugin, path, write });
        }
    }
    pub fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
    pub fn subscribe(&mut self, plugin: usize, topic: Topic, priority: i64, func: Function) -> u64 {
        let id = self.id();
        self.subs.push(Sub { id, plugin, topic, priority, func });
        id
    }
    pub fn unsubscribe(&mut self, id: u64) {
        self.subs.retain(|s| s.id != id);
        self.binds.retain(|b| b.id != id);
        self.position.remove(&id);
        if self.observers.remove(&id).is_some() {
            self.mpv.unobserve(id);
        }
    }
    pub fn add_timer(&mut self, plugin: usize, after: Duration, every: Option<Duration>, func: Function) -> u64 {
        let id = self.id();
        let key = (Instant::now() + after, id);
        self.timers.insert(key, ());
        self.timer_info.insert(id, (key, Timer { plugin, func, every }));
        id
    }
    pub fn cancel_timer(&mut self, id: u64) {
        if let Some((key, _)) = self.timer_info.remove(&id) {
            self.timers.remove(&key);
        }
    }
    /// says so if it's up to the order they were made in which of two bindings runs first: nobody's choice
    pub fn tie(&self, plugin: usize, key: &str, priority: Option<i64>) {
        let tie = |b: &&Bind| b.plugin != plugin && b.key == key && b.priority.unwrap_or(0) == priority.unwrap_or(0) && (b.priority.is_none() || priority.is_none());
        if let Some(b) = self.binds.iter().find(tie) {
            let first = &self.plugins[b.plugin].name;
            log(&self.plugins[plugin].name, "warn", &format!("the key \"{key}\" is also bound by {first}, whose binding runs first because it was made first; give one of them a priority to settle it"));
        }
    }
    /// how often a held key repeats. A mouse button does so by itself where the compositor repeats the keys: it
    /// leaves those alone, and gives no rate
    pub(super) fn repeats_every(&self, code: u32) -> Option<Duration> {
        self.repeat.1.or(crate::window::input::keys::is_mouse(code).then_some(Duration::from_millis(40)))
    }
    pub fn bind(&mut self, plugin: usize, key: String, func: Function, repeat: bool, priority: Option<i64>) -> u64 {
        self.tie(plugin, &key, priority);
        let id = self.id();
        self.binds.push(Bind { id, plugin, key, func, repeat, priority });
        id
    }
    /// continues a hook event if nobody has yet
    pub fn continue_hook(&mut self, id: u64) {
        if let Some((_, done, _)) = self.pending_hooks.remove(&id) {
            if !done.replace(true) {
                self.mpv.hook_continue(id);
            }
        }
    }
    /// drops everything a plugin registered
    pub(super) fn forget(&mut self, plugin: usize) {
        self.subs.retain(|s| s.plugin != plugin);
        self.binds.retain(|b| b.plugin != plugin);
        self.loads.forget(plugin);
        let timers: Vec<u64> = self.timer_info.iter().filter(|(_, (_, t))| t.plugin == plugin).map(|(id, _)| *id).collect();
        for id in timers {
            self.cancel_timer(id);
        }
        let obs: Vec<u64> = self.observers.iter().filter(|(_, (p, _))| *p == plugin).map(|(id, _)| *id).collect();
        for id in obs {
            self.observers.remove(&id);
            self.position.remove(&id);
            self.mpv.unobserve(id);
        }
        self.replies.retain(|_, (p, _)| *p != plugin);
        self.answers.retain(|_, (p, _)| *p != plugin);
        self.requests.stop_plugin(plugin);
        self.programs.stop(Some(plugin));
        self.watches.stop_plugin(plugin);
        if let Some((_, _, d)) = self.dialog.as_ref().filter(|d| d.1 == plugin) {
            d.close();
        }
        self.ui_handlers.retain(|h| h.plugin != plugin);
        self.ui.remove_owned_by(plugin);
        // (its layers, with what others put in them)
        let layers: Vec<String> = self.ui.layers.iter().filter(|l| l.owner == Some(plugin)).map(|l| l.name.clone()).collect();
        for name in layers {
            let gone = self.ui.remove_layer(&name);
            self.ui_handlers.retain(|h| !gone.contains(&h.elem));
        }
        api::ui::styles::forget(self, plugin);
        api::ui::pictures::forget(self, plugin);
        api::menu::forget(self, plugin);
        self.settings.forget(plugin);
        self.keep_awake(plugin, false);
        self.now_playing.forget(plugin);
        self.sounds.forget(plugin);
        // (its shaders on the video leave mpv's list)
        if self.video_shaders.by_plugin.contains_key(&plugin) {
            self.video_shaders.replace(plugin, vec![]);
            self.video_shaders.by_plugin.remove(&plugin);
            if let Err(e) = self.video_shaders.apply(self.mpv) {
                eprintln!("[mps] taking a plugin's video shaders away: {e}");
            }
        }
        // (mpv can't remove hook handlers: their events are continued at once from now on)
        self.hooks.retain(|_, h| h.plugin != plugin);
        let waiting: Vec<u64> = self.pending_hooks.iter().filter(|(_, (p, _, _))| *p == plugin).map(|(id, _)| *id).collect();
        for id in waiting {
            self.continue_hook(id);
        }
        let ids: Vec<crate::ui::Id> = self.ui.elems.keys().copied().collect();
        for id in ids {
            let n = self.ui_handlers.iter().filter(|h| h.elem == id && api::ui::takes_pointer(&h.event)).count() as u32;
            self.ui.elems.get_mut(&id).unwrap().handlers = n;
        }
    }
}

pub(crate) fn log(plugin: &str, level: &str, msg: &str) {
    if level == "error" {
        api::plugins::count_error(plugin);
    }
    if level == "info" {
        println!("[{plugin}] {msg}");
    } else {
        eprintln!("[{plugin}] {level}: {msg}");
    }
}
