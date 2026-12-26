//! Runaway plugins: a call into a plugin may run for `TIME` at most, a plugin may be busy for `SHARE` of any `WINDOW`
//! (calls one after the other, each under `TIME`, would hold mps still as well), and its Luau may hold `MEMORY`.
//!
//! The clock runs from the moment the host calls into a plugin until that call returns, without the time spent
//! waiting (a permission prompt, mpv, files: `waiting`). A thread of its own looks at it; once a call has run too
//! long, it arms Luau's interrupt for the plugin whose code is running (mlua's one-shot interrupt: nothing is called
//! while it isn't armed). From then on every point where Luau checks raises an error, so a `pcall` in the plugin
//! can't keep it going. When the host is back, the plugin is stopped as one whose code failed (`take_stopped`).

use mlua::{InterruptHandle, Lua};
use std::cell::Cell;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// the longest a call into a plugin may run (what binge, base and core need: see `stats`)
pub const TIME: Duration = Duration::from_secs(5);
/// the most a plugin may be busy in any `WINDOW` (its calls, nested ones counted to the outermost, without waits)
pub const SHARE: Duration = Duration::from_secs(5);
pub const WINDOW: Duration = Duration::from_secs(10);
/// the most memory a plugin's Luau may hold
pub const MEMORY: usize = 512 << 20;
/// how close to a limit the clock is looked at, and how long it's left alone at most while plugins are busy now and then
const LOOK: Duration = Duration::from_millis(50);
const REST: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Plugin {
    handle: Option<InterruptHandle>,
    /// it ran too long or used too much: stopped once the host is back
    why: Option<String>,
    /// its longest call and the most memory it held (logged at the end)
    longest: Duration,
    most: usize,
    /// its calls of the last `WINDOW`: when each ended, and how long it was busy
    recent: std::collections::VecDeque<(Instant, Duration)>,
    /// what's in `recent`, added up
    recent_sum: Duration,
    /// the most it was busy in a `WINDOW` (logged at the end)
    busiest: Duration,
}

impl Plugin {
    /// how long it was busy in the `WINDOW` up to `now`, with `running` (busy since `now - running`) on top
    fn busy(&mut self, now: Instant, running: Duration) -> Duration {
        let from = now.checked_sub(WINDOW);
        while let Some((_, took)) = self.recent.front().filter(|(end, _)| from.is_some_and(|f| *end <= f)).copied() {
            self.recent.pop_front();
            self.recent_sum = self.recent_sum.saturating_sub(took);
        }
        // (calls don't overlap: only the first can have begun before the window, and counts for its part inside)
        let cut = match (self.recent.front(), from) {
            (Some((end, took)), Some(f)) => took.saturating_sub(end.saturating_duration_since(f)),
            _ => Duration::ZERO,
        };
        self.recent_sum.saturating_sub(cut) + running.min(WINDOW)
    }
    fn add(&mut self, end: Instant, took: Duration) {
        self.recent.push_back((end, took));
        self.recent_sum += took;
    }
}

#[derive(Default)]
struct Clock {
    /// the plugins whose code is running, the innermost last
    stack: Vec<usize>,
    /// when the outermost call began, and the time since spent waiting
    start: Option<Instant>,
    waited: Duration,
    wait_from: Option<Instant>,
    plugins: Vec<Plugin>,
    /// a plugin was called since the watchdog looked last
    called: bool,
    /// the watchdog waits to be told of a call (otherwise it looks by itself: waking it for each would cost more than most calls)
    asleep: bool,
}

impl Clock {
    fn spent(&self, now: Instant) -> Duration {
        let Some(start) = self.start else { return Duration::ZERO };
        let waiting = self.wait_from.map_or(Duration::ZERO, |w| now.saturating_duration_since(w));
        now.saturating_duration_since(start).saturating_sub(self.waited + waiting)
    }
    /// how long no plugin can be over a limit
    fn left(&mut self, now: Instant) -> Duration {
        let spent = self.spent(now);
        let outer = self.stack.first().copied();
        let busiest = self.plugins.iter_mut().enumerate().map(|(i, p)| p.busy(now, if outer == Some(i) { spent } else { Duration::ZERO })).max().unwrap_or_default();
        TIME.saturating_sub(spent).min(SHARE.saturating_sub(busiest))
    }
    fn plugin(&mut self, p: usize) -> &mut Plugin {
        if self.plugins.len() <= p {
            self.plugins.resize_with(p + 1, Default::default);
        }
        &mut self.plugins[p]
    }
}

fn clock() -> &'static (Mutex<Clock>, Condvar) {
    static C: OnceLock<(Mutex<Clock>, Condvar)> = OnceLock::new();
    C.get_or_init(|| {
        std::thread::Builder::new().name("watchdog".into()).spawn(watch).expect("the watchdog thread");
        Default::default()
    })
}

