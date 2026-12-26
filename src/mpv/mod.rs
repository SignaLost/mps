//! The libmpv functions mps uses (client.h, render.h, render_gl.h of mpv 0.42), and
//! conversion of mpv's data (mpv_node) to and from a plain Rust value that can be
//! passed between threads.

#![allow(non_camel_case_types, dead_code)]

pub mod events;

use std::ffi::{c_char, c_int, c_void, CStr, CString};

#[repr(C)]
pub struct mpv_handle {
    _p: [u8; 0],
}
#[repr(C)]
pub struct mpv_render_context {
    _p: [u8; 0],
}
#[repr(C)]
pub struct mpv_event {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}
#[repr(C)]
pub struct mpv_event_property {
    pub name: *const c_char,
    pub format: c_int,
    pub data: *mut c_void,
}
#[repr(C)]
pub struct mpv_event_end_file {
    pub reason: c_int,
    pub error: c_int,
    pub playlist_entry_id: i64,
    pub playlist_insert_id: i64,
    pub playlist_insert_num_entries: c_int,
}
#[repr(C)]
pub struct mpv_event_log_message {
    pub prefix: *const c_char,
    pub level: *const c_char,
    pub text: *const c_char,
    pub log_level: c_int,
}
#[repr(C)]
pub struct mpv_event_start_file {
    pub playlist_entry_id: i64,
}
#[repr(C)]
pub struct mpv_event_hook {
    pub name: *const c_char,
    pub id: u64,
}
#[repr(C)]
pub struct mpv_event_command {
    pub result: mpv_node,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union mpv_node_u {
    pub string: *mut c_char,
    pub flag: c_int,
    pub int64: i64,
    pub double_: f64,
    pub list: *mut mpv_node_list,
    pub ba: *mut mpv_byte_array,
}
#[repr(C)]
pub struct mpv_node {
    pub u: mpv_node_u,
    pub format: c_int,
}
#[repr(C)]
pub struct mpv_node_list {
    pub num: c_int,
    pub values: *mut mpv_node,
    pub keys: *mut *mut c_char,
}
#[repr(C)]
pub struct mpv_byte_array {
    pub data: *mut c_void,
    pub size: usize,
}

pub const MPV_EVENT_NONE: c_int = 0;
pub const MPV_EVENT_SHUTDOWN: c_int = 1;
pub const MPV_EVENT_LOG_MESSAGE: c_int = 2;
pub const MPV_EVENT_COMMAND_REPLY: c_int = 5;
pub const MPV_EVENT_START_FILE: c_int = 6;
pub const MPV_EVENT_END_FILE: c_int = 7;
pub const MPV_EVENT_FILE_LOADED: c_int = 8;
pub const MPV_EVENT_SEEK: c_int = 20;
pub const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;
pub const MPV_EVENT_PROPERTY_CHANGE: c_int = 22;
pub const MPV_EVENT_QUEUE_OVERFLOW: c_int = 24;
pub const MPV_EVENT_HOOK: c_int = 25;

pub const MPV_FORMAT_NONE: c_int = 0;
pub const MPV_FORMAT_STRING: c_int = 1;
pub const MPV_FORMAT_FLAG: c_int = 3;
pub const MPV_FORMAT_INT64: c_int = 4;
pub const MPV_FORMAT_DOUBLE: c_int = 5;
pub const MPV_FORMAT_NODE: c_int = 6;
pub const MPV_FORMAT_NODE_ARRAY: c_int = 7;
pub const MPV_FORMAT_NODE_MAP: c_int = 8;
pub const MPV_FORMAT_BYTE_ARRAY: c_int = 9;

// render.h: mpv_render_param_type
pub const MPV_RENDER_PARAM_INVALID: c_int = 0;
pub const MPV_RENDER_PARAM_API_TYPE: c_int = 1;
pub const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
pub const MPV_RENDER_PARAM_OPENGL_FBO: c_int = 3;
pub const MPV_RENDER_PARAM_FLIP_Y: c_int = 4;
pub const MPV_RENDER_PARAM_WL_DISPLAY: c_int = 9;
pub const MPV_RENDER_PARAM_ADVANCED_CONTROL: c_int = 10;
pub const MPV_RENDER_PARAM_NEXT_FRAME_INFO: c_int = 11;
pub const MPV_RENDER_PARAM_SKIP_RENDERING: c_int = 13;
pub const MPV_RENDER_PARAM_RENDERER: c_int = 23; // (API 2.7, mpv 0.43+)
pub const MPV_RENDER_UPDATE_FRAME: u64 = 1;

#[repr(C)]
pub struct mpv_render_param {
    pub type_: c_int,
    pub data: *mut c_void,
}
#[repr(C)]
pub struct mpv_opengl_init_params {
    pub get_proc_address: Option<unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void>,
    pub get_proc_address_ctx: *mut c_void,
}
/// what mpv says about the next frame (render.h): flags, and when it's meant to be shown
/// (mpv's clock in nanoseconds, as mpv_get_time_ns: vo.h's vo_frame.pts; 0 for a redraw)
#[repr(C)]
#[derive(Default)]
pub struct mpv_render_frame_info {
    pub flags: u64,
    pub target_time: i64,
}

#[repr(C)]
pub struct mpv_opengl_fbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

#[link(name = "mpv")]
extern "C" {
    pub fn mpv_client_api_version() -> std::ffi::c_ulong;
    pub fn mpv_error_string(error: c_int) -> *const c_char;
    pub fn mpv_event_name(event: c_int) -> *const c_char;
    pub fn mpv_create() -> *mut mpv_handle;
    pub fn mpv_initialize(ctx: *mut mpv_handle) -> c_int;
    pub fn mpv_terminate_destroy(ctx: *mut mpv_handle);
    pub fn mpv_set_option(ctx: *mut mpv_handle, name: *const c_char, format: c_int, data: *mut c_void) -> c_int;
    pub fn mpv_set_option_string(ctx: *mut mpv_handle, name: *const c_char, data: *const c_char) -> c_int;
    pub fn mpv_set_property_string(ctx: *mut mpv_handle, name: *const c_char, data: *const c_char) -> c_int;
    pub fn mpv_set_property(ctx: *mut mpv_handle, name: *const c_char, format: c_int, data: *mut c_void) -> c_int;
    pub fn mpv_get_property(ctx: *mut mpv_handle, name: *const c_char, format: c_int, data: *mut c_void) -> c_int;
    pub fn mpv_get_property_string(ctx: *mut mpv_handle, name: *const c_char) -> *mut c_char;
    pub fn mpv_command(ctx: *mut mpv_handle, args: *const *const c_char) -> c_int;
    pub fn mpv_command_async(ctx: *mut mpv_handle, reply_userdata: u64, args: *const *const c_char) -> c_int;
    pub fn mpv_command_node(ctx: *mut mpv_handle, args: *mut mpv_node, result: *mut mpv_node) -> c_int;
    pub fn mpv_command_node_async(ctx: *mut mpv_handle, reply_userdata: u64, args: *mut mpv_node) -> c_int;
    pub fn mpv_observe_property(ctx: *mut mpv_handle, reply_userdata: u64, name: *const c_char, format: c_int) -> c_int;
    pub fn mpv_unobserve_property(ctx: *mut mpv_handle, registered_reply_userdata: u64) -> c_int;
    pub fn mpv_create_weak_client(ctx: *mut mpv_handle, name: *const c_char) -> *mut mpv_handle;
    pub fn mpv_destroy(ctx: *mut mpv_handle);
    pub fn mpv_request_event(ctx: *mut mpv_handle, event: c_int, enable: c_int) -> c_int;
    pub fn mpv_request_log_messages(ctx: *mut mpv_handle, min_level: *const c_char) -> c_int;
    pub fn mpv_hook_add(ctx: *mut mpv_handle, reply_userdata: u64, name: *const c_char, priority: c_int) -> c_int;
    pub fn mpv_hook_continue(ctx: *mut mpv_handle, id: u64) -> c_int;
    pub fn mpv_free(data: *mut c_void);
    pub fn mpv_free_node_contents(node: *mut mpv_node);
    pub fn mpv_wait_event(ctx: *mut mpv_handle, timeout: f64) -> *mut mpv_event;
    pub fn mpv_wakeup(ctx: *mut mpv_handle);

    pub fn mpv_render_context_create(res: *mut *mut mpv_render_context, mpv: *mut mpv_handle, params: *mut mpv_render_param) -> c_int;
    pub fn mpv_render_context_set_update_callback(ctx: *mut mpv_render_context, callback: Option<unsafe extern "C" fn(*mut c_void)>, callback_ctx: *mut c_void);
    pub fn mpv_render_context_update(ctx: *mut mpv_render_context) -> u64;
    pub fn mpv_render_context_render(ctx: *mut mpv_render_context, params: *mut mpv_render_param) -> c_int;
    pub fn mpv_render_context_report_swap(ctx: *mut mpv_render_context);
    pub fn mpv_render_context_get_info(ctx: *mut mpv_render_context, param: mpv_render_param) -> c_int;
    pub fn mpv_get_time_ns(ctx: *mut mpv_handle) -> i64;
    pub fn mpv_render_context_free(ctx: *mut mpv_render_context);
}

/// a value from or for mpv, independent of any thread or Lua state
#[derive(Clone, Debug, PartialEq)]
pub enum PVal {
    Nil,
    Bool(bool),
    Int(i64),
    Num(f64),
    Str(String),
    List(Vec<PVal>),
    Map(Vec<(String, PVal)>),
}

unsafe fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

/// reads an mpv_node (mpv keeps ownership)
pub unsafe fn from_node(n: &mpv_node) -> PVal {
    match n.format {
        MPV_FORMAT_STRING => PVal::Str(cstr(n.u.string)),
        MPV_FORMAT_FLAG => PVal::Bool(n.u.flag != 0),
        MPV_FORMAT_INT64 => PVal::Int(n.u.int64),
        MPV_FORMAT_DOUBLE => PVal::Num(n.u.double_),
        MPV_FORMAT_NODE_ARRAY | MPV_FORMAT_NODE_MAP => {
            let l = &*n.u.list;
            let vals = std::slice::from_raw_parts(l.values, l.num.max(0) as usize);
            if n.format == MPV_FORMAT_NODE_ARRAY {
                PVal::List(vals.iter().map(|v| from_node(v)).collect())
            } else {
                let keys = std::slice::from_raw_parts(l.keys, l.num.max(0) as usize);
                PVal::Map(keys.iter().zip(vals).map(|(k, v)| (cstr(*k), from_node(v))).collect())
            }
        }
        _ => PVal::Nil,
    }
}

/// owns the memory of an mpv_node built from a PVal, for as long as mpv needs it
#[derive(Default)]
struct Arena {
    strs: Vec<CString>,
    nodes: Vec<Vec<mpv_node>>,
    keys: Vec<Vec<*mut c_char>>,
    /// (boxed: nodes point at them, so they mustn't move when the list grows)
    #[allow(clippy::vec_box)]
    lists: Vec<Box<mpv_node_list>>,
}

fn build(a: &mut Arena, v: &PVal) -> mpv_node {
    let str_ptr = |a: &mut Arena, s: &str| {
        let c = CString::new(s.replace('\0', "")).unwrap();
        let p = c.as_ptr() as *mut c_char;
        a.strs.push(c);
        p
    };
    match v {
        PVal::Nil => mpv_node { u: mpv_node_u { int64: 0 }, format: MPV_FORMAT_NONE },
        PVal::Bool(b) => mpv_node { u: mpv_node_u { flag: *b as c_int }, format: MPV_FORMAT_FLAG },
        PVal::Int(i) => mpv_node { u: mpv_node_u { int64: *i }, format: MPV_FORMAT_INT64 },
        PVal::Num(f) => mpv_node { u: mpv_node_u { double_: *f }, format: MPV_FORMAT_DOUBLE },
        PVal::Str(s) => mpv_node { u: mpv_node_u { string: str_ptr(a, s) }, format: MPV_FORMAT_STRING },
        PVal::List(items) => {
            let mut vals: Vec<mpv_node> = items.iter().map(|i| build(a, i)).collect();
            let list = Box::new(mpv_node_list { num: vals.len() as c_int, values: vals.as_mut_ptr(), keys: std::ptr::null_mut() });
            a.nodes.push(vals);
            let p = &*list as *const mpv_node_list as *mut mpv_node_list;
            a.lists.push(list);
            mpv_node { u: mpv_node_u { list: p }, format: MPV_FORMAT_NODE_ARRAY }
        }
        PVal::Map(items) => {
            let mut vals: Vec<mpv_node> = Vec::with_capacity(items.len());
            let mut keys: Vec<*mut c_char> = Vec::with_capacity(items.len());
            for (k, v) in items {
                keys.push(str_ptr(a, k));
                vals.push(build(a, v));
            }
            let list = Box::new(mpv_node_list { num: vals.len() as c_int, values: vals.as_mut_ptr(), keys: keys.as_mut_ptr() });
            a.nodes.push(vals);
            a.keys.push(keys);
            let p = &*list as *const mpv_node_list as *mut mpv_node_list;
            a.lists.push(list);
            mpv_node { u: mpv_node_u { list: p }, format: MPV_FORMAT_NODE_MAP }
        }
    }
}

/// a handle that can be handed to other threads (the client API is thread-safe)
#[derive(Clone, Copy)]
pub struct Handle(pub *mut mpv_handle);
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

fn with_args<R>(args: &[&str], f: impl FnOnce(*const *const c_char) -> R) -> R {
    let owned: Vec<CString> = args.iter().map(|a| CString::new(*a).unwrap_or_default()).collect();
    let mut ptrs: Vec<*const c_char> = owned.iter().map(|a| a.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    f(ptrs.as_ptr())
}

/// a call that waits for mpv: not counted against a plugin's time (host/plugins/watchdog.rs)
fn wait<T>(f: impl FnOnce() -> T) -> T {
    crate::host::plugins::watchdog::waiting(f)
}

impl Handle {
    /// before mpv_initialize
    pub fn set_option(&self, name: &str, value: &str) -> c_int {
        let (n, v) = (CString::new(name).unwrap(), CString::new(value).unwrap());
        let r = unsafe { mpv_set_option_string(self.0, n.as_ptr(), v.as_ptr()) };
        if r < 0 {
            eprintln!("[mps] option {name}={value}: {}", err(r));
        }
        r
    }
    /// ... to a value that can be a list (lists are of text)
    pub fn set_option_to(&self, name: &str, value: &PVal) {
        let n = CString::new(name).unwrap_or_default();
        let mut arena = Arena::default();
        let mut node = build(&mut arena, value);
        let r = unsafe { mpv_set_option(self.0, n.as_ptr(), MPV_FORMAT_NODE, &mut node as *mut _ as *mut c_void) };
        if r < 0 {
            eprintln!("[mps] config.toml: mpv.{name}: {}", err(r));
        }
    }
    pub fn set_property(&self, name: &str, value: &str) -> c_int {
        let (n, v) = (CString::new(name).unwrap(), CString::new(value).unwrap());
        wait(|| unsafe { mpv_set_property_string(self.0, n.as_ptr(), v.as_ptr()) })
    }
    pub fn command(&self, args: &[&str]) -> c_int {
        wait(|| with_args(args, |p| unsafe { mpv_command(self.0, p) }))
    }
    /// doesn't wait for the player (safe from the threads that must never block on it)
    pub fn command_async(&self, args: &[&str]) {
        self.command_async_as(0, args);
    }
    /// its answer (MPV_EVENT_COMMAND_REPLY) has this id
    pub fn command_async_as(&self, id: u64, args: &[&str]) {
        with_args(args, |p| unsafe { mpv_command_async(self.0, id, p) });
    }
    pub fn property(&self, name: &str) -> Option<String> {
        let n = CString::new(name).unwrap();
        let p = wait(|| unsafe { mpv_get_property_string(self.0, n.as_ptr()) });
        if p.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        unsafe { mpv_free(p as *mut c_void) };
        Some(s)
    }

    // ---- structured values (what plugins use)

    /// a property in its natural type (Err: mpv's error text)
    pub fn get(&self, name: &str) -> Result<PVal, String> {
        let n = CString::new(name).map_err(|e| e.to_string())?;
        let mut node = mpv_node { u: mpv_node_u { int64: 0 }, format: MPV_FORMAT_NONE };
        let r = wait(|| unsafe { mpv_get_property(self.0, n.as_ptr(), MPV_FORMAT_NODE, &mut node as *mut _ as *mut c_void) });
        if r < 0 {
            return Err(err(r));
        }
        let v = unsafe { from_node(&node) };
        unsafe { mpv_free_node_contents(&mut node) };
        Ok(v)
    }
    pub fn set(&self, name: &str, value: &PVal) -> Result<(), String> {
        let n = CString::new(name).map_err(|e| e.to_string())?;
        let mut a = Arena::default();
        let mut node = build(&mut a, value);
        let r = wait(|| unsafe { mpv_set_property(self.0, n.as_ptr(), MPV_FORMAT_NODE, &mut node as *mut _ as *mut c_void) });
        if r < 0 { Err(err(r)) } else { Ok(()) }
    }
    /// a command given as a list (or a map with named arguments); returns its result
    pub fn command_node(&self, args: &PVal) -> Result<PVal, String> {
        let mut a = Arena::default();
        let mut node = build(&mut a, args);
        let mut result = mpv_node { u: mpv_node_u { int64: 0 }, format: MPV_FORMAT_NONE };
        let r = wait(|| unsafe { mpv_command_node(self.0, &mut node, &mut result) });
        if r < 0 {
            return Err(err(r));
        }
        let v = unsafe { from_node(&result) };
        unsafe { mpv_free_node_contents(&mut result) };
        Ok(v)
    }
    pub fn command_node_async(&self, id: u64, args: &PVal) -> Result<(), String> {
        let mut a = Arena::default();
        let mut node = build(&mut a, args);
        let r = unsafe { mpv_command_node_async(self.0, id, &mut node) };
        if r < 0 { Err(err(r)) } else { Ok(()) }
    }
    /// Many commands at once, in order, and waits until all are done. One by one, each waits for the
    /// player to have a moment (2.5 ms here); together they share one. On a client of its own, so
    /// only their answers are waited for; gives the first that failed.
    pub fn commands(&self, list: &[Vec<&str>]) -> Result<(), String> {
        // (a client's queue holds 1000 answers: client.c, MAX_EVENTS)
        const MOST: usize = 500;
        let name = CString::new("mps-many").unwrap();
        let client = unsafe { mpv_create_weak_client(self.0, name.as_ptr()) };
        if client.is_null() {
            return Err("the player is closing".into());
        }
        // (nothing else goes into its queue: MPV_EVENT_* go up to 25, "shutdown" (1) can't be turned off)
        for event in (2..=25).filter(|e| *e != MPV_EVENT_COMMAND_REPLY) {
            unsafe { mpv_request_event(client, event, 0) };
        }
        let mut result = Ok(());
        'all: for part in list.chunks(MOST) {
            let mut waiting = 0;
            for args in part {
                let r = with_args(args, |p| unsafe { mpv_command_async(client, 0, p) });
                if r < 0 {
                    result = result.and(Err(err(r)));
                } else {
                    waiting += 1;
                }
            }
            while waiting > 0 {
                let e = unsafe { &*mpv_wait_event(client, -1.0) };
                match e.event_id {
                    MPV_EVENT_COMMAND_REPLY => {
                        waiting -= 1;
                        if e.error < 0 {
                            result = result.and(Err(err(e.error)));
                        }
                    }
                    1 => {
                        result = Err("the player is closing".into());
                        break 'all;
                    }
                    _ => {}
                }
            }
        }
        unsafe { mpv_destroy(client) };
        result
    }
    pub fn observe(&self, id: u64, name: &str) -> Result<(), String> {
        let n = CString::new(name).map_err(|e| e.to_string())?;
        let r = unsafe { mpv_observe_property(self.0, id, n.as_ptr(), MPV_FORMAT_NODE) };
        if r < 0 { Err(err(r)) } else { Ok(()) }
    }
    pub fn unobserve(&self, id: u64) {
        unsafe { mpv_unobserve_property(self.0, id) };
    }
    /// registers a hook handler (mpv's priority: lower runs first)
    pub fn hook_add(&self, reply: u64, name: &str, mpv_priority: i32) -> Result<(), String> {
        let n = CString::new(name).map_err(|e| e.to_string())?;
        let r = unsafe { mpv_hook_add(self.0, reply, n.as_ptr(), mpv_priority) };
        if r < 0 { Err(err(r)) } else { Ok(()) }
    }
    /// lets the player go on after a hook (exactly once per hook event)
    pub fn hook_continue(&self, id: u64) {
        unsafe { mpv_hook_continue(self.0, id) };
    }
}

pub fn err(code: c_int) -> String {
    unsafe { CStr::from_ptr(mpv_error_string(code)) }.to_string_lossy().into_owned()
}

pub fn event_name(id: c_int) -> String {
    unsafe { cstr(mpv_event_name(id)) }
}
