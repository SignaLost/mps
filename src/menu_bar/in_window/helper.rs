//! The helper that draws the menu bar: a copy of mps (`mps --mps-menu-bar qt 1280`) that runs Qt
//! (qt.cpp) or GTK 4 inside mps's own small compositor. It gets the menu as a line of JSON on its
//! standard input whenever something changed, and says what's chosen on its standard output.

use crate::menu_bar::{shortcut, Node};
use crate::prompt::{cstr, dlerror_string, qt_function};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CString};

pub fn to_json(n: &Node) -> Value {
    let s = &n.show;
    let key = s.key.as_deref().and_then(shortcut);
    // (as Qt writes keys, and as GTK does)
    let qt = key.as_ref().map(|k| k.iter().map(|p| match p.as_str() { "Control" => "Ctrl", "Super" => "Meta", "plus" => "+", "minus" => "-", p => p }).collect::<Vec<_>>().join("+"));
    let gtk = key.as_ref().map(|k| {
        let (name, mods) = k.split_last().unwrap();
        let name = match name.as_str() {
            "Esc" => "Escape", "Del" => "Delete", "Ins" => "Insert", "PgUp" => "Page_Up", "PgDown" => "Page_Down", "Space" => "space", "Backspace" => "BackSpace",
            "." => "period", "," => "comma", "#" => "numbersign", "/" => "slash", "[" => "bracketleft", "]" => "bracketright",
            n => n,
        };
        let name = if name.chars().count() == 1 { name.to_lowercase() } else { name.to_string() };
        mods.iter().map(|m| format!("<{m}>")).collect::<String>() + &name
    });
    json!({
        "id": n.id, "label": s.label, "key": qt, "accel": gtk, "checked": s.checked, "radio": s.radio,
        "enabled": s.enabled, "line": s.line, "heading": s.heading, "menu": s.menu, "items": n.children.iter().filter(|c| !c.show.hidden).map(to_json).collect::<Vec<_>>(),
    })
}

/// `mps --mps-menu-bar <toolkit> <width>`
pub fn child_main(toolkit: &str, width: &str) -> ! {
    // (what Qt, GTK or a style of theirs prints mustn't be taken for a choice)
    let out = unsafe { libc::dup(1) };
    unsafe { libc::dup2(2, 1) };
    let width = width.parse().unwrap_or(640);
    let r = match toolkit {
        "qt" => qt(out, width),
        "gtk" => gtk(out, width),
        other => Err(format!("no toolkit \"{other}\"")),
    };
    if let Err(e) = &r {
        eprintln!("[mps] the menu bar: {e}");
    }
    std::process::exit(r.is_err() as i32)
}

fn qt(out: c_int, width: c_int) -> Result<(), String> {
    unsafe {
        let f: unsafe extern "C" fn(c_int, c_int, c_int) -> c_int = std::mem::transmute(qt_function(c"mps_bar_qt")?);
        f(0, out, width);
    }
    Ok(())
}

// ---------------------------------------------------------------- GTK 4

type P = *mut c_void;

