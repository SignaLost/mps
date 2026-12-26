//! With MPS_STATS=1: what each step of a frame takes on the graphics card, said every two seconds. A step is what was
//! recorded since the mark before it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

const MARKS: u32 = 256;

pub struct Timing {
    set: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    period_ns: f64,
    names: Vec<String>,
    /// this frame is measured (the last one's numbers have been read)
    on: bool,
    mapped: Arc<AtomicBool>,
    waiting: bool,
    /// ms, and how often, by step
    sums: BTreeMap<String, (f64, u32)>,
    frames: u32,
    /// frames drawn, measured or not
    drawn: u32,
    since: Instant,
}

impl Timing {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Timing> {
        if std::env::var_os("MPS_STATS").is_none() || !device.features().contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS) {
            return None;
        }
        let buffer = |usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some("mps timing"), size: MARKS as u64 * 8, usage, mapped_at_creation: false });
        Some(Timing {
            set: device.create_query_set(&wgpu::QuerySetDescriptor { label: Some("mps timing"), ty: wgpu::QueryType::Timestamp, count: MARKS }),
            resolve: buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
            read: buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
            period_ns: queue.get_timestamp_period() as f64,
            names: vec![],
            on: false,
            mapped: Default::default(),
            waiting: false,
            sums: BTreeMap::new(),
            frames: 0,
            drawn: 0,
            since: Instant::now(),
        })
    }

    pub fn begin(&mut self, device: &wgpu::Device, enc: &mut wgpu::CommandEncoder) {
        let _ = device.poll(wgpu::PollType::Poll);
        self.drawn += 1;
        if self.waiting && self.mapped.swap(false, Ordering::Acquire) {
            if let Ok(d) = self.read.slice(..).get_mapped_range() {
                let at = |i: usize| u64::from_le_bytes(d[i * 8..i * 8 + 8].try_into().unwrap());
                for (i, name) in self.names.iter().enumerate() {
                    let s = self.sums.entry(name.clone()).or_default();
                    s.0 += at(i + 1).saturating_sub(at(i)) as f64 * self.period_ns / 1e6;
                    s.1 += 1;
                }
                self.frames += 1;
            }
            self.read.unmap();
            self.waiting = false;
        }
        if self.since.elapsed().as_secs() >= 2 && self.frames > 0 {
            let n = self.frames as f64;
            let all: f64 = self.sums.values().map(|s| s.0).sum();
            let steps: Vec<String> = self.sums.iter().map(|(k, (ms, times))| format!("{k} {:.2} ({:.1}x)", ms / n, *times as f64 / n)).collect();
            println!("[mps] graphics card, ms a frame: {:.2} in all, {:.0} frames/s; {}", all / n, self.drawn as f64 / self.since.elapsed().as_secs_f64(), steps.join(", "));
            self.drawn = 0;
            self.sums.clear();
            self.frames = 0;
            self.since = Instant::now();
        }
        self.on = !self.waiting;
        if self.on {
            self.names.clear();
            enc.write_timestamp(&self.set, 0);
        }
    }

    pub fn mark(&mut self, enc: &mut wgpu::CommandEncoder, name: &str) {
        if self.on && self.names.len() + 1 < MARKS as usize {
            self.names.push(name.into());
            enc.write_timestamp(&self.set, self.names.len() as u32);
        }
    }

    /// after the frame's last step; what's returned is done once that's sent
    pub fn end(&mut self, enc: &mut wgpu::CommandEncoder) -> Option<impl FnOnce(&wgpu::Queue) + 'static> {
        if !self.on || self.names.is_empty() {
            return None;
        }
        let n = self.names.len() as u32 + 1;
        enc.resolve_query_set(&self.set, 0..n, &self.resolve, 0);
        enc.copy_buffer_to_buffer(&self.resolve, 0, &self.read, 0, n as u64 * 8);
        self.waiting = true;
        self.on = false;
        let (read, mapped) = (self.read.clone(), self.mapped.clone());
        Some(move |_: &wgpu::Queue| read.slice(..).map_async(wgpu::MapMode::Read, move |r| mapped.store(r.is_ok(), Ordering::Release)))
    }
}
