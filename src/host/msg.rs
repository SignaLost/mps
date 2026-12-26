//! What the host and the other threads send each other.

use crate::host::api;
use crate::mpv::PVal;
use crate::ui::input::edit::Preedit;
use crate::ui::TextInput;
use smithay_client_toolkit::seat::keyboard::Modifiers;
use smithay_client_toolkit::seat::pointer::CursorIcon;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// what the window and the player tell the host
pub enum Msg {
    Key { code: u32, name: Option<String>, text: Option<String>, down: bool },
    /// the compositor repeats a key that's held
    KeyRepeat { code: u32 },
    KeyboardLeave,
    /// text from the clipboard (or the last selection), for the input that asked
    Paste { elem: crate::ui::Id, text: String },
    /// from an input method: bytes to delete before and after the caret, text to put in, and
    /// what it's still composing
    Compose { before: usize, after: usize, commit: String, preedit: Option<Preedit> },
    RepeatInfo { delay: Duration, interval: Option<Duration> },
    /// (`fine`: scrolled by a touchpad or the like, which counts distance rather than clicks)
    Pointer { kind: PointerKind, x: f64, y: f64, button: Option<&'static str>, dx: f64, dy: f64, fine: bool, mods: Modifiers },
    /// The window changed its size (or its menu bar's) without the user dragging it: the compositor
    /// may move it under a still pointer and tell no new position (KWin 6.8 doesn't), so where the
    /// pointer is in it isn't known until it moves
    PointerLost,
    /// the compositor has taken that change in: from now on a move or an enter tells where it is
    PointerSettled,
    Window(WinState),
    /// something is dragged over the window from another program (`text`: not files)
    DropOver { x: f64, y: f64, text: bool },
    DropLeave,
    Dropped(crate::window::drops::Dropped),
    CloseRequested,
    Ready,
    /// a plugin was turned on or off, or is to load again (State::plugin_queue)
    Plugins,
    /// the first file is there and everything about it was told (see `Shared::may_show`)
    Settled,
    PlayerEvent { name: String, data: PVal },
    Property { id: u64, value: PVal },
    CommandReply { id: u64, result: Result<PVal, String> },
    /// mpv waits in a hook until it is continued
    Hook { handler: u64, name: String, id: u64 },
    /// a picture finished loading for an image element
    /// (`slot`: which of a shader's inputs; None for an image element)
    ImageLoaded { elem: crate::ui::Id, slot: Option<usize>, generation: u64, key: Option<String>, result: Result<Arc<crate::ui::Pixels>, String> },
    /// a program ended (`shell.run`)
    ProgramDone { id: u64, result: Result<api::programs::Ran, String> },
    /// something changed in a folder that's watched: these paths, as the plugin knows them
    Changed { id: u64, paths: Result<Vec<Vec<u8>>, String> },
    /// a long sound won't go on: it played to its end (`ended`), or was stopped (`shell.sounds`)
    SoundOver { id: u64, ended: bool },
    /// what's on the clipboard (None: no text), for a plugin
    Clipboard { id: u64, text: Option<String> },
    /// a statement done in the background (`shell.db`)
    DbReply { id: u64, result: Result<api::db::Got, String> },
    /// a web request finished
    HttpReply { id: u64, result: Result<api::web::Reply, String> },
    /// may a web request go on to this (a site it was sent on to, a device on this network)? `id`: the request, if it's
    /// one a plugin made itself
    HttpMay { id: Option<u64>, plugin: usize, what: &'static str, shown: String, want: crate::host::trust::scope::Want, tell: std::sync::mpsc::Sender<Result<(), String>> },
    /// how far one is: bytes so far, and of how many if that's known
    HttpProgress { id: u64, done: u64, total: Option<u64> },
    /// a file was read, or written (`gives`: something was asked for, not done)
    FileReply { id: u64, gives: bool, result: Result<api::files::Done, String> },
    /// what the user picked in a dialog: nothing, if it was cancelled
    Picked { id: u64, plugin: usize, save: bool, many: bool, result: Result<Vec<String>, String> },
    /// another app got a link or a file (false: the user was asked which, and cancelled)
    Opened { id: u64, plugin: usize, result: Result<bool, String> },
    /// the desktop asks something about the window's menu
    Menu(crate::menu_bar::Ask),
    /// the desktop turned light or dark (desktop/scheme.rs)
    ColorScheme,
    /// a button of the desktop's media controls, or a media key (desktop/now_playing.rs)
    MediaPress(crate::desktop::now_playing::Press),
    /// a name for the window that other programs' dialogs can refer to
    WindowHandle(String),
    /// the folder the user picked for `shell.permissions.add` (none: closed)
    FolderGiven { id: u64, plugin: usize, of: String, write: bool, result: Result<Vec<String>, String> },
    /// the interface layer turned a shader element off (too slow, or the card reset)
    ShaderStopped { elem: crate::ui::Id, why: String },
    /// sizes are on their way, and the next frame is drawn at `at`
    /// (how long one takes; whether the one before it was shown)
    Step { at: Instant, period: Duration, shown: bool },
    PlayerShutdown,
    Exit,
}

#[derive(Clone, Copy, PartialEq)]
pub enum PointerKind {
    Enter,
    Leave,
    Move,
    Press,
    Release,
    Scroll,
}

/// the window as it is now (sizes in logical pixels)
#[derive(Clone, Default, PartialEq)]
pub struct WinState {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub maximized: bool,
    pub fullscreen: bool,
    pub focused: bool,
    pub resizing: bool,
    pub tiled: bool,
    pub suspended: bool,
    /// the size when last neither maximized, fullscreen nor tiled
    pub normal_width: u32,
    pub normal_height: u32,
    /// the largest size the compositor recommends, if it says
    pub bounds: Option<(u32, u32)>,
    /// the logical size of the screen the window is on, if known
    pub screen: Option<(u32, u32)>,
    /// that screen's refresh rate in Hz, if known
    pub screen_refresh: Option<f64>,
    /// kept above other windows (only KWin can: window/on_top.rs)
    pub on_top: bool,
    pub shown: bool,
}

/// how the window is created (decided by plugins while they load)
#[derive(Clone)]
pub struct Initial {
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
    pub fullscreen: bool,
    pub on_top: bool,
    pub title: String,
    pub min: Option<(u32, u32)>,
    pub floating: Option<(u32, u32)>,
}

impl Default for Initial {
    fn default() -> Self {
        Initial { width: 960, height: 540, maximized: false, fullscreen: false, on_top: false, title: "mps".into(), min: None, floating: None }
    }
}

/// what the host asks of the window
pub enum Cmd {
    Initial(Initial),
    Resize(u32, u32),
    Maximized(bool),
    Fullscreen(bool),
    /// kept above other windows, or not (window/on_top.rs)
    OnTop(bool),
    /// whether it is now; None: it can't be done here
    OnTopNow(Option<bool>),
    Minimize,
    Title(String),
    MinSize(Option<(u32, u32)>),
    FloatingSize(Option<(u32, u32)>),
    Cursor(bool),
    CursorShape(CursorIcon),
    /// puts text on the clipboard, or (`selection`) where a middle click takes it from
    Copy { text: String, selection: bool },
    /// asks for it: the answer is `Msg::Paste`
    Paste { elem: crate::ui::Id, selection: bool },
    /// the same for a plugin: the answer is `Msg::Clipboard`
    ReadClipboard { id: u64 },
    /// what's being typed into, for the system's input methods (None: nothing)
    TextInput(Option<TextInput>),
    /// the screen stays on, or may blank again
    KeepAwake(bool),
    /// something under what's dragged over the window would take it, or nothing would
    TakesDrop(bool),
    /// a link or file for another app: how it went is `Msg::Opened`
    Open(crate::desktop::opening::Opening),
    /// there's a menu for the desktop to show, and this is new in it; or there's none
    Menu(Option<crate::menu_bar::News>),
    /// where the menu is, on D-Bus
    MenuAt(String),
    /// whether the desktop shows the menu bar itself (menu_bar/mod.rs)
    GlobalMenu(bool),
    /// whether it may be in the window, where the desktop shows none
    MenuInWindow(bool),
    /// the bar in the window is this high now (menu_bar/in_window); 0: it's gone
    BarHeight(u32),
    BarFailed,
    /// the window may show itself (see `Shared::may_show`)
    Show,
    QuitReady,
}

/// sends to the main thread and wakes its event loop
#[derive(Clone)]
pub struct Out {
    pub tx: Sender<Cmd>,
    pub wake: Wake,
}

impl Out {
    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
        self.wake.now();
    }
}

/// wakes the window's loop (the writing end of its pipe)
#[derive(Clone, Copy)]
pub struct Wake(pub i32);
impl Wake {
    pub fn now(&self) {
        let b = [1u8];
        unsafe { libc::write(self.0, b.as_ptr() as *const _, 1) };
    }
}

#[derive(Clone)]
pub struct Paths {
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
}