fn lock() -> std::sync::MutexGuard<'static, Clock> {
    clock().0.lock().unwrap_or_else(|e| e.into_inner())
}

/// the watchdog's thread: arms the interrupt of a plugin that runs too long
fn watch() {
    let (m, wake) = clock();
    let mut c = m.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        // (asleep while no plugin code runs; else until a limit could be reached at the earliest)
        c = if c.start.is_none() && !std::mem::take(&mut c.called) {
            c.asleep = true;
            let mut c = wake.wait(c).unwrap_or_else(|e| e.into_inner());
            c.asleep = false;
            c
        } else {
            let left = c.left(Instant::now()).clamp(LOOK, REST);
            wake.wait_timeout(c, left).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0)
        };
        if c.wait_from.is_some() {
            continue;
        }
        let now = Instant::now();
        let spent = c.spent(now);
        // (the call's plugin: the outermost; a single call that's too long is told as that, below)
        if let Some(&outer) = c.stack.first().filter(|_| spent <= TIME) {
            let busy = c.plugin(outer).busy(now, spent);
            if busy > SHARE {
                let pl = c.plugin(outer);
                if pl.why.is_none() {
                    pl.why = Some(format!("stopped: it kept mps busy for more than {} s of {}", SHARE.as_secs(), WINDOW.as_secs()));
                }
                if let Some(h) = &pl.handle {
                    h.arm();
                }
            }
        }
        if spent <= TIME {
            continue;
        }
        let Some(&p) = c.stack.last() else { continue };
        let pl = c.plugin(p);
        if pl.why.is_none() {
            pl.why = Some(format!("stopped: it ran for more than {} s without a break", TIME.as_secs()));
        }
        if let Some(h) = &pl.handle {
            h.arm();
        }
    }
}

/// a plugin's Luau is made: the limits are set on it
pub fn watch_over(lua: &Lua, plugin: usize) {
    clock();
    if let Err(e) = lua.set_memory_limit(MEMORY) {
        crate::host::log("mps", "warn", &format!("no memory limit for plugin {plugin}: {e}"));
    }
    let handle = lua.set_interrupt_oneshot(move |_| {
        let mut c = lock();
        let pl = c.plugin(plugin);
        // (armed again: every check from now on fails, until the host is back)
        if let Some(h) = &pl.handle {
            h.arm();
        }
        Err(mlua::Error::runtime(pl.why.clone().unwrap_or_else(|| "stopped".into())))
    });
    let mut c = lock();
    let pl = c.plugin(plugin);
    *pl = Plugin { handle: Some(handle), ..Default::default() };
}

/// the plugin's Luau is gone
pub fn forget(plugin: usize) {
    let mut c = lock();
    if let Some(pl) = c.plugins.get_mut(plugin) {
        pl.handle = None;
    }
}

/// while it lives, plugin `p`'s code is running (calls inside it count to the outermost)
pub struct Running {
    plugin: usize,
}

pub fn running(plugin: usize) -> Running {
    let mut c = lock();
    if c.stack.is_empty() {
        c.start = Some(Instant::now());
        c.waited = Duration::ZERO;
        c.wait_from = None;
        c.called = true;
        if c.asleep {
            clock().1.notify_one();
        }
    }
    c.stack.push(plugin);
    Running { plugin }
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut c = lock();
        c.stack.pop();
        if c.stack.is_empty() {
            let now = Instant::now();
            let spent = c.spent(now);
            c.start = None;
            let pl = c.plugin(self.plugin);
            pl.longest = pl.longest.max(spent);
            let busy = pl.busy(now, spent);
            pl.busiest = pl.busiest.max(busy);
            pl.add(now, spent);
            // (one that's over its share stops now, also if the watchdog didn't see it running)
            if busy > SHARE && spent <= TIME && pl.why.is_none() {
                pl.why = Some(format!("stopped: it kept mps busy for more than {} s of {}", SHARE.as_secs(), WINDOW.as_secs()));
            }
        }
    }
}

thread_local! {
    /// this is the host's thread (where plugins run)
    static HOST: Cell<bool> = const { Cell::new(false) };
}

/// the thread that runs plugins says so (only its waits count)
pub fn on_host_thread() {
    HOST.with(|h| h.set(true));
}

/// runs `f`, which waits (on the user, mpv or files): that time doesn't count
pub fn waiting<T>(f: impl FnOnce() -> T) -> T {
    if !HOST.with(|h| h.get()) {
        return f();
    }
    let mine = {
        let mut c = lock();
        let mine = c.start.is_some() && c.wait_from.is_none();
        if mine {
            c.wait_from = Some(Instant::now());
        }
        mine
    };
    let r = f();
    if mine {
        let mut c = lock();
        if let Some(w) = c.wait_from.take() {
            c.waited += w.elapsed();
        }
    }
    r
}

