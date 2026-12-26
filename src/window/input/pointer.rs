//! The pointer: moves, presses and the wheel, handed to the host.

use crate::host::{Msg, PointerKind};
use crate::window::input::input_blocked;
use crate::window::input::scripted::test_input_on;
use crate::window::App;
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::shell::WaylandSurface;
use std::sync::atomic::Ordering;
use wayland_client::protocol::wl_pointer;
use wayland_client::{Connection, QueueHandle};

impl PointerHandler for App {
    fn pointer_frame(&mut self, conn: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            // (both layers cover the window from its top left corner: one set of coordinates)
            if &event.surface != self.window.wl_surface() {
                continue;
            }
            let (x, y) = event.position;
            let mods = self.mods;
            let send_wheel = |kind, button, dx, dy, fine| {
                // (while a permission prompt is open, only entering and leaving get through)
                if input_blocked() && !matches!(kind, PointerKind::Enter | PointerKind::Leave) || test_input_on() {
                    return;
                }
                let _ = self.to_host.send(Msg::Pointer { kind, x, y, button, dx, dy, fine, mods });
            };
            let send = |kind, button, dx, dy| send_wheel(kind, button, dx, dy, false);
            match event.kind {
                PointerEventKind::Enter { .. } => {
                    // (where it entered: the interface layer's shaders read this before any motion)
                    self.shared.pointer_at(Some((x, y)));
                    // (moving between the two layers is not leaving the window)
                    if !self.pointer_inside {
                        self.pointer_inside = true;
                        send(PointerKind::Enter, None, 0.0, 0.0);
                    }
                    // (a client has to set the cursor on entering a surface, or it's undefined)
                    self.apply_cursor(conn);
                }
                PointerEventKind::Leave { .. } => {
                    // (a leave from one layer is followed by an enter on the other in the
                    // same frame when the pointer only crossed between them)
                    let entering = events.iter().any(|e| matches!(e.kind, PointerEventKind::Enter { .. }));
                    if !entering {
                        self.pointer_inside = false;
                        self.shared.pointer_at(None);
                        send(PointerKind::Leave, None, 0.0, 0.0);
                    }
                }
                PointerEventKind::Motion { .. } => {
                    self.shared.pointer_at(Some((x, y)));
                    send(PointerKind::Move, None, 0.0, 0.0);
                }
                PointerEventKind::Press { button, serial, .. } => {
                    self.clipboard.serial = serial;
                    // (a click beside an open menu closes it, and is for nothing else)
                    if self.window_bar.bar.open.load(Ordering::SeqCst) {
                        self.window_bar.dismiss();
                        self.swallowed = Some(button);
                        continue;
                    }
                    send(PointerKind::Press, Some(crate::window::input::keys::button(button)), 0.0, 0.0);
                }
                PointerEventKind::Release { button, .. } if self.swallowed == Some(button) => self.swallowed = None,
                PointerEventKind::Release { button, .. } => send(PointerKind::Release, Some(crate::window::input::keys::button(button)), 0.0, 0.0),
                PointerEventKind::Axis { horizontal, vertical, .. } => {
                    // wheel clicks where the compositor counts them (120 per click), else
                    // its distance, 10 to a click (as mpv's own Wayland code does)
                    let amount = |a: &smithay_client_toolkit::seat::pointer::AxisScroll| {
                        if a.value120 != 0 {
                            a.value120 as f64 / 120.0
                        } else if a.discrete != 0 {
                            a.discrete as f64
                        } else {
                            a.absolute / 10.0
                        }
                    };
                    let (dx, dy) = (amount(&horizontal), amount(&vertical));
                    if dx != 0.0 || dy != 0.0 {
                        let clicks = |a: &smithay_client_toolkit::seat::pointer::AxisScroll| a.value120 != 0 || a.discrete != 0;
                        send_wheel(PointerKind::Scroll, None, dx, dy, !clicks(&horizontal) && !clicks(&vertical));
                    }
                }
            }
        }
    }
}
