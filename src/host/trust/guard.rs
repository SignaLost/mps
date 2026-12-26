//! What plugins may change in mpv without asking.
//!
//! Plugins get mpv through mps's own calls (player.seek, player.open, ...), which mps
//! checks, and through player.set for properties that can't do harm: those whose value is
//! a number, a switch, a choice from a fixed set, a colour or a time (mpv reports each
//! option's type), plus a few listed ones. Anything else (any other property, and every
//! raw mpv command through player.command) is unsafe and needs the "mpv" permission.

use crate::mpv::{Handle, PVal};

/// option types that can't hold a path, an address or a command
const SAFE_TYPES: &[&str] = &[
    "Flag",
    "Integer",
    "Integer64",
    "ByteSize",
    "Double",
    "Float",
    "Aspect",
    "Choice",
    "Flags",
    "Color",
    "Time",
    "Relative time or percent position",
];

/// options of a safe type that still reach outside playback (they control mpv's own
/// input, scripts or files), so they are unsafe anyway
const UNSAFE_OPTIONS: &[&str] = &[
    "save-position-on-quit",
    "write-filename-in-watch-later-config",
    "resume-playback",
    "input-default-bindings",
    "input-builtin-bindings",
    "input-terminal",
    "input-vo-keyboard",
    "terminal",
    "load-scripts",
    "load-auto-profiles",
    "load-stats-overlay",
    "load-console",
    "load-select",
    "load-commands",
    "load-context-menu",
    "load-positioning",
    "load-osd-console",
    "osc",
    "ytdl",
    "config",
    "idle",
    "force-window",
    "cache-on-disk",
    // (checked against mpv 0.42's options, Dec 22, 2026: these make mpv open, read, fetch or write something)
    "access-references",     // mps turns it off for what plugins open (trust/loads.rs), a plugin mustn't turn it back on
    "load-unsafe-playlists", // lifts mpv's own limits on what a playlist may lead to
    "prefetch-playlist",     // opens the next entry before its on_load hook (trust/loads.rs keeps it)
    "use-filedir-conf",      // reads mpv.conf and <file>.conf beside the file
    "save-watch-history",    // writes a file
    "tls-verify",            // the user's streams' certificates
    "cookies",               // sends the cookies of the user's cookies-file
    "clipboard-monitor",     // the clipboard (the "clipboard" permission)
    "clipboard-xwayland",
    "jack-autostart",        // starts jackd
];

/// text options that are safe to set (no paths, addresses or commands)
const SAFE_TEXT_OPTIONS: &[&str] = &[
    "title",
    "sub-font",
    "osd-font",
    "alang",
    "slang",
    "vlang",
    "hwdec",
    "audio-device", // (only a device mpv lists: `audio_device`)
    "sub-codepage",
    "directory-filter-types", // (names kinds of file: video, audio, image, archive, playlist)
];

/// properties that aren't options (so have no type to check) and are safe to set
const SAFE_PROPERTIES: &[&str] = &["chapter", "playlist-pos", "playlist-pos-1", "time-pos", "percent-pos", "playback-time", "edition"];

/// a title as it may be passed on: one line, and no longer than anyone reads (the window's goes
/// to the compositor, which closes the connection over a message of more than 4096 bytes)
pub fn title(s: &str) -> String {
    const MOST: usize = 1000;
    let mut out: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if out.len() > MOST {
        let end = (0..=MOST).rev().find(|i| out.is_char_boundary(*i)).unwrap_or(0);
        out.truncate(end);
        out.push('…');
    }
    out
}

#[derive(Debug, PartialEq)]
pub enum Access {
    /// free to set
    Free,
    /// what's to be opened: the same rules as player.open
    Open,
    /// needs the "mpv" permission
    Unsafe,
}

/// the property's own name, without mpv's prefixes for the same thing
pub fn property_name(name: &str) -> String {
    let mut n = name.trim().to_string();
    for p in ["options/", "file-local-options/"] {
        if let Some(rest) = n.strip_prefix(p) {
            n = rest.to_string();
        }
    }
    n
}

/// an audio device as mpv lists it (`audio-device-list`), or "auto". Any other name can pick an output of mpv's own
/// ("pcm" writes the sound into a file: audio/out/ao.c, `split_ao_device`)
pub fn audio_device(mpv: Handle, name: &str) -> bool {
    name == "auto"
        || matches!(mpv.get("audio-device-list"), Ok(PVal::List(l)) if l.iter().any(|d| matches!(d, PVal::Map(m) if m.iter().any(|(k, v)| k == "name" && matches!(v, PVal::Str(n) if n == name)))))
}

/// properties that read the clipboard (the "clipboard" permission, also to read or watch them)
pub fn clipboard(name: &str) -> bool {
    let n = property_name(name);
    n == "clipboard" || n.starts_with("clipboard/")
}

