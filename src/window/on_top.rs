//! Keeping the window above others (`shell.window.on_top`). Wayland has no request for it (xdg-shell
//! has none), so it's done where the desktop allows it: on KWin, by a script it runs, loaded over
//! D-Bus (org.kde.kwin.Scripting). The script finds mps's window by its process (KWin's
//! `Window.pid`, the Wayland client's), sets `keepAbove`, and stays loaded to tell mps of every
//! change, also those made in KWin's window menu. It unloads itself when the window closes, so
//! nothing of it outlives mps, a crash included. Elsewhere nothing happens: it stays off, and the
//! log says why once.
//!
//! KWin 6.8's scripting.cpp: `loadScript(path, name)` gives the script's number (-1 if the name is
//! taken), `/Scripting/Script<n>`'s `run` answers once the script has been evaluated,
//! `unloadScript(name)` takes it away; a script's `callDBus` makes an asynchronous call.

use crate::host::{Cmd, Out};
use dbus::channel::{BusType, Channel};
use dbus::{Message, MessageType};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

const KWIN: &str = "org.kde.KWin";
const SCRIPTING: &str = "org.kde.kwin.Scripting";
/// where the script tells mps how the window is
const PATH: &str = "/OnTop";
const INTERFACE: &str = "org.mps.OnTop";

/// the window's side: wishes wait until KWin knows the window (it's on a screen)
#[derive(Default)]
pub struct OnTop {
    thread: Option<Wake>,
    waiting: Option<bool>,
    mapped: bool,
    /// it can't be done here
    failed: bool,
}

struct Wake {
    tx: Sender<bool>,
    fd: i32,
}

impl OnTop {
    /// a plugin wants the window kept on top, or not; how it is comes as `Cmd::OnTopNow`
    pub fn want(&mut self, on: bool, out: &Out) {
        if self.failed {
            return;
        }
        if !self.mapped {
            self.waiting = Some(on);
            return;
        }
        if self.thread.is_none() {
            let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
            let (tx, rx) = channel();
            let out = out.clone();
            let started = std::thread::Builder::new().name("on top".into()).spawn(move || {
                if let Err(e) = serve(&out, rx, fd) {
                    eprintln!("[mps] the window can't be kept on top: {e}");
                    out.send(Cmd::OnTopNow(None));
                }
            });
            if started.is_err() {
                self.failed = true;
                unsafe { libc::close(fd) };
                return;
            }
            self.thread = Some(Wake { tx, fd });
        }
        if let Some(w) = &self.thread {
            let _ = w.tx.send(on);
            unsafe { libc::eventfd_write(w.fd, 1) };
        }
    }

    /// the window is on a screen: KWin has it now
    pub fn mapped(&mut self, out: &Out) {
        self.mapped = true;
        if let Some(on) = self.waiting.take() {
            self.want(on, out);
        }
    }

    /// it turned out it can't be done (the thread has ended)
    pub fn fail(&mut self) {
        self.failed = true;
        if let Some(w) = self.thread.take() {
            unsafe { libc::close(w.fd) };
        }
    }
}

/// the script for one wish
fn script(pid: u32, on: bool, back: &str, name: &str) -> String {
    format!(
        r#"var PID = {pid}, ON = {on}, BACK = "{back}", NAME = "{name}";
function tell(w) {{ callDBus(BACK, "{PATH}", "{INTERFACE}", "Is", w.keepAbove); }}
var list = workspace.windowList(), found = false;
for (var i = 0; i < list.length; i++) {{
    var w = list[i];
    if (w.pid !== PID || !w.normalWindow) continue;
    found = true;
    w.keepAbove = ON;
    w.keepAboveChanged.connect(function () {{ tell(w); }});
    w.closed.connect(function () {{ callDBus("{KWIN}", "/Scripting", "{SCRIPTING}", "unloadScript", NAME); }});
    tell(w);
    break;
}}
if (!found) callDBus(BACK, "{PATH}", "{INTERFACE}", "Missing");
"#
    )
}

