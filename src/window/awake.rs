//! Keeping the screen on (no blanking, dimming or locking) while a plugin wants it:
//! idle-inhibit-unstable-v1. The compositor minds it only while the window can be seen.

use crate::{App, Own};
use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{globals::GlobalList, protocol::wl_surface::WlSurface, Connection, Proxy, QueueHandle};
use wayland_protocols::wp::idle_inhibit::zv1::client::{zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1};

pub struct Awake {
    manager: Option<ZwpIdleInhibitManagerV1>,
    inhibitor: Option<ZwpIdleInhibitorV1>,
}

impl Awake {
    pub fn new(globals: &GlobalList, qh: &QueueHandle<App>) -> Awake {
        Awake { manager: globals.bind(qh, 1..=1, Own).ok(), inhibitor: None }
    }

    pub fn set(&mut self, on: bool, window: &WlSurface, qh: &QueueHandle<App>) {
        match (on, &self.inhibitor, &self.manager) {
            (true, None, Some(m)) => self.inhibitor = Some(m.create_inhibitor(window, qh, Own)),
            (true, None, None) => eprintln!("[mps] this desktop has no way to keep the screen on (idle-inhibit)"),
            (false, Some(_), _) => self.inhibitor.take().unwrap().destroy(),
            _ => {}
        }
    }
}

impl Dispatch2<ZwpIdleInhibitManagerV1, App> for Own {
    fn event(&self, _: &mut App, _: &ZwpIdleInhibitManagerV1, _: <ZwpIdleInhibitManagerV1 as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}
impl Dispatch2<ZwpIdleInhibitorV1, App> for Own {
    fn event(&self, _: &mut App, _: &ZwpIdleInhibitorV1, _: <ZwpIdleInhibitorV1 as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}
