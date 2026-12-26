//! Permission prompts: an ordinary desktop dialog, drawn with Qt when it is installed,
//! else with GTK 4, so it looks like the rest of the desktop and no plugin can style or
//! reach it.
//!
//! A short-lived copy of mps shows it (`mps --mps-prompt qt|gtk`, text on stdin, answer
//! on stdout), so the toolkit's libraries never load into the player: no name clashes
//! with mpv's libraries, no memory kept for the rest of the session, and a toolkit or
//! driver crash only ends the prompt (and counts as no). Qt comes from a small library
//! built from qt.cpp and carried inside the executable; GTK 4 is loaded by name.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::foreign::zv2::client::{zxdg_imported_v2::ZxdgImportedV2, zxdg_importer_v2::ZxdgImporterV2};

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct Request {
    /// mps's window, as `Msg::WindowHandle` gave it: the dialog stays above it
    pub parent: Option<String>,
    pub title: String,
    pub plugin: String,
    /// what it wants to do ("send a web request to")
    pub action: String,
    /// and to what ("example.org"); several are listed. None: `action` says it all
    pub targets: Vec<String>,
    pub question: String,
    pub remember: String,
    /// yes to just this
    pub yes: String,
    /// yes to any site or folder, where there is such an answer
    pub any: Option<String>,
    pub no: String,
}

/// the longest a name or target is shown (of longer ones the middle is left out: a path's end
/// says which file it is, a host's whose it is)
const SHOWN_CHARS: usize = 72;

fn shorten(s: &str) -> String {
    let n = s.chars().count();
    let s = if n <= SHOWN_CHARS {
        s.to_string()
    } else {
        let start = SHOWN_CHARS / 3;
        s.chars().take(start).chain(['…']).chain(s.chars().skip(n - (SHOWN_CHARS - 1 - start))).collect()
    };
    // (a word joiner after each hyphen: "show-text" isn't split across lines)
    s.replace('-', "-\u{2060}")
}

/// escapes text for Qt's rich text and Pango markup alike, so a plugin's name or a host
/// can't bring in formatting of its own
fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

impl Request {
    /// the request: the plugin and what it wants in bold, one thing in the sentence, several under it
    fn sentence(&self, line: &str) -> String {
        let bold = |s: &String| format!("<b>\"{}\"</b>", escape(&shorten(s)));
        let start = format!("{} is requesting to {}", bold(&self.plugin), escape(&self.action));
        match &self.targets[..] {
            [] => format!("{} is requesting to <b>{}</b>.", bold(&self.plugin), escape(&self.action)),
            [one] => format!("{start} {}.", bold(one)),
            many => format!("{start}{line}{}", many.iter().map(bold).collect::<Vec<_>>().join(line)),
        }
    }

    /// for Qt: centred, the question after a gap
    fn qt_html(&self) -> String {
        format!(
            "<div align=\"center\"><p style=\"margin:0\">{}</p>\
             <p style=\"margin:12px 0 0 0\">{}</p></div>",
            self.sentence("<br>"),
            escape(&self.question)
        )
    }

    /// the same for GTK (Pango markup)
    fn pango_markup(&self) -> String {
        format!(
            "{}\n<span size=\"50%\">\n</span>{}",
            self.sentence("\n"),
            escape(&self.question)
        )
    }
}

#[derive(Debug, PartialEq)]
pub enum Answer {
    /// `any`: to any site or folder
    Yes { any: bool, remember: bool },
    No { remember: bool },
    /// no dialog could be shown (counts as no)
    Unavailable(String),
}

/// milliseconds before Yes can be pressed
const YES_DELAY_MS: c_int = 600;

/// asks, with Qt first and GTK 4 if Qt can't show it (MPS_PROMPT_TOOLKIT=qt or gtk
/// forces one, for testing; none shows nothing, so every prompt counts as no)
pub fn ask(req: &Request) -> Answer {
    let forced = std::env::var("MPS_PROMPT_TOOLKIT").ok();
    let order: Vec<&str> = match forced.as_deref() {
        Some("qt") => vec!["qt"],
        Some("gtk") => vec!["gtk"],
        Some("none") => return Answer::Unavailable("MPS_PROMPT_TOOLKIT=none".into()),
        _ => vec!["qt", "gtk"],
    };
    let mut why = vec![];
    for tk in order {
        match run_child(tk, req) {
            Ok(a) => return a,
            Err(e) => why.push(format!("{tk}: {e}")),
        }
    }
    Answer::Unavailable(why.join("; "))
}