/// carries out wishes, and passes on what the script says, until the connection goes
fn serve(out: &Out, wishes: Receiver<bool>, wake: i32) -> Result<(), String> {
    let said = |e: dbus::Error| e.message().map_or_else(|| e.to_string(), String::from);
    let mut bus = Channel::get_private(BusType::Session).map_err(said)?;
    bus.set_watch_enabled(true);
    let back = bus.unique_name().ok_or("the session bus gave no name")?.to_string();
    let pid = std::process::id();
    let file = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir).join(format!("mps-{pid}-on-top.js"));
    let path = file.to_string_lossy().to_string();
    let wait = Duration::from_secs(5);
    let call = |method: &str| Message::new_method_call(KWIN, "/Scripting", SCRIPTING, method).unwrap();
    let unload = |name: String| {
        let _ = bus.send_with_reply_and_block(call("unloadScript").append1(name), wait);
    };
    let mut count = 0u32;
    // the script that's loaded now, and until when it has to say something
    let mut loaded: Option<String> = None;
    let mut due: Option<Instant> = None;
    loop {
        while let Some(m) = bus.pop_message() {
            if m.msg_type() != MessageType::MethodCall || m.path().as_deref() != Some(PATH) {
                continue;
            }
            match m.member().as_deref() {
                Some("Is") => {
                    due = None;
                    if let Ok(on) = m.read1::<bool>() {
                        out.send(Cmd::OnTopNow(Some(on)));
                    }
                }
                Some("Missing") => {
                    due = None;
                    eprintln!("[mps] the window can't be kept on top: KWin has no window of mps's process ({pid})");
                    if let Some(name) = loaded.take() {
                        unload(name);
                    }
                }
                _ => {}
            }
            let _ = bus.send(m.method_return());
        }
        // KWin numbers a script by how many there are (scripting.cpp), so after another was unloaded
        // from the middle, a new one can get the number of one still loaded. Its `run` then reaches that
        // one, which runs already, and the new one never runs: it says nothing
        // (a script that answers does so before `run` does: callDBus is sent first)
        let wish = wishes.try_iter().last();
        if due.is_some_and(|d| wish.is_some() || Instant::now() >= d) {
            due = None;
            eprintln!("[mps] the window can't be kept on top: KWin didn't run mps's script");
            if let Some(name) = loaded.take() {
                unload(name);
            }
        }
        if let Some(on) = wish {
            // (the old one goes first, so that the new one can't get its number; a new name each time,
            // as an unloaded script goes only once KWin's event loop gets to it)
            if let Some(old) = loaded.take() {
                unload(old);
            }
            count += 1;
            let name = format!("mps-on-top-{pid}-{count}");
            let ran = std::fs::write(&file, script(pid, on, &back, &name))
                .map_err(|e| format!("{path}: {e}"))
                .and_then(|()| bus.send_with_reply_and_block(call("loadScript").append2(path.as_str(), name.as_str()), wait).map_err(|e| match e.name() {
                    Some("org.freedesktop.DBus.Error.ServiceUnknown" | "org.freedesktop.DBus.Error.NameHasNoOwner") => "the desktop isn't KWin (only KWin allows it, through a script)".to_string(),
                    _ => format!("KWin didn't load the script: {}", said(e)),
                }))
                .and_then(|r| match r.read1::<i32>() {
                    Ok(id) if id >= 0 => Ok(id),
                    _ => Err(format!("KWin didn't load the script ({name})")),
                })
                .and_then(|id| {
                    // (answered once the script has been read and evaluated)
                    let run = Message::new_method_call(KWIN, format!("/Scripting/Script{id}"), "org.kde.kwin.Script", "run").unwrap();
                    bus.send_with_reply_and_block(run, wait).map(|_| ()).map_err(|e| format!("KWin didn't run the script: {}", said(e)))
                });
            let _ = std::fs::remove_file(&file);
            if let Err(e) = ran {
                // (one that was loaded but didn't run would stay)
                unload(name);
                return Err(e);
            }
            loaded = Some(name);
            due = Some(Instant::now() + Duration::from_secs(2));
            // (what came while waiting for those answers is read already: no poll would see it)
            continue;
        }
        let w = bus.watch();
        let events = if w.read { libc::POLLIN } else { 0 } | if w.write { libc::POLLOUT } else { 0 };
        let mut fds = [libc::pollfd { fd: w.fd, events, revents: 0 }, libc::pollfd { fd: wake, events: libc::POLLIN, revents: 0 }];
        let timeout = due.map_or(-1, |d| d.saturating_duration_since(Instant::now()).as_millis() as i32 + 1);
        unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        let mut n = 0;
        unsafe { libc::eventfd_read(wake, &mut n) };
        bus.read_write(Some(Duration::ZERO)).map_err(|_| "the session bus is gone")?;
    }
}
