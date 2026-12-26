//! What ass.c offers: its structs, its calls, and a script that's freed with its handle.

use std::ffi::{c_char, c_int, c_longlong, c_void, CString};

#[repr(C)]
pub(super) struct Style {
    pub(super) font: *const c_char,
    pub(super) font_size: f64,
    pub(super) outline_size: f64,
    pub(super) shadow_offset: f64,
    pub(super) spacing: f64,
    pub(super) blur: f64,
    pub(super) color: u32,
    pub(super) outline_color: u32,
    pub(super) back_color: u32,
    pub(super) border_style: c_int,
    pub(super) margin_x: c_int,
    pub(super) margin_y: c_int,
    pub(super) align_x: c_int,
    pub(super) align_y: c_int,
    pub(super) justify: c_int,
    pub(super) bold: c_int,
    pub(super) italic: c_int,
}

#[repr(C)]
pub(super) struct Conf {
    pub(super) w: c_int,
    pub(super) h: c_int,
    pub(super) left: c_int,
    pub(super) right: c_int,
    pub(super) top: c_int,
    pub(super) bottom: c_int,
    pub(super) video_w: c_int,
    pub(super) video_h: c_int,
    pub(super) video_par: f64,
    pub(super) aspect_override: f64,
    pub(super) pos: f64,
    pub(super) scale: f64,
    pub(super) line_spacing: f64,
    pub(super) converted: c_int,
    pub(super) style_override: c_int,
    pub(super) scale_with_window: c_int,
    pub(super) ass_scale_with_window: c_int,
    pub(super) use_margins: c_int,
    pub(super) ass_use_margins: c_int,
    pub(super) scale_by_window: c_int,
    pub(super) scale_signs: c_int,
    pub(super) ass_justify: c_int,
    pub(super) bidi_compat: c_int,
    pub(super) use_video_data: c_int,
    pub(super) hinting: c_int,
    pub(super) shaper: c_int,
    pub(super) own_playres: c_int,
    pub(super) style: Style,
}

#[repr(C)]
pub(super) struct CEvent {
    pub(super) start: c_longlong,
    pub(super) duration: c_longlong,
    pub(super) layer: c_int,
    pub(super) margin_l: c_int,
    pub(super) margin_r: c_int,
    pub(super) margin_v: c_int,
    pub(super) style: *const c_char,
    pub(super) name: *const c_char,
    pub(super) effect: *const c_char,
    pub(super) text: *const c_char,
}

pub(super) type HeaderFn = unsafe extern "C" fn(*mut c_void, *const u8, c_int);

pub(super) type ImageFn = unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, *const u8, u32, c_int, c_int);

extern "C" {
    pub(super) fn mps_sub_new(fonts_dir: *const c_char, embedded_fonts: c_int) -> *mut c_void;
    pub(super) fn mps_sub_free(s: *mut c_void);
    pub(super) fn mps_sub_add_fonts(s: *mut c_void, path: *const c_char) -> c_int;
    pub(super) fn mps_sub_open(s: *mut c_void, header: *const c_char, len: c_int, overrides: *const *const c_char, styles_file: *const c_char, style: *const Style, style_override: c_int, provider: c_int, glyph_limit: c_int, bitmap_max: c_int) -> c_int;
    pub(super) fn mps_sub_configure(s: *mut c_void, c: *const Conf);
    pub(super) fn mps_sub_events(s: *mut c_void, ev: *mut CEvent, n: c_int, clear: *const f64);
    pub(super) fn mps_sub_header(path: *const c_char, index: c_int, got: HeaderFn, ctx: *mut c_void) -> c_int;
    pub(super) fn mps_sub_matrix(s: *const c_void) -> c_int;
    pub(super) fn mps_sub_render(s: *mut c_void, ms: c_longlong, always: c_int, image: ImageFn, ctx: *mut c_void) -> c_int;
}

/// a script open in libass
pub(super) struct Script(pub(super) *mut c_void);

impl Drop for Script {
    fn drop(&mut self) {
        unsafe { mps_sub_free(self.0) }
    }
}

pub(super) fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap()
}
