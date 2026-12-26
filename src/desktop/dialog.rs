//! The desktop's own dialogs for choosing files: the portal's FileChooser.
//!
//! The portal's dialog belongs to another program. It stays above mps's window because it's
//! given a name for that window (xdg-foreign: `Handle`).
//! https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.FileChooser.html

use crate::{window::drops, host::Msg, desktop::portal, App, Own};
use smithay_client_toolkit::dispatch2::Dispatch2;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use wayland_client::{globals::GlobalList, protocol::wl_surface::WlSurface, Connection as Wayland, Proxy, QueueHandle};
use wayland_protocols::xdg::foreign::zv2::client::{
    zxdg_exported_v2::{self, ZxdgExportedV2},
    zxdg_exporter_v2::ZxdgExporterV2,
};

/// what to ask the user for
pub struct Ask {
    pub save: bool,
    pub title: String,
    /// a folder to start in, or a file in it
    pub at: Option<PathBuf>,
    /// name, extensions ("*": any)
    pub types: Vec<(String, Vec<String>)>,
    pub folder: bool,
    pub many: bool,
    /// to save as
    pub name: Option<String>,
    /// mps's window, as `Msg::WindowHandle` gave it
    pub parent: Option<String>,
}

/// a dialog that is open
pub struct Open(Arc<AtomicBool>);

impl Open {
    /// takes it off the screen; that's answered as if the user had closed it
    pub fn close(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// a pattern for an extension: globs tell capitals apart, so both are in it (as the portal's
/// description says to)
fn glob(ext: &str) -> String {
    let ext = ext.trim_start_matches("*.").trim_start_matches('.');
    if ext == "*" || ext.is_empty() {
        return "*".into();
    }
    let both = |c: char| match (c.to_ascii_lowercase(), c.to_ascii_uppercase()) {
        (a, b) if a != b => format!("[{a}{b}]"),
        _ => c.to_string(),
    };
    format!("*.{}", ext.chars().map(both).collect::<String>())
}

/// shows it, on a thread of its own; `tell` gets what was picked (nothing, if the user
/// cancelled), or why it couldn't be shown
pub fn show(ask: Ask, tell: impl FnOnce(Result<Vec<String>, String>) + Send + 'static) -> Result<Open, String> {
    let close = Arc::new(AtomicBool::new(false));
    let open = Open(close.clone());
    std::thread::Builder::new()
        .name("dialog".into())
        .spawn(move || tell(run(ask, &close).map_err(|e| format!("couldn't show the desktop's file dialog (xdg-desktop-portal): {e}"))))
        .map_err(|e| e.to_string())?;
    Ok(open)
}

/// the path of what was picked (KDE's dialog ends a folder in a "/")
fn file(url: &str) -> Option<String> {
    let mut p = drops::file(url)?;
    while p.len() > 1 && p.ends_with('/') {
        p.pop();
    }
    Some(p)
}

fn run(ask: Ask, close: &AtomicBool) -> Result<Vec<String>, String> {
    let mut o = portal::Options::default();
    // (paths are given as bytes that end in a 0)
    let bytes = |p: &std::path::Path| p.as_os_str().as_bytes().iter().copied().chain([0]).collect::<Vec<u8>>();
    if let Some(at) = &ask.at {
        if at.is_dir() {
            o.set("current_folder", bytes(at));
        } else {
            if let Some(up) = at.parent() {
                o.set("current_folder", bytes(up));
            }
            if ask.save && at.is_file() {
                o.set("current_file", bytes(at));
            }
        }
    }
    if let Some(name) = &ask.name {
        o.set("current_name", name.clone());
    }
    if ask.folder {
        o.set("directory", true);
    }
    if ask.many {
        o.set("multiple", true);
    }
    let types: Vec<(String, Vec<(u32, String)>)> = ask
        .types
        .iter()
        .map(|(name, exts)| {
            let name = if name.is_empty() { exts.iter().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(" ") } else { name.clone() };
            (name, exts.iter().map(|e| (0, glob(e))).collect())
        })
        .collect();
    if !types.is_empty() && !ask.folder {
        o.set("filters", types);
    }
    let title = match (ask.title.as_str(), ask.save, ask.folder) {
        ("", true, _) => "Save",
        ("", _, true) => "Open folder",
        ("", ..) => "Open",
        (t, ..) => t,
    };
    let parent = portal::parent(ask.parent);
    let call = if ask.save { "SaveFile" } else { "OpenFile" };
    match portal::ask(o, close, |p, o| p.method_call("org.freedesktop.portal.FileChooser", call, (parent, title, o)))? {
        portal::End::Done(uris) => uris.iter().map(|u| file(u).ok_or_else(|| format!("\"{u}\" is no file on this computer"))).collect(),
        // (GTK's dialogs say "some other way" of Escape)
        _ => Ok(vec![]),
    }
}

// ---------------------------------------------------------------- a name for the window

/// lets other programs' dialogs belong to mps's window (xdg-foreign); the name for it comes
/// as `Msg::WindowHandle`
pub fn name_window(globals: &GlobalList, qh: &QueueHandle<App>, window: &WlSurface) {
    if let Ok(e) = globals.bind::<ZxdgExporterV2, _, _>(qh, 1..=1, Own) {
        e.export_toplevel(window, qh, Own);
    }
}

impl Dispatch2<ZxdgExporterV2, App> for Own {
    fn event(&self, _: &mut App, _: &ZxdgExporterV2, _: <ZxdgExporterV2 as Proxy>::Event, _: &Wayland, _: &QueueHandle<App>) {}
}
impl Dispatch2<ZxdgExportedV2, App> for Own {
    fn event(&self, app: &mut App, _: &ZxdgExportedV2, e: zxdg_exported_v2::Event, _: &Wayland, _: &QueueHandle<App>) {
        if let zxdg_exported_v2::Event::Handle { handle } = e {
            let _ = app.to_host.send(Msg::WindowHandle(handle));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn globs() {
        assert_eq!(super::glob("srt"), "*.[sS][rR][tT]");
        assert_eq!(super::glob(".mp4"), "*.[mM][pP]4");
        assert_eq!(super::glob("*"), "*");
        assert_eq!(super::glob("*.*"), "*");
    }
}
