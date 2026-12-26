//! Keys and the pointer from Wayland: the seat, the keyboard and the pointer, key names, input methods, and scripted
//! input for tests.

pub mod ime;
pub mod keyboard;
pub mod keys;
pub mod pointer;
pub mod scripted;

use crate::host::{self, Msg, PointerKind};
use crate::window::App;
use smithay_client_toolkit::seat::pointer::ThemeSpec;
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use std::sync::atomic::Ordering;
use wayland_client::protocol::wl_seat;
use wayland_client::{Connection, QueueHandle};

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            // (plain: the plugin host repeats held keys by the rate the compositor gives)
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
            self.clipboard.seat(qh, &seat);
            self.composing.seat(qh, &seat);
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            let cursor_surface = self.compositor.create_surface(qh);
            self.pointer = self.seat_state.get_pointer_with_theme::<_, ()>(qh, &seat, self.shm.wl_shm(), cursor_surface, ThemeSpec::default()).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
        if capability == Capability::Pointer {
            self.pointer = None;
            // (unplugged over the window: it doesn't get to leave)
            if std::mem::take(&mut self.pointer_inside) {
                self.shared.pointer_at(None);
                let _ = self.to_host.send(Msg::Pointer { kind: PointerKind::Leave, x: 0.0, y: 0.0, button: None, dx: 0.0, dy: 0.0, fine: false, mods: Default::default() });
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

/// a permission prompt is open: clicks and keys on the window are dropped
pub(in crate) fn input_blocked() -> bool {
    host::trust::permission::INPUT_BLOCKED.load(Ordering::SeqCst)
}