fn run_child(tk: &str, req: &Request) -> Result<Answer, String> {
    // Qt asks the desktop portal to register the app by its desktop file, and warns when
    // there's none ("App info not found for 'mps'"); the prompt doesn't need the portal,
    // so that warning is turned off for it (the user's own rules are kept)
    let rule = "qt.qpa.services.warning=false";
    let rules = match std::env::var("QT_LOGGING_RULES") {
        Ok(r) if !r.is_empty() => format!("{r};{rule}"),
        _ => rule.to_string(),
    };
    let mut child = Command::new(crate::app::paths::ITSELF)
        .arg0("mps")
        .args(["--mps-prompt", tk])
        .env("QT_LOGGING_RULES", rules)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| e.to_string())?;
    let json = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    child.stdin.take().unwrap().write_all(&json).map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let line = String::from_utf8_lossy(&out.stdout);
    let line = line.lines().last().unwrap_or("").trim();
    match line {
        "yes 0" => Ok(Answer::Yes { any: false, remember: false }),
        "yes 1" => Ok(Answer::Yes { any: false, remember: true }),
        "any 0" if req.any.is_some() => Ok(Answer::Yes { any: true, remember: false }),
        "any 1" if req.any.is_some() => Ok(Answer::Yes { any: true, remember: true }),
        "no 0" => Ok(Answer::No { remember: false }),
        "no 1" => Ok(Answer::No { remember: true }),
        l if l.starts_with("unavailable: ") => Err(l["unavailable: ".len()..].to_string()),
        _ => Err(format!("the dialog ended without an answer ({})", out.status)),
    }
}

/// what was pressed in the dialog
#[derive(Clone, Copy)]
enum Button {
    No,
    Yes,
    Any,
}
impl Button {
    fn word(self) -> &'static str {
        match self {
            Button::No => "no",
            Button::Yes => "yes",
            Button::Any => "any",
        }
    }
}

/// `mps --mps-prompt <toolkit>`: shows the dialog and prints the answer
pub fn child_main(tk: &str) -> ! {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let answer = match serde_json::from_str::<Request>(&input) {
        Err(e) => Err(format!("bad request: {e}")),
        Ok(req) => match tk {
            "qt" => qt(&req),
            "gtk" => gtk(&req),
            other => Err(format!("no toolkit \"{other}\"")),
        },
    };
    match answer {
        Ok((button, remember)) => println!("{} {}", button.word(), remember as u8),
        Err(e) => println!("unavailable: {e}"),
    }
    let _ = std::io::stdout().flush();
    std::process::exit(0);
}

pub fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap()
}

pub unsafe fn dlerror_string() -> String {
    let e = libc::dlerror();
    if e.is_null() {
        "unknown error".into()
    } else {
        CStr::from_ptr(e).to_string_lossy().into_owned()
    }
}

// ---------------------------------------------------------------- above the player's window

struct Own;
impl Dispatch<WlRegistry, GlobalListContents> for Own {
    fn event(_: &mut Own, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Own>) {}
}
wayland_client::delegate_noop!(Own: ignore ZxdgImporterV2);
wayland_client::delegate_noop!(Own: ignore ZxdgImportedV2);

/// makes the toolkit's window (its wl_display and wl_surface) belong to mps's (xdg-foreign). Without it, a click on the
/// player would put the player over the question it's waiting for
unsafe fn belong(display: *mut c_void, surface: *mut c_void, handle: &str) -> Result<(), Box<dyn std::error::Error>> {
    if display.is_null() || surface.is_null() {
        return Err("no Wayland window".into());
    }
    let conn = Connection::from_backend(Backend::from_foreign_display(display.cast()));
    let (globals, queue) = registry_queue_init::<Own>(&conn)?;
    let importer: ZxdgImporterV2 = globals.bind(&queue.handle(), 1..=1, ())?;
    let player = importer.import_toplevel(handle.into(), &queue.handle(), ());
    let ours = WlSurface::from_id(&conn, ObjectId::from_ptr(WlSurface::interface(), surface.cast())?)?;
    player.set_parent_of(&ours);
    conn.flush()?;
    // (it holds as long as these are there: until this copy of mps ends)
    std::mem::forget((queue, conn));
    Ok(())
}

fn try_belong(display: *mut c_void, surface: *mut c_void, parent: Option<&str>) {
    let Some(handle) = parent else { return };
    if let Err(e) = unsafe { belong(display, surface, handle) } {
        eprintln!("the permission prompt isn't tied to the window: {e}");
    }
}

// ---------------------------------------------------------------- Qt

