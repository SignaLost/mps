//! PulseAudio's simple client (simple.h, sample.h and def.h), which PipeWire answers too. Loaded when the first sound plays.

use super::RATE;
use std::ffi::{c_char, c_int, c_void, CStr, CString};

#[repr(C)]
struct Spec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct Buffer {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

const PLAYBACK: c_int = 1;
#[cfg(target_endian = "little")]
const FLOAT32: c_int = 5;
#[cfg(target_endian = "big")]
const FLOAT32: c_int = 6;

type New = unsafe extern "C" fn(*const c_char, *const c_char, c_int, *const c_char, *const c_char, *const Spec, *const c_void, *const Buffer, *mut c_int) -> *mut c_void;
type Write = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
type Drain = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;
type Free = unsafe extern "C" fn(*mut c_void);
type Strerror = unsafe extern "C" fn(c_int) -> *const c_char;

#[derive(Clone, Copy)]
pub struct Lib {
    new: New,
    write: Write,
    drain: Drain,
    free: Free,
    strerror: Strerror,
}

impl Lib {
    pub fn load() -> Result<Lib, String> {
        // Safety: the functions are as their headers say, and the library stays loaded
        unsafe {
            let h = libc::dlopen(c"libpulse-simple.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if h.is_null() {
                return Err("libpulse-simple.so.0 isn't there (PulseAudio's client library)".into());
            }
            let find = |name: &CStr| match libc::dlsym(h, name.as_ptr()) {
                p if p.is_null() => Err(format!("libpulse-simple has no {}", name.to_string_lossy())),
                p => Ok(p),
            };
            Ok(Lib {
                new: std::mem::transmute::<*mut c_void, New>(find(c"pa_simple_new")?),
                write: std::mem::transmute::<*mut c_void, Write>(find(c"pa_simple_write")?),
                drain: std::mem::transmute::<*mut c_void, Drain>(find(c"pa_simple_drain")?),
                free: std::mem::transmute::<*mut c_void, Free>(find(c"pa_simple_free")?),
                // (libpulse's own, which libpulse-simple needs: found through it)
                strerror: std::mem::transmute::<*mut c_void, Strerror>(find(c"pa_strerror")?),
            })
        }
    }

    fn said(&self, error: c_int) -> String {
        // Safety: a text of the library's own, for any number
        let p = unsafe { (self.strerror)(error) };
        if p.is_null() { format!("error {error}") } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
    }

    /// on that device, or the desktop's own where that one isn't there; called `name` in the desktop's mixer. It's written
    /// `piece` samples at a time, and `ahead` of those wait at the server
    pub fn open(&self, device: Option<&str>, name: &CStr, piece: usize, ahead: usize) -> Result<Stream, String> {
        let bytes = |pieces: usize| (pieces * piece * size_of::<[f32; 2]>()) as u32;
        let spec = Spec { format: FLOAT32, rate: RATE, channels: 2 };
        // (`prebuf`: after a pause it goes on with the first piece written)
        let buffer = Buffer { maxlength: u32::MAX, tlength: bytes(ahead), prebuf: bytes(1), minreq: bytes(1), fragsize: u32::MAX };
        let mut error = 0;
        let mut on = |device: *const c_char| {
            // Safety: everything given lasts as long as the call
            unsafe { (self.new)(std::ptr::null(), c"mps".as_ptr(), PLAYBACK, device, name.as_ptr(), &spec, std::ptr::null(), &buffer, &mut error) }
        };
        let mut s = match device.and_then(|d| CString::new(d).ok()) {
            Some(d) => on(d.as_ptr()),
            None => std::ptr::null_mut(),
        };
        if s.is_null() {
            s = on(std::ptr::null());
        }
        if s.is_null() { Err(self.said(error)) } else { Ok(Stream { lib: *self, s }) }
    }
}

pub struct Stream {
    lib: Lib,
    s: *mut c_void,
}

impl Stream {
    /// waits until there's room
    pub fn write(&mut self, piece: &[[f32; 2]]) -> Result<(), String> {
        let mut error = 0;
        // Safety: as many bytes as the piece has
        let r = unsafe { (self.lib.write)(self.s, piece.as_ptr() as *const c_void, size_of_val(piece), &mut error) };
        if r < 0 { Err(self.lib.said(error)) } else { Ok(()) }
    }

    /// waits until all of it was heard
    pub fn drain(&mut self) {
        // Safety: as above
        unsafe { (self.lib.drain)(self.s, &mut 0) };
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Safety: opened by `open`, freed once
        unsafe { (self.lib.free)(self.s) }
    }
}
