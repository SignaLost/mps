//! What plays, for the desktop's media controls (the media keys, a panel's or the lock screen's controls, a phone's):
//! MPRIS (specifications.freedesktop.org/mpris-spec), answered on a thread of its own. What's shown is the plugins'
//! (host/api/now_playing.rs), and a press goes back to them.
//!
//! The name on the bus is only taken while something plays: Plasma lists whoever has one, also with nothing on
//! (plasma-workspace, libkmpris/mpris2sourcemodel.cpp).

use super::bus::{self, said, Wake, Woken};
use crate::host::{trust::permission::INPUT_BLOCKED, Msg};
use dbus::arg::{PropMap, RefArg, Variant};
use dbus::channel::Channel;
use dbus::{Message, MessageType, Path};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

const PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const NAME: &str = "org.mpris.MediaPlayer2.mps";

/// what's shown; what isn't known is left out
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Shown {
    /// playing or paused; None: nothing is on
    pub playing: Option<bool>,
    /// goes up with every file
    pub track: u64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// the address of a file
    pub picture: Option<String>,
    /// seconds
    pub length: Option<f64>,
    /// seconds, and when that was
    pub position: Option<(f64, Instant)>,
    pub speed: Option<f64>,
    /// 100 is full, as mpv's
    pub volume: Option<f64>,
    pub can_next: bool,
    pub can_previous: bool,
    pub can_seek: bool,
}

/// what the user pressed there
#[derive(Clone, PartialEq, Debug)]
pub enum Press {
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    /// to this second
    Seek(f64),
    Volume(f64),
    Speed(f64),
}