/// may a plugin set this property without the "mpv" permission?
pub fn property(mpv: Handle, name: &str) -> Access {
    let n = property_name(name);
    if clipboard(&n) {
        return Access::Unsafe;
    }
    if n == "stream-open-filename" {
        return Access::Open;
    }
    if n.starts_with("user-data/") {
        return Access::Free; // (data for plugins and scripts; mpv does nothing with it)
    }
    if SAFE_PROPERTIES.contains(&n.as_str()) || SAFE_TEXT_OPTIONS.contains(&n.as_str()) {
        return Access::Free;
    }
    if UNSAFE_OPTIONS.contains(&n.as_str()) {
        return Access::Unsafe;
    }
    match mpv.get(&format!("option-info/{n}/type")) {
        Ok(PVal::Str(t)) if SAFE_TYPES.contains(&t.as_str()) => Access::Free,
        _ => Access::Unsafe,
    }
}

/// an address that mpv (or FFmpeg) would open over the network: the host to show.
/// Local paths and file:// are not
pub fn network_target(s: &str) -> Option<String> {
    let lower = s.to_ascii_lowercase();
    let at = lower.find("://")?;
    let scheme = lower[..at].rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')).next().unwrap_or("");
    if scheme.is_empty() || scheme == "file" {
        // (anything further on can still be an address)
        return network_target(&s[at + 3..]);
    }
    let rest = &s[at + 3..];
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    Some(if host.is_empty() { format!("{scheme}://") } else { host.to_string() })
}

/// what player.open (and the like) may open without asking: local files only. mpv's
/// special sources (edl://, av://, lavf://, memory://, ...) can reach files and devices
/// of their own, so they count as unsafe
pub enum Target {
    Local,
    Network(String),
    Unsafe(String),
}

/// the scheme of an address as mpv tells one (misc/path_utils.c, `mp_is_url`): before the first "://", a letter, then
/// letters, digits, "+", "-" and "."; anything else is a path (nothing is trimmed: " /x" is a file in the current folder)
pub fn scheme(s: &str) -> Option<&str> {
    let at = s.find("://")?;
    let sc = &s[..at];
    let mut c = sc.chars();
    (c.next()?.is_ascii_alphabetic() && c.all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))).then_some(sc)
}

pub fn target(s: &str) -> Target {
    let lower = s.to_ascii_lowercase();
    if let Some(scheme) = self::scheme(&lower) {
        if scheme == "file" {
            return Target::Local;
        }
        if ["http", "https", "ftp", "ftps", "rtmp", "rtmps", "rtsp", "rtsps", "srt", "udp", "tcp", "mms", "hls"].contains(&scheme) {
            return Target::Network(network_target(s).unwrap_or_else(|| scheme.to_string()));
        }
        return Target::Unsafe(format!("{scheme}://"));
    }
    if s.is_empty() || s.contains('\0') {
        return Target::Unsafe("an empty name, or one with a zero byte".into());
    }
    // ("-" is stdin; "scheme:..." forms like av: and lavfi: are mpv's special sources too)
    // ("~~/" and "~~name/" are mpv's own folders: options/path.c)
    if lower == "-" || lower.starts_with("av:") || lower.starts_with("lavfi:") || lower.starts_with("fd:") || lower.starts_with("~~") {
        return Target::Unsafe(lower);
    }
    Target::Local
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn titles_fit() {
        assert_eq!(title("Näruto · 1x01"), "Näruto · 1x01");
        assert_eq!(title("a\0b\nc"), "a b c");
        for s in ["x".repeat(20_000), "語".repeat(7000), format!("x{}", "語".repeat(7000))] {
            let t = title(&s);
            assert!(t.len() <= 1003 && t.ends_with('…') && s.starts_with(t.trim_end_matches('…')));
        }
    }
    #[test]
    fn targets() {
        assert!(matches!(target("/home/x/a.mkv"), Target::Local));
        assert!(matches!(target("file:///home/x/a.mkv"), Target::Local));
        assert!(matches!(target("https://cdn.example/v.mp4"), Target::Network(h) if h == "cdn.example"));
        assert!(matches!(target("edl://%30%https://x.example/a"), Target::Unsafe(_)));
        assert!(matches!(target("av://v4l2:/dev/video0"), Target::Unsafe(_)));
        assert!(matches!(target("-"), Target::Unsafe(_)));
        // (as mpv tells addresses: a space first, or a scheme that isn't one, makes a path)
        assert!(matches!(target(" http://x.example/a"), Target::Local));
        assert!(matches!(target("1x://a"), Target::Local));
        assert!(matches!(target("HTTP://x.example/a"), Target::Network(_)));
        assert!(matches!(target("/a\0b"), Target::Unsafe(_)));
        assert!(clipboard("clipboard/text") && clipboard("options/clipboard") && !clipboard("clipboard-monitor"));
        assert_eq!(property_name("options/vf"), "vf");
    }
}