/// after a call: how much memory the plugin holds (for the numbers at the end), and whether it ran out
pub fn after(lua: &Lua, plugin: usize, r: &mlua::Result<impl Sized>) {
    let used = lua.used_memory();
    let mut c = lock();
    let pl = c.plugin(plugin);
    pl.most = pl.most.max(used);
    if let Err(e) = r {
        if out_of_memory(e) && pl.why.is_none() {
            pl.why = Some(format!("stopped: it used more than {} MiB of memory", MEMORY >> 20));
        }
    }
}

fn out_of_memory(e: &mlua::Error) -> bool {
    match e {
        mlua::Error::MemoryError(_) => true,
        mlua::Error::CallbackError { cause, .. } => out_of_memory(cause),
        mlua::Error::WithContext { cause, .. } => out_of_memory(cause),
        _ => false,
    }
}

/// the plugins to stop now, and why (each told once)
pub fn take_stopped() -> Vec<(usize, String)> {
    let mut c = lock();
    if !c.stack.is_empty() {
        return vec![];
    }
    let mut out = vec![];
    for (i, pl) in c.plugins.iter_mut().enumerate() {
        if pl.handle.is_some() {
            if let Some(why) = &pl.why {
                out.push((i, why.clone()));
                pl.handle = None;
            }
        }
    }
    out
}

/// each plugin's longest call, the most it was busy in a `WINDOW`, and its most memory, for the log
pub fn stats() -> Vec<(usize, Duration, Duration, usize)> {
    lock().plugins.iter().enumerate().filter(|(_, p)| p.most > 0 || !p.longest.is_zero()).map(|(i, p)| (i, p.longest, p.busiest, p.most)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (the clock is one for the whole program: one test at a time)
    static ONE: Mutex<()> = Mutex::new(());

    #[test]
    fn pcall_cannot_keep_it_going() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let lua = Lua::new();
        watch_over(&lua, 900);
        let f: mlua::Function = lua
            .load("return function() local n = 0 while true do pcall(function() while true do n += 1 end end) end end")
            .eval()
            .unwrap();
        let started = Instant::now();
        let r = {
            let _r = running(900);
            f.call::<()>(())
        };
        let took = started.elapsed();
        assert!(r.is_err());
        assert!(took >= TIME && took < TIME + Duration::from_secs(2), "{took:?}");
        assert!(take_stopped().iter().any(|(p, why)| *p == 900 && why.contains("ran for more than")));
    }

    #[test]
    fn waiting_does_not_count() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        on_host_thread();
        let lua = Lua::new();
        watch_over(&lua, 901);
        let f = lua.create_function(|_, ()| Ok(waiting(|| std::thread::sleep(TIME + Duration::from_secs(1))))).unwrap();
        lua.globals().set("wait", f).unwrap();
        let g: mlua::Function = lua.load("return function() wait() return 1 end").eval().unwrap();
        let r = {
            let _r = running(901);
            g.call::<i64>(())
        };
        assert_eq!(r.unwrap(), 1);
        assert!(!take_stopped().iter().any(|(p, _)| *p == 901));
    }

    #[test]
    fn busy_share_is_limited() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let lua = Lua::new();
        watch_over(&lua, 903);
        // (calls of 1.2 s each, one after the other: none is too long, five are too much)
        let f: mlua::Function = lua.load("return function() local t = os.clock() while os.clock() - t < 1.2 do end end").eval().unwrap();
        let started = Instant::now();
        let mut calls = 0;
        loop {
            let r = {
                let _r = running(903);
                f.call::<()>(())
            };
            calls += 1;
            if r.is_err() || calls > 10 {
                break;
            }
        }
        assert!((4..=5).contains(&calls), "{calls} calls");
        assert!(started.elapsed() < SHARE + Duration::from_secs(1));
        assert!(take_stopped().iter().any(|(p, why)| *p == 903 && why.contains("busy")));
        // (busy in turns with rests: never stopped)
        let mut pl = Plugin::default();
        let t0 = Instant::now();
        for i in 1..=30u64 {
            let busy = pl.busy(t0 + Duration::from_secs(i), Duration::from_millis(400));
            assert!(busy <= Duration::from_secs(5), "{busy:?} at {i}");
            pl.add(t0 + Duration::from_secs(i), Duration::from_millis(400));
        }
    }

    #[test]
    fn memory_is_limited() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let lua = Lua::new();
        watch_over(&lua, 902);
        let r = lua.load("local t = {} for i = 1, 1e9 do t[i] = string.rep('x', 1000) .. i end").exec();
        after(&lua, 902, &r);
        assert!(lua.used_memory() <= MEMORY + (1 << 20));
        assert!(take_stopped().iter().any(|(p, why)| *p == 902 && why.contains("memory")));
    }
}
