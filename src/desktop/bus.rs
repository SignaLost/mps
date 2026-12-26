//! A session bus connection a thread answers on, which other threads can wake.

use dbus::channel::{BusType, Channel};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

/// what a D-Bus mistake says
pub fn said(e: dbus::Error) -> String {
    e.message().map_or_else(|| e.to_string(), String::from)
}

/// a connection of its own to the session bus, whose socket can be waited for
pub fn open() -> Result<Channel, String> {
    let mut bus = Channel::get_private(BusType::Session).map_err(said)?;
    bus.set_watch_enabled(true);
    Ok(bus)
}

/// gives the thread something, and wakes it
pub struct Wake<T> {
    tx: Sender<T>,
    fd: i32,
}

/// the thread's end of it
pub struct Woken<T> {
    rx: Receiver<T>,
    fd: i32,
}

pub fn wake<T>() -> (Wake<T>, Woken<T>) {
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    let (tx, rx) = channel();
    (Wake { tx, fd }, Woken { rx, fd })
}

impl<T> Wake<T> {
    pub fn send(&self, what: T) {
        let _ = self.tx.send(what);
        unsafe { libc::eventfd_write(self.fd, 1) };
    }
}

impl<T> Woken<T> {
    /// waits until the bus has something, or `Wake::send` was called, at most `ms` (-1: without an end). Gives what was sent
    pub fn wait(&self, bus: &Channel, ms: i32) -> Vec<T> {
        let w = bus.watch();
        let events = if w.read { libc::POLLIN } else { 0 } | if w.write { libc::POLLOUT } else { 0 };
        let mut fds = [libc::pollfd { fd: w.fd, events, revents: 0 }, libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 }];
        // (what was sent meanwhile is written before waiting, as far as there was room)
        unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
        let mut n = 0;
        unsafe { libc::eventfd_read(self.fd, &mut n) };
        self.rx.try_iter().collect()
    }
}

/// reads and writes what there is
pub fn pump(bus: &Channel) -> Result<(), String> {
    bus.read_write(Some(Duration::ZERO)).map_err(|_| "the session bus is gone".into())
}
