//! The keyboard: keys, modifiers and repeats, handed to the host.

use crate::host::Msg;
use crate::window::input::input_blocked;
use crate::window::App;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers, RepeatInfo};
use smithay_client_toolkit::shell::WaylandSurface;
use std::time::Duration;
use wayland_client::protocol::{wl_keyboard, wl_surface};
use wayland_client::{Connection, QueueHandle};

impl KeyboardHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, s: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {
        // (an open menu of the menu bar gets the keys on the same connection)
        self.has_keys = s == self.window.wl_surface();
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, s: &wl_surface::WlSurface, _: u32) {
        if s != self.window.wl_surface() {
            return;
        }
        let _ = self.to_host.send(Msg::KeyboardLeave);
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, serial: u32, event: KeyEvent) {
        self.clipboard.serial = serial;
        if input_blocked() || !self.has_keys {
            return;
        }
        let name = crate::window::input::keys::name(event.keysym, &self.mods);
        let _ = self.to_host.send(Msg::Key { code: event.raw_code, name, text: event.utf8, down: true });
    }
    /// (compositors that know wl_keyboard 10 repeat held keys themselves, and give a rate of 0)
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if !input_blocked() && self.has_keys {
            let _ = self.to_host.send(Msg::KeyRepeat { code: event.raw_code });
        }
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if input_blocked() || !self.has_keys {
            return;
        }
        let name = crate::window::input::keys::name(event.keysym, &self.mods);
        let _ = self.to_host.send(Msg::Key { code: event.raw_code, name, text: None, down: false });
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: RawModifiers, _: u32) {
        self.mods = modifiers;
    }
    fn update_repeat_info(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, info: RepeatInfo) {
        let msg = match info {
            RepeatInfo::Repeat { rate, delay } => {
                Msg::RepeatInfo { delay: Duration::from_millis(delay as u64), interval: Some(Duration::from_secs_f64(1.0 / rate.get() as f64)) }
            }
            RepeatInfo::Disable => Msg::RepeatInfo { delay: Duration::from_millis(600), interval: None },
        };
        let _ = self.to_host.send(msg);
    }
}
