//! Animated values. The plugin host sets them up; the drawing thread evaluates them at
//! each frame's time, so animations run at the display's rate without the plugin.

use std::sync::Arc;
use std::time::{Duration, Instant};

/// how a value moves to a new target
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    /// in `duration` seconds, with an easing curve
    Ease { duration: f32, ease: Ease, delay: f32 },
    /// a spring that settles in about `duration` seconds; `bounce` 0 (none) .. 0.9
    Spring { duration: f32, bounce: f32, delay: f32 },
}

impl Motion {
    /// seconds before it starts (it stays where it was until then)
    pub fn delay(&self) -> f32 {
        match *self {
            Motion::Ease { delay, .. } | Motion::Spring { delay, .. } => delay.max(0.0),
        }
    }

    /// the same, after another wait of `by` seconds
    pub fn later(mut self, by: f32) -> Motion {
        let (Motion::Ease { delay, .. } | Motion::Spring { delay, .. }) = &mut self;
        *delay = delay.max(0.0) + by;
        self
    }

    pub fn without_delay(mut self) -> Motion {
        let (Motion::Ease { delay, .. } | Motion::Spring { delay, .. }) = &mut self;
        *delay = 0.0;
        self
    }
}

/// how much moves in the whole interface (shell.ui.motion)
#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(u8)]
pub enum Amount {
    Full,
    /// everything still moves, but nothing bounces (springs settle without overshooting) and nothing goes round
    Less,
    /// nothing moves: every change is there at once
    None,
}
static AMOUNT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

impl Amount {
    pub const NAMES: [(&str, Amount); 3] = [("full", Amount::Full), ("less", Amount::Less), ("none", Amount::None)];
    pub fn set(self) {
        AMOUNT.store(self as u8, std::sync::atomic::Ordering::Relaxed);
    }
    pub fn now() -> Amount {
        Self::NAMES[AMOUNT.load(std::sync::atomic::Ordering::Relaxed) as usize % 3].1
    }
    /// the motion a change may have: as it's given, without its bounce, or none
    pub fn of(self, m: Option<Motion>) -> Option<Motion> {
        match self {
            Amount::Full => m,
            Amount::Less => m.map(|m| match m {
                Motion::Spring { duration, delay, .. } => Motion::Spring { duration, bounce: 0.0, delay },
                m => m,
            }),
            Amount::None => None,
        }
    }
    /// whether what goes round (a loop, or a few turns) does: only with full motion. Otherwise the value stays
    /// where it is without it
    pub fn loops(self) -> bool {
        self == Amount::Full
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ease {
    Linear,
    In,
    Out,
    InOut,
}

impl Ease {
    pub fn parse(s: &str) -> Option<Ease> {
        Some(match s {
            "linear" => Ease::Linear,
            "in" => Ease::In,
            "out" => Ease::Out,
            "in_out" | "inout" => Ease::InOut,
            _ => return None,
        })
    }
    fn apply(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Ease::Linear => t,
            Ease::In => t * t * t,
            Ease::Out => 1.0 - (1.0 - t).powi(3),
            Ease::InOut => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
                }
            }
        }
    }
}

/// values that can be animated (each component moves independently)
pub trait Lerp: Copy + PartialEq {
    const N: usize;
    fn get(&self, i: usize) -> f32;
    fn set(&mut self, i: usize, v: f32);
}

impl Lerp for f32 {
    const N: usize = 1;
    fn get(&self, _: usize) -> f32 {
        *self
    }
    fn set(&mut self, _: usize, v: f32) {
        *self = v;
    }
}
impl Lerp for [f32; 4] {
    const N: usize = 4;
    fn get(&self, i: usize) -> f32 {
        self[i]
    }
    fn set(&mut self, i: usize, v: f32) {
        self[i] = v;
    }
}

/// one of the places a value goes to in turn
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stop<T> {
    pub to: T,
    /// how it gets there (None: at once)
    pub motion: Option<Motion>,
    pub pace: Pace,
}