/// a function of the Qt library mps carries (build.rs)
#[cfg(mps_qt)]
pub unsafe fn qt_function(name: &CStr) -> Result<*mut c_void, String> {
    static LIB: &[u8] = include_bytes!(env!("MPS_QT_PROMPT_LIB"));
    // (loaded from memory: nothing is written to disk)
    let fd = libc::memfd_create(c"mps-qt".as_ptr(), 0);
    if fd < 0 {
        return Err("memfd_create failed".into());
    }
    let mut written = 0;
    while written < LIB.len() {
        let n = libc::write(fd, LIB[written..].as_ptr() as *const c_void, LIB.len() - written);
        if n <= 0 {
            return Err("couldn't stage the Qt library".into());
        }
        written += n as usize;
    }
    let path = cstr(&format!("/proc/self/fd/{fd}"));
    let h = libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
    if h.is_null() {
        return Err(format!("Qt isn't installed ({})", dlerror_string()));
    }
    let f = libc::dlsym(h, name.as_ptr());
    if f.is_null() { Err(dlerror_string()) } else { Ok(f) }
}

#[cfg(not(mps_qt))]
pub unsafe fn qt_function(_: &CStr) -> Result<*mut c_void, String> {
    Err("this build of mps has no Qt parts (Qt 6 Widgets wasn't found when it was built)".into())
}

fn qt(req: &Request) -> Result<(Button, bool), String> {
    type Belong = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);
    unsafe extern "C" fn tie(display: *mut c_void, surface: *mut c_void, req: *mut c_void) {
        try_belong(display, surface, (*(req as *const Request)).parent.as_deref());
    }
    type F = unsafe extern "C" fn(*const c_char, *const c_char, *const c_char, *const c_char, *const c_char, *const c_char, c_int, *mut c_int, Belong, *mut c_void) -> c_int;
    unsafe {
        let f = qt_function(c"mps_prompt_qt")?;
        let f: F = std::mem::transmute(f);
        let (t, x, r, y, n) = (cstr(&req.title), cstr(&req.qt_html()), cstr(&req.remember), cstr(&req.yes), cstr(&req.no));
        let mut remember: c_int = 0;
        let any = req.any.as_deref().map(cstr);
        let pressed = f(t.as_ptr(), x.as_ptr(), r.as_ptr(), y.as_ptr(), any.as_ref().map_or(std::ptr::null(), |a| a.as_ptr()), n.as_ptr(), YES_DELAY_MS, &mut remember, tie, req as *const Request as *mut c_void);
        let button = match pressed {
            1 => Button::Yes,
            2 => Button::Any,
            _ => Button::No,
        };
        Ok((button, remember == 1))
    }
}

// ---------------------------------------------------------------- GTK 4

/// what the GTK callbacks share
struct GtkState {
    /// Yes counts only after this (GTK ignores a click on a button that became
    /// sensitive under a still pointer, so the button isn't greyed out; clicks are)
    yes_from: std::time::Instant,
    answer: Option<Button>,
    remember: bool,
    check: *mut c_void,
    get_active: unsafe extern "C" fn(*mut c_void) -> c_int,
}

