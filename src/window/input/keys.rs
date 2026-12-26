//! Key and button names as plugins see them.
//!
//! A key is named by the character it types ("a", "A", "?", "é"), so Shift is part of
//! the character and not written separately; keys that type nothing have names
//! ("Space", "Enter", "Left", "F5", "MediaPlayPause"). Ctrl, Alt and Super are written
//! in front, in that order: "Ctrl+Right", "Ctrl+Alt+a". Shift is written only for keys
//! without a character: "Shift+Left", "Shift+Space".
//!
//! A mouse's middle, back and forward buttons are keys too (`MOUSE`): "MouseMiddle", "Ctrl+MouseBack".

use smithay_client_toolkit::seat::keyboard::{Keysym, Modifiers};

fn special(k: Keysym) -> Option<&'static str> {
    Some(match k {
        Keysym::space => "Space",
        Keysym::Return => "Enter",
        Keysym::Escape => "Escape",
        Keysym::BackSpace => "Backspace",
        Keysym::Tab | Keysym::ISO_Left_Tab => "Tab",
        Keysym::Delete => "Delete",
        Keysym::Insert => "Insert",
        Keysym::Home => "Home",
        Keysym::End => "End",
        Keysym::Page_Up => "PageUp",
        Keysym::Page_Down => "PageDown",
        Keysym::Left => "Left",
        Keysym::Right => "Right",
        Keysym::Up => "Up",
        Keysym::Down => "Down",
        Keysym::Print => "Print",
        Keysym::Pause => "Pause",
        Keysym::Menu => "Menu",
        Keysym::F1 => "F1",
        Keysym::F2 => "F2",
        Keysym::F3 => "F3",
        Keysym::F4 => "F4",
        Keysym::F5 => "F5",
        Keysym::F6 => "F6",
        Keysym::F7 => "F7",
        Keysym::F8 => "F8",
        Keysym::F9 => "F9",
        Keysym::F10 => "F10",
        Keysym::F11 => "F11",
        Keysym::F12 => "F12",
        Keysym::KP_Enter => "KPEnter",
        Keysym::KP_0 | Keysym::KP_Insert => "KP0",
        Keysym::KP_1 | Keysym::KP_End => "KP1",
        Keysym::KP_2 | Keysym::KP_Down => "KP2",
        Keysym::KP_3 | Keysym::KP_Page_Down => "KP3",
        Keysym::KP_4 | Keysym::KP_Left => "KP4",
        Keysym::KP_5 | Keysym::KP_Begin => "KP5",
        Keysym::KP_6 | Keysym::KP_Right => "KP6",
        Keysym::KP_7 | Keysym::KP_Home => "KP7",
        Keysym::KP_8 | Keysym::KP_Up => "KP8",
        Keysym::KP_9 | Keysym::KP_Page_Up => "KP9",
        Keysym::KP_Decimal | Keysym::KP_Separator | Keysym::KP_Delete => "KPDecimal",
        Keysym::KP_Add => "KPAdd",
        Keysym::KP_Subtract => "KPSubtract",
        Keysym::KP_Multiply => "KPMultiply",
        Keysym::KP_Divide => "KPDivide",
        Keysym::XF86_AudioPlay => "MediaPlayPause",
        Keysym::XF86_AudioPause => "MediaPause",
        Keysym::XF86_AudioStop => "MediaStop",
        Keysym::XF86_AudioPrev => "MediaPrev",
        Keysym::XF86_AudioNext => "MediaNext",
        Keysym::XF86_AudioRewind => "MediaRewind",
        Keysym::XF86_AudioForward => "MediaForward",
        Keysym::XF86_AudioMute => "VolumeMute",
        Keysym::XF86_AudioLowerVolume => "VolumeDown",
        Keysym::XF86_AudioRaiseVolume => "VolumeUp",
        Keysym::XF86_AudioRecord => "MediaRecord",
        Keysym::XF86_AudioRandomPlay => "MediaShuffle",
        Keysym::XF86_AudioRepeat => "MediaRepeat",
        Keysym::XF86_AudioMicMute => "MicMute",
        Keysym::XF86_Back => "Back",
        Keysym::XF86_Forward => "Forward",
        Keysym::XF86_Reload => "Reload",
        Keysym::XF86_Search => "Search",
        Keysym::XF86_HomePage => "HomePage",
        Keysym::XF86_Favorites => "Favorites",
        Keysym::XF86_Mail => "Mail",
        Keysym::XF86_Calculator => "Calculator",
        Keysym::XF86_Explorer => "Files",
        Keysym::XF86_MonBrightnessUp => "BrightnessUp",
        Keysym::XF86_MonBrightnessDown => "BrightnessDown",
        Keysym::XF86_Sleep => "Sleep",
        Keysym::XF86_PowerOff => "Power",
        Keysym::XF86_Eject => "Eject",
        Keysym::F13 => "F13",
        Keysym::F14 => "F14",
        Keysym::F15 => "F15",
        Keysym::F16 => "F16",
        Keysym::F17 => "F17",
        Keysym::F18 => "F18",
        Keysym::F19 => "F19",
        Keysym::F20 => "F20",
        Keysym::F21 => "F21",
        Keysym::F22 => "F22",
        Keysym::F23 => "F23",
        Keysym::F24 => "F24",
        Keysym::Caps_Lock => "CapsLock",
        Keysym::Num_Lock => "NumLock",
        Keysym::Scroll_Lock => "ScrollLock",
        Keysym::KP_Equal => "KPEqual",
        _ => return None,
    })
}

