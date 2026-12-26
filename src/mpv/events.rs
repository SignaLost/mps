//! mpv's events, on a thread of their own: properties, log messages, shutdown, handed to the host.

use crate::host::{self, Msg};
use crate::video::sync::SOUGHT;
use crate::{app, mpv, render, subs, video, FORCE_WINDOW, PLAYER_GONE};
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;

/// the player's events: to the plugins, and the player's shutdown to everyone
pub(in crate) fn mpv_events(mpv: mpv::Handle, to_host: Sender<Msg>) {
    // When everything about the first file has been told (Msg::Settled). mpv notes what
    // changed at the end of each round of its loop, before it looks at requests, and gives
    // out property changes when no other event is left (client.c, playloop.c). So: once it
    // plays, a request; once that's answered, whatever there is without waiting.
    const ASKED: u64 = u64::MAX;
    #[derive(PartialEq)]
    enum First {
        Opening,
        Asked,
        Telling,
        Told,
    }
    let mut first = First::Opening;
    loop {
        let ev = unsafe { &*mpv::mpv_wait_event(mpv.0, if first == First::Telling { 0.0 } else { -1.0 }) };
        match ev.event_id {
            mpv::MPV_EVENT_NONE if first == First::Telling => {
                first = First::Told;
                let _ = to_host.send(Msg::Settled);
            }
            mpv::MPV_EVENT_COMMAND_REPLY if ev.reply_userdata == ASKED => {
                first = First::Telling;
                continue;
            }
            mpv::MPV_EVENT_PLAYBACK_RESTART if first == First::Opening => {
                first = First::Asked;
                mpv.command_async_as(ASKED, &["ignore"]);
            }
            // (one that can't be played: nothing to wait for)
            mpv::MPV_EVENT_END_FILE if first == First::Opening && unsafe { (*(ev.data as *const mpv::mpv_event_end_file)).reason } == 4 => first = First::Telling,
            _ => {}
        }
        match ev.event_id {
            mpv::MPV_EVENT_NONE => continue,
            mpv::MPV_EVENT_SHUTDOWN => break,
            mpv::MPV_EVENT_PROPERTY_CHANGE => {
                let p = unsafe { &*(ev.data as *const mpv::mpv_event_property) };
                let value = if p.format == mpv::MPV_FORMAT_NODE && !p.data.is_null() {
                    unsafe { mpv::from_node(&*(p.data as *const mpv::mpv_node)) }
                } else {
                    mpv::PVal::Nil
                };
                if video::place::changed(ev.reply_userdata, &value) {
                    render::invalidate();
                    continue;
                }
                if host::api::media::changed(ev.reply_userdata, &value) {
                    continue;
                }
                let Some(value) = subs::changed(ev.reply_userdata, value) else { continue };
                let _ = to_host.send(Msg::Property { id: ev.reply_userdata, value });
            }
            mpv::MPV_EVENT_HOOK => {
                let h = unsafe { &*(ev.data as *const mpv::mpv_event_hook) };
                let name = unsafe { std::ffi::CStr::from_ptr(h.name) }.to_string_lossy().into_owned();
                let _ = to_host.send(Msg::Hook { handler: ev.reply_userdata, name, id: h.id });
            }
            mpv::MPV_EVENT_COMMAND_REPLY => {
                subs::replied(ev.reply_userdata);
                let result = if ev.error < 0 {
                    Err(mpv::err(ev.error))
                } else {
                    let c = unsafe { &*(ev.data as *const mpv::mpv_event_command) };
                    Ok(unsafe { mpv::from_node(&c.result) })
                };
                if ev.reply_userdata != 0 {
                    let _ = to_host.send(Msg::CommandReply { id: ev.reply_userdata, result });
                }
            }
            id => {
                // (FILE_LOADED comes after the video chain is set up: with real video
                // there, mpv leaves it alone; for a file without video it makes the window)
                if id == mpv::MPV_EVENT_FILE_LOADED || id == mpv::MPV_EVENT_END_FILE {
                    if let Some(v) = FORCE_WINDOW.lock().unwrap().take() {
                        mpv.set_property("force-window", &v);
                    }
                }
                if id == mpv::MPV_EVENT_LOG_MESSAGE {
                    let m = unsafe { &*(ev.data as *const mpv::mpv_event_log_message) };
                    let text = |p: *const std::ffi::c_char| if p.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned() };
                    app::log::to_file(&format!("[player/{}] {}: {}", text(m.prefix), text(m.level), text(m.text).trim_end()));
                }
                match id {
                    mpv::MPV_EVENT_SEEK => *SOUGHT.lock().unwrap() = Some(None),
                    mpv::MPV_EVENT_PLAYBACK_RESTART => *SOUGHT.lock().unwrap() = Some(Some(std::time::Instant::now())),
                    _ => {}
                }
                let data = match id {
                    mpv::MPV_EVENT_END_FILE => {
                        let e = unsafe { &*(ev.data as *const mpv::mpv_event_end_file) };
                        let reason = match e.reason {
                            0 => "eof",
                            2 => "stop",
                            3 => "quit",
                            4 => "error",
                            5 => "redirect",
                            _ => "unknown",
                        };
                        let mut m = vec![
                            ("reason".to_string(), mpv::PVal::Str(reason.into())),
                            ("playlist_entry_id".to_string(), mpv::PVal::Int(e.playlist_entry_id)),
                        ];
                        if e.reason == 4 {
                            m.push(("error".to_string(), mpv::PVal::Str(mpv::err(e.error))));
                        }
                        mpv::PVal::Map(m)
                    }
                    mpv::MPV_EVENT_START_FILE => {
                        let e = unsafe { &*(ev.data as *const mpv::mpv_event_start_file) };
                        mpv::PVal::Map(vec![("playlist_entry_id".to_string(), mpv::PVal::Int(e.playlist_entry_id))])
                    }
                    _ => mpv::PVal::Nil,
                };
                if id != mpv::MPV_EVENT_LOG_MESSAGE && id != mpv::MPV_EVENT_QUEUE_OVERFLOW {
                    let _ = to_host.send(Msg::PlayerEvent { name: mpv::event_name(id), data });
                }
            }
        }
    }
    if let Some(s) = PLAYER_GONE.get() {
        s.player_gone.store(true, Ordering::Relaxed);
        // (the window's loop waits for it)
        s.wake.now();
    }
    let _ = to_host.send(Msg::PlayerShutdown);
}