/// how long a stop takes: until the value has arrived, and until it goes on (seconds since the one before)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pace {
    pub arrives: f32,
    pub goes_on: f32,
}

impl Pace {
    pub fn of(motion: Option<Motion>, pause: f32) -> Pace {
        let arrives = motion.map_or(0.0, |m| time(m).as_secs_f32());
        Pace { arrives, goes_on: arrives + pause }
    }
}

/// an animation that goes to several places in turn, once or over and over
#[derive(Clone, Debug, PartialEq)]
pub struct Round<T> {
    /// where each round but the first begins (that one begins wherever the value was)
    pub begin: T,
    /// where the value is once it's over
    pub rest: T,
    pub stops: Vec<Stop<T>>,
    /// 0: for ever
    pub times: u32,
}

/// how long `times` rounds of these stops take (None: they never end)
pub fn rounds(stops: impl Iterator<Item = Pace> + Clone, times: u32) -> Option<f64> {
    let last = stops.clone().last().map_or(0.0, |p| p.goes_on - p.arrives);
    (times > 0).then(|| stops.map(|p| p.goes_on as f64).sum::<f64>() * times as f64 - last as f64)
}

impl<T: Lerp> Round<T> {
    /// which round and stop it's on after `t` seconds, and for how long; None: it's over
    fn at(&self, t: f64) -> Option<(u64, usize, f32)> {
        if rounds(self.stops.iter().map(|s| s.pace), self.times).is_some_and(|all| t >= all) {
            return None;
        }
        let each = self.stops.iter().map(|s| s.pace.goes_on as f64).sum::<f64>().max(0.01);
        let n = (t / each).floor();
        let mut left = t - n * each;
        for (i, s) in self.stops.iter().enumerate() {
            if left < s.pace.goes_on as f64 {
                return Some((n as u64, i, left as f32));
            }
            left -= s.pace.goes_on as f64;
        }
        let last = self.stops.len() - 1;
        Some((n as u64, last, self.stops[last].pace.goes_on))
    }
}

/// a value that may be on its way to a target
#[derive(Clone, Debug)]
pub struct Anim<T: Lerp> {
    pub from: T,
    pub to: T,
    /// starting speed per component (springs keep momentum when retargeted)
    pub v0: [f32; 4],
    pub start: Instant,
    pub motion: Option<Motion>,
    /// time steps per second (0: as often as the screen); makes a value deliberately choppy
    pub fps: f32,
    pub round: Option<Arc<Round<T>>>,
}

impl<T: Lerp> Anim<T> {
    pub fn still(v: T) -> Self {
        Anim { from: v, to: v, v0: [0.0; 4], start: Instant::now(), motion: None, fps: 0.0, round: None }
    }

    // (a loop may run for days: more than an f32 can count in milliseconds)
    fn elapsed(&self, now: Instant) -> f64 {
        let t = now.saturating_duration_since(self.start).as_secs_f64();
        if self.fps > 0.0 {
            (t * self.fps as f64).floor() / self.fps as f64
        } else {
            t
        }
    }

    /// component i at time t (and its speed)
    fn component(&self, i: usize, t: f64) -> (f32, f32) {
        let Some(r) = &self.round else { return along(self.motion, self.from.get(i), self.to.get(i), self.v0[i], t as f32) };
        let Some((n, k, t)) = r.at(t) else { return (r.rest.get(i), 0.0) };
        let stop = &r.stops[k];
        let (from, v0) = match (k, n) {
            (0, 0) => (self.from.get(i), self.v0[i]),
            (0, _) => (r.begin.get(i), 0.0),
            _ => (r.stops[k - 1].to.get(i), 0.0),
        };
        let t = t - stop.motion.map_or(0.0, |m| m.delay());
        if t < 0.0 {
            return (from, 0.0);
        }
        along(stop.motion, from, stop.to.get(i), v0, t)
    }