/// a modifier key on its own (named without modifier prefixes)
fn modifier(k: Keysym) -> Option<&'static str> {
    Some(match k {
        Keysym::Shift_L | Keysym::Shift_R => "Shift",
        Keysym::Control_L | Keysym::Control_R => "Ctrl",
        Keysym::Alt_L | Keysym::Alt_R | Keysym::Meta_L | Keysym::Meta_R => "Alt",
        Keysym::Super_L | Keysym::Super_R | Keysym::Hyper_L | Keysym::Hyper_R => "Super",
        Keysym::ISO_Level3_Shift => "AltGr",
        _ => return None,
    })
}

/// whether a key that types nothing is called that
pub fn known(name: &str) -> bool {
    // (where X has them: the editing, function and number pad keys, the media keys, and Space)
    let all = (0xfe00..=0xffff).chain(0x1008_fe00..=0x1008_ffff).chain([0x20]);
    name.strip_prefix("Keysym:0x").is_some_and(|n| u32::from_str_radix(n, 16).is_ok())
        || MOUSE.iter().any(|b| b.1 == name)
        || all.into_iter().any(|k| {
            let k = Keysym::new(k);
            special(k) == Some(name) || modifier(k) == Some(name)
        })
}

/// the full name of a key press, or None for keys with no name (bare modifiers)
/// every key has a name: known keys by name, characters as themselves, modifiers on their
/// own as "Shift", "Ctrl", "Alt", "Super", "AltGr", and anything else as "Keysym:0x..."
/// (its X keysym number, which doesn't change)
pub fn name(k: Keysym, m: &Modifiers) -> Option<String> {
    if let Some(n) = modifier(k) {
        return Some(n.to_string());
    }
    let (key, has_char) = match special(k) {
        Some(s) => (s.to_string(), false),
        None => match k.key_char() {
            Some(c) if c > ' ' && c != '\u{7f}' => (c.to_string(), true),
            _ if k.raw() == 0 => return None,
            _ => (format!("Keysym:0x{:x}", k.raw()), false),
        },
    };
    Some(with(m, m.shift && !has_char, &key))
}

/// a key's name with the modifiers in front
fn with(m: &Modifiers, shift: bool, key: &str) -> String {
    let mut s = String::new();
    for (on, name) in [(m.ctrl, "Ctrl+"), (m.alt, "Alt+"), (m.logo, "Super+"), (shift, "Shift+")] {
        if on {
            s.push_str(name);
        }
    }
    s + key
}

/// The mouse buttons that can be bound as keys: the button, the key, and its Linux code, which no key of a
/// keyboard has. Not the left and right ones: they have jobs of their own
const MOUSE: [(&str, &str, u32); 3] = [("middle", "MouseMiddle", 0x112), ("back", "MouseBack", 0x113), ("forward", "MouseForward", 0x114)];

/// a mouse button as a key: its code and its full name; None for one that isn't any
pub fn of_mouse(button: &str, m: &Modifiers) -> Option<(u32, String)> {
    MOUSE.iter().find(|b| b.0 == button).map(|b| (b.2, with(m, m.shift, b.1)))
}

/// whether a key's code is a mouse button's
pub fn is_mouse(code: u32) -> bool {
    MOUSE.iter().any(|b| b.2 == code)
}

/// what plugins call a mouse's buttons ("other": any more it has)
pub const BUTTONS: [&str; 6] = ["left", "right", "middle", "back", "forward", "other"];

/// Linux input button codes
pub fn button(code: u32) -> &'static str {
    match code {
        0x110 => "left",
        0x111 => "right",
        0x112 => "middle",
        0x113 => "back",
        0x114 => "forward",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_buttons_as_keys() {
        let plain = Modifiers::default();
        assert_eq!(of_mouse("middle", &plain), Some((0x112, "MouseMiddle".into())));
        assert_eq!(of_mouse("back", &Modifiers { ctrl: true, shift: true, ..plain }), Some((0x113, "Ctrl+Shift+MouseBack".into())));
        assert_eq!(of_mouse("forward", &Modifiers { alt: true, logo: true, ..plain }), Some((0x114, "Alt+Super+MouseForward".into())));
        for b in ["left", "right", "other"] {
            assert_eq!(of_mouse(b, &plain), None, "{b}");
        }
        for b in MOUSE {
            assert_eq!(button(b.2), b.0);
            assert!(known(b.1) && is_mouse(b.2));
        }
        assert!(!known("MouseLeft") && !known("MouseRight") && !is_mouse(0x110) && !is_mouse(0x111) && !is_mouse(30));
    }

    #[test]
    fn modifiers_in_front() {
        let m = Modifiers { ctrl: true, shift: true, ..Default::default() };
        assert_eq!(name(Keysym::Left, &m).as_deref(), Some("Ctrl+Shift+Left"));
        assert_eq!(name(Keysym::A, &m).as_deref(), Some("Ctrl+A"));
        assert_eq!(name(Keysym::Shift_L, &m).as_deref(), Some("Shift"));
    }
}
