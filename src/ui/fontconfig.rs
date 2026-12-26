//! The system's fonts, by fontconfig: the library, as starting `fc-match` for every character
//! held up the plugins for 4 ms each time (a name in Japanese has several).

use std::ffi::{c_char, c_int, c_void, CStr, CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

// (fontconfig.h; a null FcConfig is the system's own, read when it's first needed)
unsafe extern "C" {
    fn FcNameParse(name: *const c_char) -> *mut c_void;
    fn FcConfigSubstitute(config: *mut c_void, p: *mut c_void, kind: c_int) -> c_int;
    fn FcDefaultSubstitute(p: *mut c_void);
    fn FcFontMatch(config: *mut c_void, p: *mut c_void, result: *mut c_int) -> *mut c_void;
    fn FcPatternGetString(p: *const c_void, object: *const c_char, n: c_int, s: *mut *const c_char) -> c_int;
    fn FcPatternGetInteger(p: *const c_void, object: *const c_char, n: c_int, i: *mut c_int) -> c_int;
    fn FcPatternDestroy(p: *mut c_void);
}
const MATCH_PATTERN: c_int = 0;
const FOUND: c_int = 0;

/// the font that suits a pattern best (`sans-serif:weight=80`), as `fc-match` has it: its file,
/// and which one in that it is
pub fn best(pattern: &str) -> Option<(PathBuf, u32)> {
    let name = CString::new(pattern).ok()?;
    // SAFETY: the patterns are ours alone until destroyed, and the path is copied before that
    unsafe {
        let p = FcNameParse(name.as_ptr());
        if p.is_null() {
            return None;
        }
        FcConfigSubstitute(std::ptr::null_mut(), p, MATCH_PATTERN);
        FcDefaultSubstitute(p);
        let mut result = 0;
        let found = FcFontMatch(std::ptr::null_mut(), p, &mut result);
        FcPatternDestroy(p);
        if found.is_null() {
            return None;
        }
        let (mut file, mut index) = (std::ptr::null(), 0);
        let out = (FcPatternGetString(found, c"file".as_ptr(), 0, &mut file) == FOUND).then(|| {
            FcPatternGetInteger(found, c"index".as_ptr(), 0, &mut index);
            // (above the first 16 bits: which of a variable font's named styles)
            (PathBuf::from(OsStr::from_bytes(CStr::from_ptr(file).to_bytes())), index as u32 & 0xffff)
        });
        FcPatternDestroy(found);
        out
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn as_fc_match_has_it() {
        for p in ["sans-serif:weight=80", "sans-serif:weight=200", "sans-serif:charset=65e5:weight=80", "sans-serif:charset=30aa:weight=200", "sans-serif:charset=1f600:weight=80", "sans-serif:charset=5d0:weight=80"] {
            let o = std::process::Command::new("fc-match").args(["-f", "%{index} %{file}", p]).output().unwrap();
            let o = String::from_utf8(o.stdout).unwrap();
            let (index, file) = o.split_once(' ').unwrap();
            let (f, i) = super::best(p).unwrap();
            assert_eq!((f.to_str().unwrap(), i), (file, index.parse::<u32>().unwrap() & 0xffff), "{p}");
        }
    }
}