    /// where it is now, and how fast each component goes
    pub fn here(&self, now: Instant) -> (T, [f32; 4]) {
        let (mut at, mut v) = (self.rest(), [0.0f32; 4]);
        if self.motion.is_some() && !self.done(now) {
            // (waiting for its delay)
            if now < self.start {
                return (self.from, v);
            }
            let t = self.elapsed(now);
            for (i, v) in v.iter_mut().enumerate().take(T::N) {
                let (x, speed) = self.component(i, t);
                at.set(i, x);
                *v = speed;
            }
        }
        (at, v)
    }

    pub fn value(&self, now: Instant) -> T {
        if self.motion.is_none() {
            return self.to;
        }
        // (waiting for its delay)
        if now < self.start {
            return self.from;
        }
        let t = self.elapsed(now);
        let mut v = self.to;
        for i in 0..T::N {
            v.set(i, self.component(i, t).0);
        }
        v
    }

    /// it goes the same way as `o` (from, to, when, how; whether it goes round, and from where)
    pub fn same(&self, o: &Self) -> bool {
        self.from == o.from
            && self.to == o.to
            && self.v0 == o.v0
            && self.start == o.start
            && self.motion == o.motion
            && self.fps == o.fps
            && self.round == o.round
    }

    /// where it is in the end (one that goes round: where it is without that)
    pub fn rest(&self) -> T {
        self.round.as_ref().map_or(self.to, |r| r.rest)
    }

    /// the least and the most component i can be from `now` on
    pub fn span(&self, i: usize, now: Instant) -> (f32, f32) {
        let rest = self.rest().get(i);
        if self.done(now) {
            return (rest, rest);
        }
        // (a spring only loses energy: its speed and how far it's off never make more than
        // they did at first)
        let out = |motion: Option<Motion>, from: f32, v0: f32, to: f32| match motion {
            Some(Motion::Spring { duration, .. }) => {
                let d = (from - to).hypot(v0 * duration.max(0.05) / (2.0 * std::f32::consts::PI));
                (to - d, to + d)
            }
            _ => (from.min(to), from.max(to)),
        };
        let Some(r) = &self.round else { return out(self.motion, self.from.get(i), self.v0[i], self.to.get(i)) };
        let mut s = (rest, rest);
        let mut wide = |o: (f32, f32)| s = (s.0.min(o.0), s.1.max(o.1));
        let mut from = r.begin.get(i);
        for (k, stop) in r.stops.iter().enumerate() {
            let to = stop.to.get(i);
            if k == 0 {
                wide(out(stop.motion, self.from.get(i), self.v0[i], to));
            }
            if k > 0 || r.times != 1 {
                wide(out(stop.motion, from, 0.0, to));
            }
            from = to;
        }
        s
    }

    /// one that rests just now, before it starts or between two rounds: when it goes on
    pub fn paused(&self, now: Instant) -> Option<Instant> {
        if self.motion.is_some() && now < self.start {
            return Some(self.start);
        }
        let r = self.round.as_ref()?;
        let (_, k, t) = r.at(now.saturating_duration_since(self.start).as_secs_f64())?;
        let (stop, wait) = (&r.stops[k], r.stops[k].motion.map_or(0.0, |m| m.delay()));
        let until = if t < wait { wait } else if t > stop.pace.arrives { stop.pace.goes_on } else { return None };
        Some(now + Duration::from_secs_f32((until - t).max(0.001)))
    }

    /// starts later than it was to, if it's on its way
    pub fn delay(&mut self, by: Duration, now: Instant) {
        if self.motion.is_some() && !self.done(now) {
            self.start += by;
        }
    }

    /// jumps to `from`, and goes to `to` from there (a spring keeps its speed)
    pub fn go(&mut self, from: T, to: T, motion: Motion, now: Instant) {
        let v = self.here(now).1;
        self.v0 = if matches!(motion, Motion::Spring { delay, .. } if delay <= 0.0) { v } else { [0.0; 4] };
        (self.from, self.to, self.motion, self.round) = (from, to, Some(motion), None);
        self.start = now + Duration::from_secs_f32(motion.delay());
    }

