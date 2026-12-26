//! What a frame sends to the graphics card, in as few pieces as can be. Each submission takes a command encoder,
//! and wgpu keeps every encoder with the command buffers of the largest frame it ever recorded (about 100 KB each on
//! RADV): sent one by one, the passes of a frame with panels open came to hundreds of megabytes that stayed.
//!
//! Vello writes its buffers through the queue, which happens before anything in the next submission: there can be
//! only one of its scenes in each.

use std::cell::RefCell;
use std::rc::Rc;

type Then = Box<dyn FnOnce(&wgpu::Queue)>;

pub struct Sends {
    device: wgpu::Device,
    queue: wgpu::Queue,
    open: Option<wgpu::CommandEncoder>,
    /// there's a scene of Vello's in it
    scene: bool,
    then: Vec<Then>,
    timing: Option<super::timing::Timing>,
}

pub type Shared = Rc<RefCell<Sends>>;

impl Sends {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Shared {
        let timing = super::timing::Timing::new(&device, &queue);
        Rc::new(RefCell::new(Sends { device, queue, open: None, scene: false, then: vec![], timing }))
    }

    /// for passes that read nothing written through the queue but what's theirs alone, once a frame
    pub fn encoder(&mut self) -> &mut wgpu::CommandEncoder {
        self.open.get_or_insert_with(|| self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("mps") }))
    }

    /// for one of Vello's scenes. Ask for it before Vello writes anything
    pub fn scene(&mut self) -> &mut wgpu::CommandEncoder {
        if self.scene {
            self.send();
        }
        self.scene = true;
        self.encoder()
    }

    /// what's done once what's recorded so far is sent
    pub fn then(&mut self, f: impl FnOnce(&wgpu::Queue) + 'static) {
        self.then.push(Box::new(f));
    }

    /// a frame's first step begins (these three only do anything with MPS_STATS=1: see timing.rs)
    pub fn begin_timing(&mut self) {
        if let Some(mut t) = self.timing.take() {
            let device = self.device.clone();
            t.begin(&device, self.encoder());
            self.timing = Some(t);
        }
    }
    /// what was recorded since the last mark is this step
    pub fn mark(&mut self, step: &str) {
        if let Some(mut t) = self.timing.take() {
            t.mark(self.encoder(), step);
            self.timing = Some(t);
        }
    }
    pub fn end_timing(&mut self) {
        if let Some(mut t) = self.timing.take() {
            if let Some(f) = t.end(self.encoder()) {
                self.then(f);
            }
            self.timing = Some(t);
        }
    }

    pub fn send(&mut self) {
        self.scene = false;
        if let Some(e) = self.open.take() {
            self.queue.submit([e.finish()]);
        }
        for f in self.then.drain(..) {
            f(&self.queue);
        }
    }
}