macro_rules! library {
    ($($name:ident: fn($($a:ty),*) $(-> $r:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct Gtk { $($name: unsafe extern "C" fn($($a),*) $(-> $r)?,)* }
        impl Gtk {
            unsafe fn load() -> Result<Gtk, String> {
                let h = libc::dlopen(c"libgtk-4.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
                if h.is_null() {
                    return Err(format!("GTK 4 isn't installed ({})", dlerror_string()));
                }
                Ok(Gtk { $($name: {
                    let p = libc::dlsym(h, concat!(stringify!($name), "\0").as_ptr() as *const c_char);
                    if p.is_null() {
                        return Err(concat!("GTK 4 has no ", stringify!($name)).into());
                    }
                    std::mem::transmute::<P, unsafe extern "C" fn($($a),*) $(-> $r)?>(p)
                },)* })
            }
        }
    };
}
library! {
    g_set_prgname: fn(*const c_char);
    gtk_init_check: fn() -> c_int;
    gtk_window_new: fn() -> P;
    gtk_window_set_decorated: fn(P, c_int);
    gtk_window_set_default_size: fn(P, c_int, c_int);
    gtk_window_set_child: fn(P, P);
    gtk_window_present: fn(P);
    gtk_popover_menu_bar_new_from_model: fn(P) -> P;
    gtk_widget_insert_action_group: fn(P, *const c_char, P);
    g_menu_new: fn() -> P;
    g_menu_remove_all: fn(P);
    g_menu_model_get_n_items: fn(P) -> c_int;
    g_menu_append_item: fn(P, P);
    g_menu_append_section: fn(P, *const c_char, P);
    g_menu_item_new: fn(*const c_char, *const c_char) -> P;
    g_menu_item_set_submenu: fn(P, P);
    g_menu_item_set_attribute_value: fn(P, *const c_char, P);
    g_menu_item_set_action_and_target_value: fn(P, *const c_char, P);
    g_variant_new_string: fn(*const c_char) -> P;
    g_variant_new_boolean: fn(c_int) -> P;
    g_variant_type_new: fn(*const c_char) -> P;
    g_simple_action_group_new: fn() -> P;
    g_simple_action_new: fn(*const c_char, P) -> P;
    g_simple_action_new_stateful: fn(*const c_char, P, P) -> P;
    g_simple_action_set_enabled: fn(P, c_int);
    g_simple_action_set_state: fn(P, P);
    g_action_map_add_action: fn(P, P);
    g_signal_connect_data: fn(P, *const c_char, *const c_void, P, *const c_void, c_int) -> u64;
    g_object_unref: fn(P);
    g_main_context_iteration: fn(P, c_int) -> c_int;
    g_unix_fd_add: fn(c_int, c_int, *const c_void, P) -> u32;
}

/// a menu's GMenu, and what it was made from
struct Menu {
    model: P,
    made_from: String,
}

struct Bar {
    g: Gtk,
    actions: P,
    menus: HashMap<i64, Menu>,
    known: HashMap<i64, P>,
    out: c_int,
    said: Vec<u8>,
    window: P,
    shown: bool,
    closed: bool,
}

impl Bar {
    unsafe fn action(&mut self, i: &Value) {
        let id = i["id"].as_i64().unwrap_or(0);
        let (check, radio) = (i["checked"].as_bool(), i["radio"].as_bool());
        // (GTK draws a dot for an action with a target, if its state is that target)
        let state = |g: &Gtk| match (check, radio) {
            (Some(on), _) => (g.g_variant_new_boolean)(on as c_int),
            (_, Some(on)) => (g.g_variant_new_string)(if on { c"on" } else { c"off" }.as_ptr()),
            _ => std::ptr::null_mut(),
        };
        let g = &self.g;
        let a = match self.known.get(&id) {
            Some(a) => {
                if check.is_some() || radio.is_some() {
                    (g.g_simple_action_set_state)(*a, state(g));
                }
                *a
            }
            None => {
                let name = cstr(&format!("i{id}"));
                let a = if check.is_none() && radio.is_none() {
                    (g.g_simple_action_new)(name.as_ptr(), std::ptr::null_mut())
                } else {
                    let takes = if radio.is_some() { (g.g_variant_type_new)(c"s".as_ptr()) } else { std::ptr::null_mut() };
                    (g.g_simple_action_new_stateful)(name.as_ptr(), takes, state(g))
                };
                let chosen = Box::into_raw(Box::new((self.out, id)));
                (g.g_signal_connect_data)(a, c"activate".as_ptr(), on_chosen as *const c_void, chosen as P, std::ptr::null(), 0);
                (g.g_action_map_add_action)(self.actions, a);
                self.known.insert(id, a);
                a
            }
        };
        (g.g_simple_action_set_enabled)(a, i["enabled"].as_bool().unwrap_or(true) as c_int);
    }

    /// fills the menu `id`, if it's different from what's there (a menu filled anew while it's open
    /// is drawn anew)
    unsafe fn fill(&mut self, id: i64, items: &[Value]) -> P {
        for i in items {
            if i["menu"] == true {
                self.fill(i["id"].as_i64().unwrap_or(0), i["items"].as_array().map_or(&[], |v| &v[..]));
            } else if i["line"] != true && i["heading"] != true {
                self.action(i);
            }
        }
        let what = items.iter().map(|i| format!("{}\u{1}{}\u{1}{}\u{1}{}{}\n", i["id"], i["label"], i["accel"], i["line"], i["heading"])).collect::<String>();
        let g = &self.g;
        let menu = self.menus.entry(id).or_insert_with(|| Menu { model: (g.g_menu_new)(), made_from: "\0".into() });
        let model = menu.model;
        if menu.made_from == what {
            return model;
        }
        menu.made_from = what;
        (g.g_menu_remove_all)(model);
        let in_bar = id == 0;
        // (each part between lines is a section; a heading begins one, with its title)
        let mut section = (g.g_menu_new)();
        let mut title: Option<CString> = None;
        for i in items {
            if i["line"] == true || i["heading"] == true {
                if (g.g_menu_model_get_n_items)(section) > 0 {
                    (g.g_menu_append_section)(model, title.as_ref().map_or(std::ptr::null(), |t| t.as_ptr()), section);
                }
                (g.g_object_unref)(section);
                section = (g.g_menu_new)();
                title = (i["heading"] == true).then(|| cstr(i["label"].as_str().unwrap_or("")));
                continue;
            }
            let n = i["id"].as_i64().unwrap_or(0);
            let label = cstr(&i["label"].as_str().unwrap_or("").replace('_', "__"));
            let item = (g.g_menu_item_new)(label.as_ptr(), std::ptr::null());
            if i["menu"] == true {
                (g.g_menu_item_set_submenu)(item, self.menus[&n].model);
            } else {
                let target = if i["radio"].is_boolean() { (g.g_variant_new_string)(c"on".as_ptr()) } else { std::ptr::null_mut() };
                (g.g_menu_item_set_action_and_target_value)(item, cstr(&format!("m.i{n}")).as_ptr(), target);
                if let Some(k) = i["accel"].as_str() {
                    (g.g_menu_item_set_attribute_value)(item, c"accel".as_ptr(), (g.g_variant_new_string)(cstr(k).as_ptr()));
                }
            }
            (g.g_menu_append_item)(if in_bar { model } else { section }, item);
            (g.g_object_unref)(item);
        }
        if !in_bar {
            (g.g_menu_append_section)(model, title.as_ref().map_or(std::ptr::null(), |t| t.as_ptr()), section);
        }
        (g.g_object_unref)(section);
        model
    }
}

unsafe extern "C" fn on_chosen(_: P, _: P, chosen: P) {
    let (out, id) = *(chosen as *const (c_int, i64));
    let s = format!("click {id}\n");
    libc::write(out, s.as_ptr() as *const c_void, s.len());
}

unsafe extern "C" fn on_more(fd: c_int, _: c_int, bar: P) -> c_int {
    let bar = &mut *(bar as *mut Bar);
    let mut buf = [0u8; 4096];
    loop {
        match libc::read(fd, buf.as_mut_ptr() as P, buf.len()) {
            n @ 1.. => bar.said.extend(&buf[..n as usize]),
            0 => {
                bar.closed = true;
                return 0;
            }
            _ => break,
        }
    }
    let Some(end) = bar.said.iter().rposition(|b| *b == b'\n') else { return 1 };
    let lines: Vec<u8> = bar.said.drain(..=end).collect();
    // (several at once: the last is how it is now)
    let last = lines[..end].rsplit(|b| *b == b'\n').next().unwrap_or(&[]);
    if let Ok(v) = serde_json::from_slice::<Value>(last) {
        let model = bar.fill(0, v["items"].as_array().map_or(&[], |v| &v[..]));
        // (the window is shown once there's something in it)
        if !std::mem::replace(&mut bar.shown, true) {
            (bar.g.gtk_window_set_child)(bar.window, (bar.g.gtk_popover_menu_bar_new_from_model)(model));
            (bar.g.gtk_window_present)(bar.window);
        }
    }
    1
}

fn gtk(out: c_int, width: c_int) -> Result<(), String> {
    unsafe {
        let g = Gtk::load()?;
        (g.g_set_prgname)(c"mps".as_ptr());
        if (g.gtk_init_check)() == 0 {
            return Err("GTK can't open the display".into());
        }
        let window = (g.gtk_window_new)();
        (g.gtk_window_set_decorated)(window, 0);
        (g.gtk_window_set_default_size)(window, width, -1);
        let actions = (g.g_simple_action_group_new)();
        (g.gtk_widget_insert_action_group)(window, c"m".as_ptr(), actions);
        libc::fcntl(0, libc::F_SETFL, libc::O_NONBLOCK);
        // (GLib has the pointer: from here on the bar is used only through it)
        let data = Box::into_raw(Box::new(Bar { g, actions, menus: HashMap::new(), known: HashMap::new(), out, said: vec![], window, shown: false, closed: false }));
        const IN_OR_GONE: c_int = 1 | 16;
        ((*data).g.g_unix_fd_add)(0, IN_OR_GONE, on_more as *const c_void, data as P);
        // (`on_more` sets `closed` during the iteration, through GLib's copy of the pointer)
        while !std::ptr::read_volatile(&raw const (*data).closed) {
            ((*data).g.g_main_context_iteration)(std::ptr::null_mut(), 1);
        }
        drop(Box::from_raw(data));
    }
    Ok(())
}
