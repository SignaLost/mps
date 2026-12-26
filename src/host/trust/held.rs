//! Files and folders opened just where they were checked to be. Between a check and the use of a path a plugin could move a
//! link into it (it can have several jobs going), and the path would lead elsewhere. So a path that was checked (`paths::real`:
//! it has no links in it) is opened without following any, and what's changed is reached through the folder it's in, held open.

use std::fs::{self, File};
use std::io::{Error, ErrorKind, Read, Result};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// opens it; an error if there's a link anywhere in the path. `flags`: libc's
pub fn open(path: &Path, flags: i32) -> Result<File> {
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // Safety: all zeroes is a valid open_how
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (flags | libc::O_CLOEXEC) as u64;
    how.mode = if flags & libc::O_CREAT != 0 { 0o666 } else { 0 };
    how.resolve = libc::RESOLVE_NO_SYMLINKS;
    // Safety: `name` and `how` outlast the call, and the descriptor it gives is ours
    let fd = unsafe { libc::syscall(libc::SYS_openat2, libc::AT_FDCWD, name.as_ptr(), &how, size_of::<libc::open_how>()) };
    if fd >= 0 {
        return Ok(unsafe { File::from_raw_fd(fd as i32) });
    }
    let e = Error::last_os_error();
    Err(if e.raw_os_error() == Some(libc::ELOOP) { Error::other("there's a link in its place now") } else { e })
}

/// all of a file
pub fn read(path: &Path) -> Result<Vec<u8>> {
    // (not waiting: opening a pipe would, until someone writes to it)
    let mut f = open(path, libc::O_RDONLY | libc::O_NONBLOCK)?;
    if !f.metadata()?.is_file() {
        return Err(Error::other("that is no ordinary file"));
    }
    let mut out = vec![];
    f.read_to_end(&mut out)?;
    Ok(out)
}

/// a way to an open file or folder that stays right whatever is moved
pub fn way(f: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd()))
}

/// something in a folder that's held open: `path` leads to it as long as this is there
pub struct Held {
    pub path: PathBuf,
    _folder: Option<File>,
}

/// holds the folder it's in (what's at the path itself may be a link, or nothing)
pub fn hold(path: &Path) -> Result<Held> {
    let (Some(up), Some(name)) = (path.parent(), path.file_name()) else { return Ok(Held { path: path.into(), _folder: None }) };
    let folder = open(up, libc::O_PATH | libc::O_DIRECTORY)?;
    Ok(Held { path: way(&folder).join(name), _folder: Some(folder) })
}

/// makes a folder, and those above it that are missing
pub fn make_folders(path: &Path) -> Result<()> {
    let mut there = path;
    loop {
        match open(there, libc::O_PATH | libc::O_DIRECTORY) {
            Ok(f) if there == path => return drop_ok(f),
            Ok(f) => return fs::create_dir_all(way(&f).join(path.strip_prefix(there).unwrap())),
            Err(e) if e.kind() == ErrorKind::NotFound => there = there.parent().ok_or(e)?,
            Err(e) => return Err(e),
        }
    }
}

fn drop_ok(_: File) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_lead_nowhere() {
        // (left there: it's in the temporary folder)
        let d = fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("mps-held-test-{}", std::process::id()));
        fs::create_dir_all(d.join("secret")).unwrap();
        fs::create_dir_all(d.join("a")).unwrap();
        fs::write(d.join("secret/key"), "S").unwrap();
        fs::write(d.join("a/key"), "fine").unwrap();
        let _ = std::os::unix::fs::symlink(d.join("secret"), d.join("link"));
        assert_eq!(read(&d.join("a/key")).unwrap(), b"fine");
        assert!(read(&d.join("link/key")).is_err() && open(&d.join("link"), libc::O_RDONLY).is_err() && hold(&d.join("link/new")).is_err());
        assert!(make_folders(&d.join("link/x/y")).is_err() && !d.join("secret/x").exists());
        // a folder that's held stays the one it was, whatever takes its place
        let h = hold(&d.join("a/key")).unwrap();
        fs::rename(d.join("a"), d.join("b")).unwrap();
        fs::rename(d.join("link"), d.join("a")).unwrap();
        assert_eq!(fs::read(&h.path).unwrap(), b"fine");
        assert!(read(&d.join("a/key")).is_err());
        fs::rename(d.join("a"), d.join("link")).unwrap();
        make_folders(&d.join("n/m")).unwrap();
        make_folders(&d.join("n/m")).unwrap();
        assert!(d.join("n/m").is_dir());
    }
}