fn gtk(req: &Request) -> Result<(Button, bool), String> {
    type Widget = *mut c_void;
    unsafe {
        let h = libc::dlopen(c"libgtk-4.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if h.is_null() {
            return Err(format!("GTK 4 isn't installed ({})", dlerror_string()));
        }
        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                let p = libc::dlsym(h, concat!($name, "\0").as_ptr() as *const c_char);
                if p.is_null() {
                    return Err(format!("GTK 4 has no {}", $name));
                }
                std::mem::transmute::<*mut c_void, $ty>(p)
            }};
        }
        let g_set_prgname = sym!("g_set_prgname", unsafe extern "C" fn(*const c_char));
        let gtk_init_check = sym!("gtk_init_check", unsafe extern "C" fn() -> c_int);
        let window_new = sym!("gtk_window_new", unsafe extern "C" fn() -> Widget);
        let window_set_title = sym!("gtk_window_set_title", unsafe extern "C" fn(Widget, *const c_char));
        let window_set_child = sym!("gtk_window_set_child", unsafe extern "C" fn(Widget, Widget));
        let window_set_resizable = sym!("gtk_window_set_resizable", unsafe extern "C" fn(Widget, c_int));
        let window_set_default_widget = sym!("gtk_window_set_default_widget", unsafe extern "C" fn(Widget, Widget));
        let window_present = sym!("gtk_window_present", unsafe extern "C" fn(Widget));
        let window_destroy = sym!("gtk_window_destroy", unsafe extern "C" fn(Widget));
        let box_new = sym!("gtk_box_new", unsafe extern "C" fn(c_int, c_int) -> Widget);
        let box_append = sym!("gtk_box_append", unsafe extern "C" fn(Widget, Widget));
        let label_new = sym!("gtk_label_new", unsafe extern "C" fn(*const c_char) -> Widget);
        let label_set_wrap = sym!("gtk_label_set_wrap", unsafe extern "C" fn(Widget, c_int));
        let label_set_xalign = sym!("gtk_label_set_xalign", unsafe extern "C" fn(Widget, f32));
        let label_set_markup = sym!("gtk_label_set_markup", unsafe extern "C" fn(Widget, *const c_char));
        let label_set_justify = sym!("gtk_label_set_justify", unsafe extern "C" fn(Widget, c_int));
        let label_set_max_width_chars = sym!("gtk_label_set_max_width_chars", unsafe extern "C" fn(Widget, c_int));
        let label_set_width_chars = sym!("gtk_label_set_width_chars", unsafe extern "C" fn(Widget, c_int));
        let window_set_icon_name = sym!("gtk_window_set_icon_name", unsafe extern "C" fn(Widget, *const c_char));
        let check_new = sym!("gtk_check_button_new_with_label", unsafe extern "C" fn(*const c_char) -> Widget);
        let check_get_active = sym!("gtk_check_button_get_active", unsafe extern "C" fn(Widget) -> c_int);
        let button_new = sym!("gtk_button_new_with_label", unsafe extern "C" fn(*const c_char) -> Widget);
        let set_hexpand = sym!("gtk_widget_set_hexpand", unsafe extern "C" fn(Widget, c_int));
        let set_valign = sym!("gtk_widget_set_valign", unsafe extern "C" fn(Widget, c_int));
        let add_controller = sym!("gtk_widget_add_controller", unsafe extern "C" fn(Widget, *mut c_void));
        let key_controller_new = sym!("gtk_event_controller_key_new", unsafe extern "C" fn() -> *mut c_void);
        let margin: [unsafe extern "C" fn(Widget, c_int); 4] = [
            sym!("gtk_widget_set_margin_top", unsafe extern "C" fn(Widget, c_int)),
            sym!("gtk_widget_set_margin_bottom", unsafe extern "C" fn(Widget, c_int)),
            sym!("gtk_widget_set_margin_start", unsafe extern "C" fn(Widget, c_int)),
            sym!("gtk_widget_set_margin_end", unsafe extern "C" fn(Widget, c_int)),
        ];
        let connect = sym!(
            "g_signal_connect_data",
            unsafe extern "C" fn(*mut c_void, *const c_char, *const c_void, *mut c_void, *const c_void, c_int) -> u64
        );
        let iterate = sym!("g_main_context_iteration", unsafe extern "C" fn(*mut c_void, c_int) -> c_int);

        let display_default = sym!("gdk_display_get_default", unsafe extern "C" fn() -> *mut c_void);
        let native_surface = sym!("gtk_native_get_surface", unsafe extern "C" fn(Widget) -> *mut c_void);
        // (a GTK built without Wayland doesn't have these)
        type Get = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
        let wl_display = std::mem::transmute::<*mut c_void, Option<Get>>(libc::dlsym(h, c"gdk_wayland_display_get_wl_display".as_ptr()));
        let wl_surface = std::mem::transmute::<*mut c_void, Option<Get>>(libc::dlsym(h, c"gdk_wayland_surface_get_wl_surface".as_ptr()));

        g_set_prgname(c"mps".as_ptr());
        if gtk_init_check() == 0 {
            return Err("GTK can't open the display".into());
        }

        let (t, x, r, y, n) = (cstr(&req.title), cstr(&req.pango_markup()), cstr(&req.remember), cstr(&req.yes), cstr(&req.no));
        let win = window_new();
        window_set_title(win, t.as_ptr());
        // (the warning sign is the window's icon, not a picture beside the text)
        window_set_icon_name(win, c"dialog-warning".as_ptr());
        window_set_resizable(win, 0);

        const HORIZONTAL: c_int = 0;
        const VERTICAL: c_int = 1;
        let outer = box_new(VERTICAL, 18);
        for m in margin {
            m(outer, 20);
        }
        // wide enough for the title in the header bar (it shares it with the window's
        // buttons); the sentence wraps within that
        let chars = (req.title.chars().count() + 24).max(44) as c_int;
        // (markup built from escaped text: see escape)
        let label = label_new(std::ptr::null());
        label_set_markup(label, x.as_ptr());
        const JUSTIFY_CENTER: c_int = 2;
        label_set_justify(label, JUSTIFY_CENTER);
        label_set_wrap(label, 1);
        label_set_xalign(label, 0.5);
        label_set_width_chars(label, chars);
        label_set_max_width_chars(label, chars);
        let row = box_new(HORIZONTAL, 8);
        let check = check_new(r.as_ptr());
        set_hexpand(check, 1);
        let yes = button_new(y.as_ptr());
        let any = req.any.as_deref().map(|a| button_new(cstr(a).as_ptr()));
        let no = button_new(n.as_ptr());
        const ALIGN_CENTER: c_int = 3;
        set_valign(yes, ALIGN_CENTER);
        set_valign(no, ALIGN_CENTER);
        box_append(row, check);
        box_append(row, yes);
        if let Some(any) = any {
            set_valign(any, ALIGN_CENTER);
            box_append(row, any);
        }
        box_append(row, no);
        box_append(outer, label);
        box_append(outer, row);
        window_set_child(win, outer);
        window_set_default_widget(win, no);

        let mut st = Box::new(GtkState { yes_from: std::time::Instant::now(), answer: None, remember: false, check, get_active: check_get_active });
        let data = &mut *st as *mut GtkState as *mut c_void;

        unsafe fn agree(d: *mut c_void, button: Button) {
            let s = &mut *(d as *mut GtkState);
            if std::time::Instant::now() < s.yes_from {
                return;
            }
            s.remember = (s.get_active)(s.check) != 0;
            s.answer = Some(button);
        }
        unsafe extern "C" fn on_yes(_b: *mut c_void, d: *mut c_void) {
            agree(d, Button::Yes);
        }
        unsafe extern "C" fn on_any(_b: *mut c_void, d: *mut c_void) {
            agree(d, Button::Any);
        }
        unsafe extern "C" fn on_no(_b: *mut c_void, d: *mut c_void) {
            let s = &mut *(d as *mut GtkState);
            s.remember = (s.get_active)(s.check) != 0;
            s.answer = Some(Button::No);
        }
        unsafe extern "C" fn on_close(_w: *mut c_void, d: *mut c_void) -> c_int {
            let s = &mut *(d as *mut GtkState);
            if s.answer.is_none() {
                s.remember = (s.get_active)(s.check) != 0;
                    s.answer = Some(Button::No);
            }
            1 // (we close it ourselves)
        }
        unsafe extern "C" fn on_key(_c: *mut c_void, keyval: u32, _code: u32, _mods: u32, d: *mut c_void) -> c_int {
            const ESCAPE: u32 = 0xff1b;
            if keyval == ESCAPE {
                let s = &mut *(d as *mut GtkState);
                s.remember = (s.get_active)(s.check) != 0;
                    s.answer = Some(Button::No);
                return 1;
            }
            0
        }
        connect(yes, c"clicked".as_ptr(), on_yes as *const c_void, data, std::ptr::null(), 0);
        if let Some(any) = any {
            connect(any, c"clicked".as_ptr(), on_any as *const c_void, data, std::ptr::null(), 0);
        }
        connect(no, c"clicked".as_ptr(), on_no as *const c_void, data, std::ptr::null(), 0);
        connect(win, c"close-request".as_ptr(), on_close as *const c_void, data, std::ptr::null(), 0);
        let keys = key_controller_new();
        connect(keys, c"key-pressed".as_ptr(), on_key as *const c_void, data, std::ptr::null(), 0);
        add_controller(win, keys);
        window_present(win);
        // (null where GTK isn't on Wayland)
        if let (Some(display), Some(surface)) = (wl_display, wl_surface) {
            try_belong(display(display_default()), surface(native_surface(win)), req.parent.as_deref());
        }
        // Yes can't be pressed straight away: a click or key meant for the player when
        // the dialog appears doesn't land on it
        st.yes_from = std::time::Instant::now() + std::time::Duration::from_millis(YES_DELAY_MS as u64);
        while st.answer.is_none() {
            iterate(std::ptr::null_mut(), 1);
        }
        window_destroy(win);
        while iterate(std::ptr::null_mut(), 0) != 0 {}
        Ok((st.answer.unwrap(), st.remember))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn long_names_keep_their_ends() {
        assert_eq!(super::shorten("example.org"), "example.org");
        let s = super::shorten(&format!("/home/someone/{}/run.sh", "x".repeat(200)));
        assert_eq!(s.chars().count(), super::SHOWN_CHARS);
        assert!(s.starts_with("/home/someone/x") && s.contains('…') && s.ends_with("x/run.sh"));
    }
}
