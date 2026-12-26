//! Files, addresses and text dragged onto the window from other programs (wl_data_device).
//!
//! While something is dragged over the window, the plugin host says whether anything there
//! would take it (`Cmd::TakesDrop`); the source shows that at its pointer, and the compositor
//! only lets it be dropped then. What was dropped comes through a pipe from the other program,
//! which may be slow or stuck: a thread of its own reads it.
//!
//! It's always taken as a copy. A source may delete what was "moved" (wl_data_source's
//! dnd_finished), and nobody means that when they drop a video on a player.

use crate::{window::clipboard::TEXT, host::Msg, App};
use smithay_client_toolkit::data_device_manager::{
    data_device::DataDeviceHandler,
    data_offer::{DataOfferHandler, DragOffer},
};
use std::io::Read;
use wayland_client::{
    protocol::{wl_data_device::WlDataDevice, wl_data_device_manager::DndAction, wl_surface::WlSurface},
    Connection, QueueHandle,
};

const LIST: &str = "text/uri-list";
/// the most that's read of a drop (a list of some hundred thousand files)
const MOST: u64 = 16 << 20;

/// what was dropped
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dropped {
    pub paths: Vec<String>,
    /// addresses that aren't files on this computer
    pub urls: Vec<String>,
    pub text: Option<String>,
}

impl Dropped {
    /// a text/uri-list (RFC 2483: a line each, # for comments)
    fn list(text: &str) -> Dropped {
        let mut d = Dropped::default();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            match file(line) {
                Some(p) => d.paths.push(p),
                None => d.urls.push(line.to_string()),
            }
        }
        d
    }
}

/// the path of a file:// address on this computer
pub fn file(url: &str) -> Option<String> {
    if !url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("file://")) {
        return None;
    }
    let rest = &url[7..];
    let at = rest.find('/')?;
    let host = &rest[..at];
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") && std::fs::read_to_string("/proc/sys/kernel/hostname").map_or(true, |h| h.trim() != host) {
        return None;
    }
    let coded = &rest.as_bytes()[at..];
    let mut out = Vec::with_capacity(coded.len());
    let mut i = 0;
    while i < coded.len() {
        let hex = |b: Option<&u8>| b.and_then(|b| (*b as char).to_digit(16));
        match (coded[i], hex(coded.get(i + 1)), hex(coded.get(i + 2))) {
            (b'%', Some(a), Some(b)) => {
                out.push((a * 16 + b) as u8);
                i += 3;
            }
            (b, ..) => {
                out.push(b);
                i += 1;
            }
        }
    }
    // (a name that isn't text stays an address, which mpv opens just the same)
    Some(String::from_utf8(out).unwrap_or_else(|_| url.to_string()))
}

#[derive(Default)]
pub struct Drops {
    /// what's dragged over the window now is taken as this
    mime: Option<String>,
    /// something under the pointer would take it
    takes: bool,
}

impl App {
    fn drag_offer(&self) -> Option<DragOffer> {
        self.clipboard.device.as_ref()?.data().drag_offer()
    }

    fn drag_over(&self, x: f64, y: f64) {
        if let Some(m) = self.drops.mime.as_ref().filter(|_| !crate::input_blocked()) {
            let _ = self.to_host.send(Msg::DropOver { x, y, text: m != LIST });
        }
    }

    /// something in the window would take what's dragged over it, or nothing would
    pub fn takes_drop(&mut self, takes: bool) {
        self.drops.takes = takes;
        let (Some(o), Some(m)) = (self.drag_offer(), &self.drops.mime) else { return };
        let action = if takes { DndAction::Copy } else { DndAction::empty() };
        o.accept_mime_type(o.serial, takes.then(|| m.clone()));
        o.set_actions(action, action);
    }
}

impl DataDeviceHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, x: f64, y: f64, _: &WlSurface) {
        let best = |have: &[String]| std::iter::once(&LIST).chain(&TEXT).find(|t| have.iter().any(|h| h == *t)).map(|t| t.to_string());
        self.drops = Drops { mime: self.drag_offer().and_then(|o| o.with_mime_types(best)), takes: false };
        self.drag_over(x, y);
    }
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, x: f64, y: f64) {
        self.drag_over(x, y);
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        // (after a drop, the mime type is gone already)
        if self.drops.mime.take().is_some() {
            let _ = self.to_host.send(Msg::DropLeave);
        }
    }
    fn drop_performed(&mut self, conn: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        let (Some(offer), Some(mime)) = (self.drag_offer(), self.drops.mime.take()) else { return };
        let to = self.to_host.clone();
        let pipe = if self.drops.takes && !crate::input_blocked() { offer.receive(mime.clone()).ok() } else { None };
        let Some(pipe) = pipe else {
            offer.destroy();
            let _ = to.send(Msg::DropLeave);
            return;
        };
        let conn = conn.clone();
        std::thread::spawn(move || {
            let mut bytes = vec![];
            let read = pipe.take(MOST).read_to_end(&mut bytes);
            // (finish is an error if no action was agreed on)
            if read.is_ok() && !offer.selected_action.is_empty() {
                offer.finish();
            }
            offer.destroy();
            let _ = conn.flush();
            let _ = to.send(match read {
                Ok(_) => {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    Msg::Dropped(if mime == LIST { Dropped::list(&text) } else { Dropped { text: Some(text), ..Default::default() } })
                }
                Err(e) => {
                    eprintln!("[mps] reading what was dropped: {e}");
                    Msg::DropLeave
                }
            });
        });
    }
    // (asked for when something is pasted: see clipboard)
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
}

// (called with the offer locked: nothing here may ask for it)
impl DataOfferHandler for App {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_of_files() {
        let d = Dropped::list("# copied\r\nfile:///home/x/a%20b%25.mkv\r\nFILE://localhost/tmp/%E6%97%A5.srt\r\n\r\nhttps://x.example/a%20b\r\nfile://elsewhere/a\r\n");
        assert_eq!(d.paths, ["/home/x/a b%.mkv", "/tmp/日.srt"]);
        assert_eq!(d.urls, ["https://x.example/a%20b", "file://elsewhere/a"]);
        // broken codes stay as they are, and a name that isn't text stays an address
        assert_eq!(Dropped::list("file:///a%2").paths, ["/a%2"]);
        assert_eq!(Dropped::list("file:///a%é").paths, ["/a%é"]);
        assert_eq!(Dropped::list("file:///a%FF").paths, ["file:///a%FF"]);
    }
}