    /// goes to several places in turn from `start` on, starting from wherever it is at `now`
    pub fn go_round(&mut self, r: Round<T>, start: Instant, now: Instant) {
        let first = r.stops[0];
        let (from, v) = self.here(now);
        self.from = from;
        self.v0 = if matches!(first.motion, Some(Motion::Spring { delay, .. }) if delay <= 0.0) { v } else { [0.0; 4] };
        self.to = first.to;
        self.start = start;
        // (some motion, whichever: it's on its way)
        self.motion = Some(first.motion.unwrap_or(Motion::Ease { duration: 0.0, ease: Ease::Out, delay: 0.0 }));
        self.round = Some(Arc::new(r));
    }

    /// moves by itself with a speed it was given: runs on to `to`
    pub fn throw(&mut self, to: T, motion: Motion, speed: [f32; 4], now: Instant) {
        self.from = self.here(now).0;
        (self.to, self.v0, self.start, self.motion, self.round) = (to, speed, now, Some(motion), None);
    }

    pub fn done(&self, now: Instant) -> bool {
        if self.motion.is_some() && now < self.start {
            return false;
        }
        if let Some(r) = &self.round {
            return r.at(now.saturating_duration_since(self.start).as_secs_f64()).is_none();
        }
        match self.motion {
            None => true,
            Some(Motion::Ease { duration, .. }) => now.saturating_duration_since(self.start).as_secs_f32() >= duration,
            Some(Motion::Spring { duration, bounce, .. }) => {
                let t = now.saturating_duration_since(self.start).as_secs_f32();
                (0..T::N).all(|i| spring(self.from.get(i) - self.to.get(i), self.v0[i], t, duration, bounce).is_none())
            }
        }
    }

    /// moves towards `to` from wherever it is now
    pub fn retarget(&mut self, to: T, motion: Option<Motion>, now: Instant) {
        if to == self.to && self.round.is_none() {
            return;
        }
        let (cur, mut v0) = self.here(now);
        let delay = motion.map_or(0.0, |m| m.delay());
        // (after a wait it starts afresh, as an eased one does)
        if !matches!(motion, Some(Motion::Spring { .. })) || delay > 0.0 {
            v0 = [0.0; 4];
        }
        // (it's there already)
        let motion = motion.filter(|_| cur != to || v0 != [0.0; 4]);
        self.from = cur;
        self.to = to;
        self.v0 = v0;
        self.start = now + Duration::from_secs_f32(delay);
        self.motion = motion;
        self.round = None;
    }
}

/// a value on its way from `a` to `b` after `t` seconds, and its speed
fn along(motion: Option<Motion>, a: f32, b: f32, v0: f32, t: f32) -> (f32, f32) {
    match motion {
        None => (b, 0.0),
        Some(Motion::Ease { duration, ease, .. }) => {
            if duration <= 0.0 || t >= duration {
                return (b, 0.0);
            }
            let p = ease.apply(t / duration);
            let dt = 0.001;
            let p2 = ease.apply((t + dt) / duration);
            (a + (b - a) * p, (b - a) * (p2 - p) / dt)
        }
        Some(Motion::Spring { duration, bounce, .. }) => spring(a - b, v0, t, duration, bounce).map_or((b, 0.0), |(x, v)| (b + x, v)),
    }
}

/// how long until a value has arrived
pub fn arrives<T: Lerp>(x: &Anim<T>, now: Instant) -> Duration {
    // (one that goes round isn't on its way to anywhere)
    let Some(m) = x.motion.filter(|_| x.round.is_none()) else { return Duration::ZERO };
    let wait = x.start.saturating_duration_since(now);
    if let Motion::Ease { duration, .. } = m {
        return (x.start + Duration::from_secs_f32(duration.max(0.0))).saturating_duration_since(now);
    }
    // (a spring: until it's as good as still)
    let mut t = Duration::ZERO;
    while !x.done(now + wait + t) && t < Duration::from_secs(30) {
        t += Duration::from_millis(5);
    }
    wait + t
}

/// how long a motion takes to arrive, its wait included
pub fn time(motion: Motion) -> Duration {
    let now = Instant::now();
    let mut a = Anim::still(0.0f32);
    a.retarget(1.0, Some(motion), now);
    arrives(&a, now)
}

