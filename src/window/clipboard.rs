//! Text to and from the clipboard, and the last selection (what a middle click pastes).
//!
//! mps copies and pastes for the user's own keys and clicks in an input, and for plugins that may. Both ways go
//! through a pipe to the other program, which may be slow or stuck: each has its own thread.

use crate::{host::Msg, ui, App};
use smithay_client_toolkit::data_device_manager::{
    data_device::DataDevice,
    data_source::{CopyPasteSource, DataSourceHandler},
    DataDeviceManagerState, ReadPipe, WritePipe,
};
use smithay_client_toolkit::primary_selection::{
    device::{PrimarySelectionDevice, PrimarySelectionDeviceHandler},
    selection::{PrimarySelectionSource, PrimarySelectionSourceHandler},
    PrimarySelectionManagerState,
};
use std::io::{Read, Write};
use std::sync::Arc;
use wayland_client::{
    globals::GlobalList,
    protocol::{wl_data_device_manager::DndAction, wl_data_source::WlDataSource, wl_seat::WlSeat},
    Connection, QueueHandle,
};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
};

/// what text is called, best first
pub const TEXT: [&str; 5] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "TEXT", "STRING"];
/// the most that's pasted into a line of text
const MOST: u64 = 1 << 20;

pub struct Clipboard {
    copies: Option<DataDeviceManagerState>,
    selections: Option<PrimarySelectionManagerState>,
    /// (what's dragged over the window comes through it too: see drops)
    pub device: Option<DataDevice>,
    selection_device: Option<PrimarySelectionDevice>,
    /// what mps put there, for as long as nothing replaces it
    copied: Option<(CopyPasteSource, Arc<String>)>,
    selected: Option<(PrimarySelectionSource, Arc<String>)>,
    /// the last key or button press: the compositor wants to know what a copy was made with
    pub serial: u32,
}

impl Clipboard {
    pub fn new(globals: &GlobalList, qh: &QueueHandle<App>) -> Clipboard {
        Clipboard {
            copies: DataDeviceManagerState::bind(globals, qh).ok(),
            selections: PrimarySelectionManagerState::bind(globals, qh).ok(),
            device: None,
            selection_device: None,
            copied: None,
            selected: None,
            serial: 0,
        }
    }

    pub fn seat(&mut self, qh: &QueueHandle<App>, seat: &WlSeat) {
        if self.device.is_none() {
            self.device = self.copies.as_ref().map(|c| c.get_data_device(qh, seat));
            self.selection_device = self.selections.as_ref().map(|c| c.get_selection_device(qh, seat));
        }
    }

    pub fn copy(&mut self, qh: &QueueHandle<App>, text: String, selection: bool) {
        let text = Arc::new(text);
        if selection {
            let (Some(m), Some(d)) = (&self.selections, &self.selection_device) else { return };
            let source = m.create_selection_source(qh, TEXT);
            source.set_selection(d, self.serial);
            self.selected = Some((source, text));
        } else {
            let (Some(m), Some(d)) = (&self.copies, &self.device) else { return };
            let source = m.create_copy_paste_source(qh, TEXT);
            source.set_selection(d, self.serial);
            self.copied = Some((source, text));
        }
    }

    /// asks for the text, if there is any; it arrives as a `Msg::Paste`
    pub fn paste(&self, to: std::sync::mpsc::Sender<Msg>, elem: ui::Id, selection: bool) {
        self.take(selection, move |text| {
            if let Some(text) = text {
                let _ = to.send(Msg::Paste { elem, text });
            }
        });
    }

    /// the same for a plugin, which hears of it in any case
    pub fn read(&self, to: std::sync::mpsc::Sender<Msg>, id: u64) {
        self.take(false, move |text| {
            let _ = to.send(Msg::Clipboard { id, text });
        });
    }

    fn take(&self, selection: bool, then: impl FnOnce(Option<String>) + Send + 'static) {
        let best = |have: &[String]| TEXT.iter().find(|t| have.iter().any(|h| h == *t)).map(|t| t.to_string());
        let pipe: Option<ReadPipe> = if selection {
            let offer = self.selection_device.as_ref().and_then(|d| d.data().selection_offer());
            offer.and_then(|o| o.with_mime_types(best).and_then(|t| o.receive(t).ok()))
        } else {
            let offer = self.device.as_ref().and_then(|d| d.data().selection_offer());
            offer.and_then(|o| o.with_mime_types(best).and_then(|t| o.receive(t).ok()))
        };
        let Some(pipe) = pipe else { return then(None) };
        std::thread::spawn(move || {
            let mut bytes = vec![];
            if let Err(e) = pipe.take(MOST).read_to_end(&mut bytes) {
                eprintln!("[mps] reading the clipboard: {e}");
            }
            then((!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned()));
        });
    }
}

/// another program takes what was copied
fn give(text: Option<Arc<String>>, mut pipe: WritePipe) {
    let Some(text) = text else { return };
    std::thread::spawn(move || {
        // (it may stop reading: its choice. Rust ignores SIGPIPE, so this is only an error)
        let _ = pipe.write_all(text.as_bytes());
    });
}

impl DataSourceHandler for App {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: Option<String>) {}
    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource, _: String, pipe: WritePipe) {
        give(self.clipboard.copied.as_ref().filter(|c| c.0.inner() == source).map(|c| c.1.clone()), pipe);
    }
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        self.clipboard.copied.take_if(|c| c.0.inner() == source);
    }
    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

impl PrimarySelectionSourceHandler for App {
    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &ZwpPrimarySelectionSourceV1, _: String, pipe: WritePipe) {
        give(self.clipboard.selected.as_ref().filter(|c| c.0.inner() == source).map(|c| c.1.clone()), pipe);
    }
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &ZwpPrimarySelectionSourceV1) {
        self.clipboard.selected.take_if(|c| c.0.inner() == source);
    }
}

// (offers are asked for when something is pasted)
impl PrimarySelectionDeviceHandler for App {
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &ZwpPrimarySelectionDeviceV1) {}
}
