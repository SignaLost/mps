//! Scripted input for tests (MPS_TEST_INPUT, see README.md).

use crate::host::{Msg, PointerKind};
use crate::window::input::keys::BUTTONS;
use smithay_client_toolkit::seat::keyboard::Modifiers;
use std::sync::mpsc::Sender;
use std::time::Duration;

/// MPS_TEST_INPUT: scripted input is played instead of the real pointer's
pub(in crate) fn test_input_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("MPS_TEST_INPUT").is_some())
}

/// the button a press names, and the modifiers in front of it: "Ctrl+middle"; the left one if none is
fn button_of(given: Option<&&str>) -> Option<(&'static str, Modifiers)> {
    let mut mods = Modifiers::default();
    let mut name = given.map_or("left", |g| *g);
    while let Some((m, rest)) = name.split_once('+') {
        match m {
            "Ctrl" => mods.ctrl = true,
            "Alt" => mods.alt = true,
            "Super" => mods.logo = true,
            "Shift" => mods.shift = true,
            _ => return None,
        }
        name = rest;
    }
    BUTTONS.iter().find(|b| **b == name).map(|b| (*b, mods))
}

/// plays MPS_TEST_INPUT: steps separated by commas, each the seconds since the window
/// opened and what happens then: "1 move 200 300, 1.2 wheel 2, 1.5 touch -0.4, 1.6 wheel 0 1,
/// 1.7 shiftwheel 1, 2 press, 2.5 release, 3 key Space, 3.5 type some text, 4 leave" (wheel: down, then right). A press or
/// release can name another button than the left, with modifiers: "2 press Ctrl+middle"
pub(in crate) fn test_input(script: &str, shared: &crate::Shared, to_host: Sender<Msg>) {
    let start = std::time::Instant::now();
    let (mut x, mut y) = (0.0, 0.0);
    for step in script.split(',') {
        let w: Vec<&str> = step.split_whitespace().collect();
        let [at, what, rest @ ..] = &w[..] else { continue };
        let Ok(at) = at.parse::<f64>() else {
            eprintln!("[mps] MPS_TEST_INPUT: \"{step}\" doesn't start with a time");
            return;
        };
        std::thread::sleep(Duration::from_secs_f64(at).saturating_sub(start.elapsed()));
        let n = |i: usize| rest.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        let mut pointer = |kind, button, dx, dy, fine, mods| {
            if kind == PointerKind::Move {
                (x, y) = (dx, dy);
            }
            if matches!(kind, PointerKind::Move | PointerKind::Leave) {
                shared.pointer_at((kind == PointerKind::Move).then_some((x, y)));
            }
            let (dx, dy) = if kind == PointerKind::Scroll { (dx, dy) } else { (0.0, 0.0) };
            let _ = to_host.send(Msg::Pointer { kind, x, y, button, dx, dy, fine, mods });
        };
        let plain = Modifiers::default();
        let Some((button, held)) = button_of(rest.first().filter(|_| matches!(*what, "press" | "release"))) else {
            eprintln!("[mps] MPS_TEST_INPUT: \"{step}\" names no mouse button ({})", BUTTONS.join(", "));
            return;
        };
        match *what {
            "move" => pointer(PointerKind::Move, None, n(0), n(1), false, plain),
            "press" => pointer(PointerKind::Press, Some(button), 0.0, 0.0, false, held),
            "release" => pointer(PointerKind::Release, Some(button), 0.0, 0.0, false, held),
            "leave" => pointer(PointerKind::Leave, None, 0.0, 0.0, false, plain),
            "wheel" | "touch" | "shiftwheel" => pointer(PointerKind::Scroll, None, n(1), n(0), *what == "touch", Modifiers { shift: *what == "shiftwheel", ..plain }),
            "key" => {
                let name = rest.first().map(|k| k.to_string());
                // (a single character types itself)
                let text = name.clone().filter(|k| k.chars().count() == 1);
                let _ = to_host.send(Msg::Key { code: 0, name: name.clone(), text, down: true });
                let _ = to_host.send(Msg::Key { code: 0, name, text: None, down: false });
            }
            "type" => {
                for c in rest.join(" ").chars() {
                    let name = Some(if c == ' ' { "Space".to_string() } else { c.to_string() });
                    let _ = to_host.send(Msg::Key { code: 0, name: name.clone(), text: Some(c.into()), down: true });
                    let _ = to_host.send(Msg::Key { code: 0, name, text: None, down: false });
                }
            }
            other => eprintln!("[mps] MPS_TEST_INPUT: \"{other}\" isn't move, press, release, leave, wheel, touch, shiftwheel, key or type"),
        }
    }
}