/// a damped spring released at offset x0 with speed v0 from its rest point: where it is
/// after t seconds and how fast it moves, or None once it has settled
fn spring(x0: f32, v0: f32, t: f32, duration: f32, bounce: f32) -> Option<(f32, f32)> {
    let duration = duration.max(0.05);
    let bounce = bounce.clamp(0.0, 0.9);
    let w = 2.0 * std::f32::consts::PI / duration; // natural frequency
    let z = 1.0 - bounce; // damping ratio
    let (x, v);
    if z < 1.0 {
        let wd = w * (1.0 - z * z).sqrt();
        let a = x0;
        let b = (v0 + z * w * x0) / wd;
        let e = (-z * w * t).exp();
        let (s, c) = (wd * t).sin_cos();
        x = e * (a * c + b * s);
        v = e * ((-z * w) * (a * c + b * s) + (-a * wd * s + b * wd * c));
    } else {
        let a = x0;
        let b = v0 + w * x0;
        let e = (-w * t).exp();
        x = e * (a + b * t);
        v = e * (b - w * (a + b * t));
    }
    let scale = x0.abs().max(v0.abs() / w).max(1e-6);
    if x.abs() < scale * 0.002 && v.abs() < scale * w * 0.01 {
        None
    } else {
        Some((x, v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn round(to: &[f32], motion: Motion, pause: f32, times: u32) -> Round<f32> {
        let stops = to.iter().map(|to| Stop { to: *to, motion: Some(motion), pace: Pace::of(Some(motion), pause) }).collect();
        Round { begin: 0.0, rest: 0.0, stops, times }
    }

    #[test]
    fn knows_when_it_arrives() {
        let near = |m: Motion, s: f32| assert!((time(m).as_secs_f32() - s).abs() < 0.01, "{m:?}: {:?}", time(m));
        near(Motion::Ease { duration: 90.0, ease: Ease::Linear, delay: 40.0 }, 130.0);
        near(Motion::Ease { duration: 0.0, ease: Ease::Out, delay: 2.0 }, 2.0);
        let spring = |delay| time(Motion::Spring { duration: 0.4, bounce: 0.0, delay }).as_secs_f32();
        assert!((spring(50.0) - spring(0.0) - 50.0).abs() < 0.01);
    }

    #[test]
    fn goes_by_steps() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let go = |d: f32, delay: f32| Some(Motion::Ease { duration: d, ease: Ease::Linear, delay });
        let stop = |to: f32, motion: Option<Motion>| Stop { to, motion, pace: Pace::of(motion, 0.0) };
        let mut a = Anim::still(1.0f32);
        // at once, there, a wait, and on
        a.go_round(Round { begin: 1.0, rest: 5.0, stops: vec![stop(2.0, None), stop(4.0, go(1.0, 0.0)), stop(5.0, go(0.5, 0.5))], times: 1 }, t0, t0);
        for (ms, v) in [(0, 2.0), (500, 3.0), (1200, 4.0), (1750, 4.5), (2100, 5.0)] {
            assert!((a.value(at(ms)) - v).abs() < 0.02, "{} at {ms}, not {v}", a.value(at(ms)));
        }
        assert!(a.paused(at(1200)).is_some() && a.paused(at(1700)).is_none() && !a.done(at(1950)) && a.done(at(2020)));
        assert_eq!((a.rest(), a.span(0, at(10)).1), (5.0, 5.0));
        // (its last value given again changes nothing, and moves nothing)
        a.retarget(5.0, go(1.0, 0.0), at(3000));
        assert!(a.done(at(3000)));
    }

    #[test]
    fn keeps_the_speed_it_is_thrown_with() {
        let t0 = Instant::now();
        let mut a = Anim::still(0.0f32);
        a.throw(300.0, Motion::Spring { duration: 0.45, bounce: 0.0, delay: 0.0 }, [900.0, 0.0, 0.0, 0.0], t0);
        assert!((a.value(t0 + Duration::from_millis(5)) - 4.5).abs() < 1.5);
        assert_eq!(a.value(t0 + Duration::from_secs(3)), 300.0);
    }
    #[test]
    fn ease_reaches_target() {
        let t0 = Instant::now();
        let mut a = Anim::still(0.0f32);
        a.retarget(1.0, Some(Motion::Ease { duration: 0.2, ease: Ease::Out, delay: 0.0 }), t0);
        assert!(a.value(t0) < 0.01);
        assert!((a.value(t0 + Duration::from_millis(100)) - 0.875).abs() < 0.01);
        assert_eq!(a.value(t0 + Duration::from_millis(300)), 1.0);
        assert!(a.done(t0 + Duration::from_millis(300)));
    }
    #[test]
    fn spring_overshoots_and_settles() {
        let t0 = Instant::now();
        let mut a = Anim::still(0.0f32);
        a.retarget(1.0, Some(Motion::Spring { duration: 0.4, bounce: 0.4, delay: 0.0 }), t0);
        let peak = (1..200).map(|i| a.value(t0 + Duration::from_millis(i * 5))).fold(0.0f32, f32::max);
        assert!(peak > 1.05, "bouncy spring overshoots ({peak})");
        assert!(a.done(t0 + Duration::from_secs(3)));
        assert!((a.value(t0 + Duration::from_secs(3)) - 1.0).abs() < 0.01);
    }
    #[test]
    fn retarget_keeps_position() {
        let t0 = Instant::now();
        let mut a = Anim::still(0.0f32);
        a.retarget(1.0, Some(Motion::Ease { duration: 1.0, ease: Ease::Linear, delay: 0.0 }), t0);
        let mid = t0 + Duration::from_millis(500);
        a.retarget(0.0, Some(Motion::Ease { duration: 1.0, ease: Ease::Linear, delay: 0.0 }), mid);
        assert!((a.value(mid) - 0.5).abs() < 0.01);
    }
    #[test]
    fn goes_round() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let way = Motion::Ease { duration: 1.0, ease: Ease::Linear, delay: 0.0 };
        let near = |a: f32, b: f32| assert!((a - b).abs() < 0.01, "{a}, not {b}");
        let mut a = Anim::still(0.0f32);
        a.go_round(round(&[10.0, 0.0], way, 0.5, 2), t0, t0);
        // there, a rest, back, a rest, and again
        for (ms, v) in [(500, 5.0), (1200, 10.0), (2000, 5.0), (2700, 0.0), (3500, 5.0), (5000, 5.0)] {
            near(a.value(at(ms)), v);
        }
        assert!(a.paused(at(1200)).is_some_and(|t| t - at(1500) < Duration::from_millis(5)) && a.paused(at(500)).is_none());
        assert!(!a.done(at(5400)) && a.done(at(5501)) && a.rest() == 0.0);
        near(a.value(at(6000)), 0.0);
        // from the start each time, for ever
        let mut a = Anim::still(0.0f32);
        a.go_round(round(&[10.0], way, 0.0, 0), t0, t0);
        near(a.value(at(86_400_000 * 3 + 250)), 2.5);
        // told to go back, it goes from where it is, also to where it began
        a.retarget(0.0, Some(way), at(1500));
        near(a.value(at(2000)), 2.5);
        assert!(a.done(at(2600)));
    }
    #[test]
    fn stays_in_its_span() {
        let t0 = Instant::now();
        for bounce in [0.0, 0.3, 0.9] {
            let m = Motion::Spring { duration: 0.4, bounce, delay: 0.0 };
            let mut a = Anim::still(0.0f32);
            a.retarget(10.0, Some(m), t0);
            // (turned back at full speed, and then going round from there)
            let mut b = a.clone();
            b.retarget(2.0, Some(m), t0 + Duration::from_millis(80));
            let mut c = b.clone();
            c.go_round(Round { begin: -3.0, rest: -3.0, ..round(&[4.0, -3.0], m, 0.1, 3) }, t0 + Duration::from_millis(120), t0 + Duration::from_millis(120));
            let mut d = b.clone();
            d.go_round(Round { begin: -3.0, rest: -3.0, ..round(&[4.0], m, 0.1, 3) }, t0 + Duration::from_millis(120), t0 + Duration::from_millis(120));
            for x in [a, b, c, d] {
                let (lo, hi) = x.span(0, x.start);
                for ms in 0..3000 {
                    let v = x.value(x.start + Duration::from_millis(ms));
                    assert!(v >= lo - 0.001 && v <= hi + 0.001, "{v} at {ms} ms, not in {lo}..{hi}");
                }
            }
        }
    }
    #[test]
    fn reduced_motion() {
        let spring = Some(Motion::Spring { duration: 0.4, bounce: 0.5, delay: 0.0 });
        let ease = Some(Motion::Ease { duration: 0.3, ease: Ease::Out, delay: 0.0 });
        assert_eq!(Amount::Full.of(spring), spring);
        // (less: slides stay, eased as given; a spring settles in the same time without going past)
        assert_eq!(Amount::Less.of(ease), ease);
        assert_eq!(Amount::Less.of(spring), Some(Motion::Spring { duration: 0.4, bounce: 0.0, delay: 0.0 }));
        assert_eq!(Amount::None.of(ease), None);
        assert_eq!(Amount::None.of(spring), None);
        assert!(Amount::Full.loops() && !Amount::Less.loops() && !Amount::None.loops());
        let t0 = Instant::now();
        let mut a = Anim::still(0.0f32);
        a.retarget(1.0, Amount::Less.of(spring), t0);
        let peak = (1..400).map(|i| a.value(t0 + Duration::from_millis(i * 5))).fold(0.0f32, f32::max);
        assert!(peak <= 1.0 + 1e-4, "no overshoot ({peak})");
        assert!(a.value(t0 + Duration::from_millis(200)) > 0.5, "still about as quick");
        assert!(a.done(t0 + Duration::from_secs(3)));
    }
    #[test]
    fn waits_for_its_delay() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        for m in [Motion::Ease { duration: 1.0, ease: Ease::Linear, delay: 0.5 }, Motion::Spring { duration: 0.4, bounce: 0.3, delay: 0.5 }] {
            let mut a = Anim::still(0.0f32);
            a.retarget(1.0, Some(m), t0);
            assert_eq!(a.value(ms(400)), 0.0, "{m:?} waits");
            assert!(!a.done(ms(400)));
            assert!(a.value(ms(700)) > 0.0, "{m:?} then goes");
            assert!(a.done(ms(5000)) && a.value(ms(5000)) == 1.0);
            // (turned back while it waits: from where it is, after a wait of its own)
            a.retarget(1.0, Some(m), t0);
            a.retarget(2.0, Some(m), ms(300));
            assert_eq!(a.value(ms(700)), 0.0);
        }
        let mut a = Anim::still(0.0f32);
        let m = Some(Motion::Ease { duration: 1.0, ease: Ease::Linear, delay: 0.5 });
        a.retarget(1.0, m, t0);
        assert!((a.value(ms(1000)) - 0.5).abs() < 1e-3);
        // (only a wait: a change that comes later)
        a.retarget(3.0, Some(Motion::Ease { duration: 0.0, ease: Ease::Out, delay: 0.2 }), ms(2000));
        assert_eq!(a.value(ms(2100)), 1.0);
        assert_eq!(a.value(ms(2201)), 3.0);
        // (motion none: at once, with no wait)
        assert_eq!(Amount::None.of(m), None);
    }
    #[test]
    fn fps_steps() {
        let t0 = Instant::now();
        let mut a = Anim::still(0.0f32);
        a.fps = 4.0;
        a.retarget(1.0, Some(Motion::Ease { duration: 1.0, ease: Ease::Linear, delay: 0.0 }), t0);
        assert_eq!(a.value(t0 + Duration::from_millis(200)), 0.0);
        assert!((a.value(t0 + Duration::from_millis(300)) - 0.25).abs() < 1e-4);
    }
}
