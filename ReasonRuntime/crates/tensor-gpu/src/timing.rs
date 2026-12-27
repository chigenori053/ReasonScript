//! One timestamp pair per compute pass (one dispatch). Resolve with the
//! status flags in the same submission and map only once.
use super::*;
use std::cell::RefCell;
use std::collections::BTreeMap;

const MAX_SAMPLES: u32 = wgpu::QUERY_SET_MAX_QUERIES / 2;
pub(super) struct Timer {
    queries: wgpu::QuerySet,
    names: Vec<(wgpu::ComputePipeline, &'static str)>,
    pending: RefCell<Vec<&'static str>>,
    samples: RefCell<BTreeMap<String, Vec<f64>>>,
    dropped: Cell<u64>,
}

impl Timer {
    pub fn new(device: &wgpu::Device, names: Vec<(wgpu::ComputePipeline, &'static str)>) -> Self {
        Self {
            queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("kernel clock"),
                ty: wgpu::QueryType::Timestamp,
                count: 2 * MAX_SAMPLES,
            }),
            names,
            pending: Default::default(),
            samples: Default::default(),
            dropped: Cell::new(0),
        }
    }
    pub fn writes(
        &self,
        pipeline: &wgpu::ComputePipeline,
        params: &[u32; 20],
    ) -> Option<wgpu::ComputePassTimestampWrites<'_>> {
        let name = self.names.iter().find(|(p, _)| p == pipeline)?.1;
        let name = match (name, params[3]) {
            ("simd_matmul", _) if params[6] != 0 => "simd_conv",
            ("optimizer", 0) => "momentum_velocity",
            ("optimizer", 1) => "adam_moment1",
            ("optimizer", 2) => "adam_moment2",
            ("optimizer", 3) => "momentum",
            ("optimizer", _) if params[14] != 0 => "adamw",
            ("optimizer", _) => "adam",
            ("elementwise", 4) => "sgd",
            ("softmax_grad", _) if params[7] != 0 => "log_softmax_grad",
            ("sample_data", 0) => "training_shuffle",
            ("sample_data", 1) => "training_uniform",
            ("sample_data", 2) => "training_augment",
            ("sample_data", 3) => "training_dropout",
            _ => name,
        };
        self.named(name)
    }
    pub fn named(&self, name: &'static str) -> Option<wgpu::ComputePassTimestampWrites<'_>> {
        let mut pending = self.pending.borrow_mut();
        let index = pending.len() as u32;
        if index >= MAX_SAMPLES {
            self.dropped.set(self.dropped.get() + 1);
            return None;
        }
        pending.push(name);
        Some(wgpu::ComputePassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(index * 2),
            end_of_pass_write_index: Some(index * 2 + 1),
        })
    }
}

impl Gpu {
    pub fn kernel_ns(&self) -> Option<BTreeMap<String, Vec<f64>>> {
        self.timer.as_ref().map(|t| t.samples.borrow().clone())
    }
    pub fn timing_dropped(&self) -> u64 {
        self.timer.as_ref().map_or(0, |t| t.dropped.get())
    }

    pub(super) fn read_status(
        &self,
        mut encoder: wgpu::CommandEncoder,
        status: &wgpu::Buffer,
    ) -> Result<Vec<u32>, String> {
        let Some(timer) = &self.timer else {
            return self.read(encoder, status);
        };
        let names = timer.pending.take();
        if names.is_empty() {
            return self.read(encoder, status);
        }
        let bytes = names.len() as u64 * 16;
        let resolved = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("timestamps and status"),
            size: bytes + status.size(),
            usage: Usage::QUERY_RESOLVE | Usage::COPY_DST | Usage::COPY_SRC,
            mapped_at_creation: false,
        });
        encoder.resolve_query_set(&timer.queries, 0..names.len() as u32 * 2, &resolved, 0);
        encoder.copy_buffer_to_buffer(status, 0, &resolved, bytes, status.size());
        let mut words = self.read(encoder, &resolved)?;
        let mut samples = timer.samples.borrow_mut();
        for (name, t) in names.into_iter().zip(words.chunks_exact(4)) {
            let start = t[0] as u64 | ((t[1] as u64) << 32);
            let end = t[2] as u64 | ((t[3] as u64) << 32);
            if end > start && start != 0 {
                samples
                    .entry(name.into())
                    .or_default()
                    .push((end - start) as f64 * self.queue.get_timestamp_period() as f64);
            } else {
                timer.dropped.set(timer.dropped.get() + 1);
            }
        }
        Ok(words.split_off(bytes as usize / 4))
    }
}
#[cfg(unix)]
pub fn thread_cpu_ns() -> Option<u64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes one initialized timespec and retains no pointer.
    let ok = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    (ok == 0).then(|| ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64)
}