/// a file's address ("file:///a%20b.png")
pub fn address(path: &std::path::Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::from("file://");
    for b in path.as_os_str().as_bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => out.push(*b as char),
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// starts the thread; what's sent to it is shown from then on
pub fn start(to_host: Sender<Msg>) -> Wake<Shown> {
    let (wake, woken) = bus::wake();
    let run = move || {
        if let Err(e) = serve(&to_host, woken) {
            println!("[mps] no media controls from the desktop: {e}");
        }
    };
    if let Err(e) = std::thread::Builder::new().name("now-playing".into()).spawn(run) {
        eprintln!("[mps] no media controls from the desktop: {e}");
    }
    wake
}

fn serve(to_host: &Sender<Msg>, news: Woken<Shown>) -> Result<(), String> {
    let bus = bus::open()?;
    let mut p = Player { to_host, now: Shown::default(), told: None };
    let mut name = None;
    loop {
        while let Some(m) = bus.pop_message() {
            if let Some(answer) = p.handle(&m).filter(|_| !m.get_no_reply()) {
                let _ = bus.send(answer);
            }
        }
        if let Some(new) = news.wait(&bus, -1).pop() {
            let on = new.playing.is_some();
            for signal in p.show(new) {
                // (nobody listens before it has a name)
                if name.is_some() {
                    let _ = bus.send(signal);
                }
            }
            if on && name.is_none() {
                name = Some(take_name(&bus)?);
            } else if let Some(n) = name.take_if(|_| !on) {
                let _ = bus.send(to_bus("ReleaseName").append1(n));
            }
        }
        bus::pump(&bus)?;
    }
}

fn to_bus(method: &str) -> Message {
    Message::new_method_call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", method).unwrap()
}

/// the first mps has the plain name, others one with their number, as the specification has it
fn take_name(bus: &Channel) -> Result<String, String> {
    const DO_NOT_QUEUE: u32 = 4;
    for name in [NAME.to_string(), format!("{NAME}.instance{}", std::process::id())] {
        let r = bus.send_with_reply_and_block(to_bus("RequestName").append2(&name, DO_NOT_QUEUE), Duration::from_secs(5)).map_err(said)?;
        // (1: it's ours now, 4: it was already)
        if matches!(r.read1::<u32>(), Ok(1 | 4)) {
            return Ok(name);
        }
    }
    Err("the bus gave it no name".into())
}

/// a property's value, which can be compared
#[derive(Clone, PartialEq, Debug)]
enum Val {
    Bool(bool),
    Num(f64),
    Text(String),
    Texts(Vec<String>),
    Time(i64),
    Object(String),
    Map(Vec<(&'static str, Val)>),
}

impl Val {
    fn variant(self) -> Variant<Box<dyn RefArg>> {
        Variant(match self {
            Val::Bool(b) => Box::new(b),
            Val::Num(n) => Box::new(n),
            Val::Text(s) => Box::new(s),
            Val::Texts(l) => Box::new(l),
            Val::Time(t) => Box::new(t),
            Val::Object(p) => Box::new(Path::from(p)),
            Val::Map(m) => Box::new(map(m)),
        })
    }
}
fn map(m: Vec<(&'static str, Val)>) -> PropMap {
    m.into_iter().map(|(k, v)| (k.to_string(), v.variant())).collect::<HashMap<_, _>>()
}

/// (microseconds)
fn time(seconds: f64) -> Val {
    Val::Time(micros(seconds))
}
fn micros(seconds: f64) -> i64 {
    (seconds * 1e6) as i64
}

fn about() -> Vec<(&'static str, Val)> {
    vec![
        ("Identity", Val::Text("mps".into())),
        ("DesktopEntry", Val::Text("mps".into())),
        ("CanQuit", Val::Bool(false)),
        ("CanRaise", Val::Bool(false)),
        ("HasTrackList", Val::Bool(false)),
        // (other programs can't open anything through this)
        ("SupportedUriSchemes", Val::Texts(vec![])),
        ("SupportedMimeTypes", Val::Texts(vec![])),
    ]
}

impl Shown {
    fn track(&self) -> String {
        format!("/mps/track/{}", self.track)
    }

    /// where it is at `now`, in seconds: it goes on by itself while it plays
    fn at(&self, now: Instant) -> f64 {
        let Some((t, when)) = self.position else { return 0.0 };
        let gone = if self.playing == Some(true) { now.saturating_duration_since(when).as_secs_f64() * self.speed.unwrap_or(1.0) } else { 0.0 };
        (t + gone).clamp(0.0, self.length.unwrap_or(f64::MAX).max(0.0))
    }

    /// the player's properties but for the position, whose changes aren't told with the others
    fn properties(&self) -> Vec<(&'static str, Val)> {
        let on = self.playing.is_some();
        let mut m = vec![];
        if on {
            m.push(("mpris:trackid", Val::Object(self.track())));
            m.extend(self.length.map(|l| ("mpris:length", time(l))));
            let texts = [("xesam:title", &self.title), ("xesam:album", &self.album), ("mpris:artUrl", &self.picture)];
            m.extend(texts.into_iter().filter_map(|(k, v)| Some((k, Val::Text(v.clone()?)))));
            m.extend(self.artist.clone().map(|a| ("xesam:artist", Val::Texts(vec![a]))));
        }
        vec![
            ("PlaybackStatus", Val::Text(match self.playing { Some(true) => "Playing", Some(false) => "Paused", None => "Stopped" }.into())),
            ("Metadata", Val::Map(m)),
            ("Rate", Val::Num(self.speed.unwrap_or(1.0))),
            // (mpv's range)
            ("MinimumRate", Val::Num(0.01)),
            ("MaximumRate", Val::Num(100.0)),
            ("Volume", Val::Num(self.volume.unwrap_or(100.0) / 100.0)),
            ("CanGoNext", Val::Bool(on && self.can_next)),
            ("CanGoPrevious", Val::Bool(on && self.can_previous)),
            ("CanPlay", Val::Bool(on)),
            ("CanPause", Val::Bool(on)),
            ("CanSeek", Val::Bool(on && self.can_seek)),
            ("CanControl", Val::Bool(true)),
        ]
    }
}

struct Player<'a> {
    to_host: &'a Sender<Msg>,
    now: Shown,
    /// the place as it was told last, before it went on
    told: Option<(f64, Instant)>,
}

impl Player<'_> {
    /// Takes in what's new. Gives the signals for it: the properties that are different, and a jump, which is a place
    /// other than where a reader thinks it is by now
    fn show(&mut self, mut new: Shown) -> Vec<Message> {
        let now = Instant::now();
        let thought = self.now.at(now);
        if std::mem::replace(&mut self.told, new.position) == new.position && new.position.is_some() {
            // (paused, or another speed: it goes on from where it got to)
            new.position = Some((thought, now));
        }
        let same = new.track == self.now.track && self.now.playing.is_some();
        let jumped = new.playing.is_some() && (new.at(now) - if same { thought } else { 0.0 }).abs() > 0.25;
        let before = self.now.properties();
        let changed: Vec<_> = new.properties().into_iter().zip(before).filter(|(a, b)| a != b).map(|(a, _)| a).collect();
        self.now = new;
        let mut out = vec![];
        if !changed.is_empty() {
            out.push(Message::new_signal(PATH, PROPERTIES, "PropertiesChanged").unwrap().append3(PLAYER, map(changed), Vec::<String>::new()));
        }
        if jumped {
            out.push(Message::new_signal(PATH, PLAYER, "Seeked").unwrap().append1(micros(self.now.at(now))));
        }
        out
    }

    fn press(&self, p: Press) {
        // (a permission prompt is open: nothing gets to the plugins)
        if self.now.playing.is_some() && !INPUT_BLOCKED.load(Ordering::SeqCst) {
            let _ = self.to_host.send(Msg::MediaPress(p));
        }
    }

    /// to this second, or on to the next file past the end
    fn seek(&self, to: f64) {
        if !self.now.can_seek {
            return;
        }
        match self.now.length {
            Some(l) if to > l => {
                if self.now.can_next {
                    self.press(Press::Next);
                }
            }
            _ => self.press(Press::Seek(to.max(0.0))),
        }
    }

    fn set(&self, name: &str, v: f64) -> bool {
        match name {
            "Volume" if v.is_finite() => self.press(Press::Volume((v * 100.0).max(0.0))),
            // (0 counts as pausing)
            "Rate" if v == 0.0 => self.press(Press::Pause),
            "Rate" if (0.01..=100.0).contains(&v) => self.press(Press::Speed(v)),
            _ => return false,
        }
        true
    }

    fn handle(&self, m: &Message) -> Option<Message> {
        if m.msg_type() != MessageType::MethodCall {
            return None;
        }
        let refuse = |name: &str, why: &str| m.error(&format!("org.freedesktop.DBus.Error.{name}").into(), &std::ffi::CString::new(why).unwrap_or_default());
        let bad = || refuse("InvalidArgs", "those aren't its arguments");
        let (interface, member) = (m.interface(), m.member());
        let member = member.as_deref().unwrap_or_default();
        let of = |interface: &str| match interface {
            ROOT => Some(about()),
            PLAYER => {
                let mut all = self.now.properties();
                all.push(("Position", time(self.now.at(Instant::now()))));
                Some(all)
            }
            _ => None,
        };
        let done = |p: Option<Press>| {
            if let Some(p) = p {
                self.press(p);
            }
            m.method_return()
        };
        let playing = self.now.playing == Some(true);
        Some(match (interface.as_deref().unwrap_or(PLAYER), member) {
            _ if m.path() != Some(Path::from(PATH)) => refuse("UnknownObject", "the player is at /org/mpris/MediaPlayer2"),
            (PLAYER, "PlayPause") => done(Some(if playing { Press::Pause } else { Press::Play })),
            (PLAYER, "Play") => done((!playing).then_some(Press::Play)),
            (PLAYER, "Pause") => done(playing.then_some(Press::Pause)),
            (PLAYER, "Stop") => done(Some(Press::Stop)),
            (PLAYER, "Next") => done(self.now.can_next.then_some(Press::Next)),
            (PLAYER, "Previous") => done(self.now.can_previous.then_some(Press::Previous)),
            (PLAYER, "Seek") => match m.read1::<i64>() {
                Ok(by) => {
                    self.seek(self.now.at(Instant::now()) + by as f64 / 1e6);
                    m.method_return()
                }
                Err(_) => bad(),
            },
            (PLAYER, "SetPosition") => match m.read2::<Path, i64>() {
                Ok((track, to)) => {
                    // (one that's meant for the file before, or outside this one, does nothing)
                    let to = to as f64 / 1e6;
                    if *track == *self.now.track() && to >= 0.0 && self.now.length.is_none_or(|l| to <= l) {
                        self.seek(to);
                    }
                    m.method_return()
                }
                Err(_) => bad(),
            },
            (PROPERTIES, "GetAll") => match m.read1::<&str>().map(of) {
                Ok(Some(all)) => m.method_return().append1(map(all)),
                Ok(None) => refuse("UnknownInterface", "it has no such interface"),
                Err(_) => bad(),
            },
            (PROPERTIES, "Get") => match m.read2::<&str, &str>() {
                Ok((i, k)) => match of(i).and_then(|all| all.into_iter().find(|p| p.0 == k)) {
                    Some((_, v)) => m.method_return().append1(v.variant()),
                    None => refuse("UnknownProperty", "it has no such property"),
                },
                Err(_) => bad(),
            },
            (PROPERTIES, "Set") => match m.read3::<&str, &str, Variant<f64>>() {
                Ok((PLAYER, k, v)) if self.set(k, v.0) => m.method_return(),
                Ok(_) => refuse("PropertyReadOnly", "only Volume and Rate can be set"),
                Err(_) => bad(),
            },
            ("org.freedesktop.DBus.Peer", "Ping") => m.method_return(),
            ("org.freedesktop.DBus.Introspectable", "Introspect") => m.method_return().append1(include_str!("mpris.xml")),
            _ => refuse("UnknownMethod", "the player has no such method"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(playing: bool, at: f64) -> Shown {
        Shown { playing: Some(playing), track: 1, title: Some("A".into()), length: Some(100.0), position: Some((at, Instant::now())), can_seek: true, ..Default::default() }
    }
    fn members(m: &[Message]) -> Vec<String> {
        m.iter().map(|m| m.member().unwrap().to_string()).collect()
    }

    #[test]
    fn addresses() {
        assert_eq!(address(std::path::Path::new("/a b/ü#?%.png")), "file:///a%20b/%C3%BC%23%3F%25.png");
    }

    #[test]
    fn tells_what_changed_and_jumps() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut p = Player { to_host: &tx, now: Shown::default(), told: None };
        assert_eq!(members(&p.show(shown(true, 0.0))), ["PropertiesChanged"]);
        // nothing new but the same place told again
        assert!(p.show(shown(true, 0.01)).is_empty());
        assert_eq!(members(&p.show(shown(true, 50.0))), ["Seeked"]);
        // paused where it got to: no jump
        let mut paused = p.now.clone();
        paused.playing = Some(false);
        paused.position = p.told;
        assert_eq!(members(&p.show(paused)), ["PropertiesChanged"]);
        assert!((p.now.at(Instant::now() + Duration::from_secs(9)) - 50.0).abs() < 0.2);
    }

    #[test]
    fn it_goes_on_by_itself() {
        let mut s = shown(true, 10.0);
        s.speed = Some(2.0);
        let when = s.position.unwrap().1;
        assert!((s.at(when + Duration::from_secs(5)) - 20.0).abs() < 1e-6);
        assert_eq!(s.at(when + Duration::from_secs(500)), 100.0);
    }

    #[test]
    fn presses() {
        let (tx, rx) = std::sync::mpsc::channel();
        let p = Player { to_host: &tx, now: shown(false, 10.0), told: None };
        let call = |member: &str| Message::new_method_call("a.b", PATH, PLAYER, member).unwrap();
        let sent = |m: Message| {
            let mut m = m;
            m.set_serial(1);
            p.handle(&m);
            rx.try_iter().map(|m| if let Msg::MediaPress(p) = m { p } else { unreachable!() }).collect::<Vec<_>>()
        };
        assert_eq!(sent(call("PlayPause")), [Press::Play]);
        assert_eq!(sent(call("Pause")), []);
        assert_eq!(sent(call("Next")), []);
        assert_eq!(sent(call("Seek").append1(-20_000_000i64)), [Press::Seek(0.0)]);
        assert_eq!(sent(call("SetPosition").append2(Path::from("/mps/track/1"), 30_000_000i64)), [Press::Seek(30.0)]);
        assert_eq!(sent(call("SetPosition").append2(Path::from("/mps/track/7"), 30_000_000i64)), []);
        assert_eq!(sent(call("OpenUri").append1("file:///etc/passwd")), []);
    }
}
