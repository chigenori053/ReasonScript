//! Bounded lookahead for immutable training files. Worker threads own
//! only a device clone and newly allocated storage, never VM handles.
use super::*;
use std::{
    path::{Path, PathBuf},
    thread::JoinHandle,
};
type Ready = ([u8; 32], Vec<usize>, wgpu::Buffer, Option<Vec<f64>>);
pub(super) struct Pending {
    path: PathBuf,
    reserved: u64,
    task: Option<JoinHandle<Option<Ready>>>,
}
impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(job) = self.task.take() {
            let _ = job.join();
        }
    }
}
impl Gpu {
    pub fn prefetch_bytes(&self) -> u64 {
        self.pending_files.borrow().iter().map(|p| p.reserved).sum()
    }
    pub fn prefetch(
        &self,
        path: PathBuf,
        bytes: u64,
        load: impl FnOnce() -> Option<([u8; 32], Vec<usize>, Vec<f64>)> + Send + 'static,
    ) {
        if self.budget.is_some()
            || bytes == 0
            || bytes > self.device.limits().max_storage_buffer_binding_size as u64
            || bytes > 40_000_000 + 65536
            || self.pending_files.borrow().iter().any(|p| p.path == path)
            || std::env::var("REASONSCRIPT_GPU_PREFETCH").as_deref() == Ok("0")
        {
            return;
        }
        if self.pending_files.borrow().len() >= 2 {
            self.pending_files.borrow_mut().remove(0);
        }
        if self.cache_room(bytes) < self.graph_held.get() + self.pool_stats().2
            || self.resident_bytes() + self.cache_bytes.get() + bytes > RESIDENT_LIMIT
        {
            return;
        }
        let half = self.half_storage;
        let device = self.device.clone();
        let Ok(job) = std::thread::Builder::new()
            .name("tensor-prefetch".into())
            .spawn(move || {
                let (key, shape, data) = load()?;
                if data.is_empty()
                    || data.len() > 10_000_000
                    || (if half {
                        data.len().div_ceil(2)
                    } else {
                        data.len()
                    }) as u64
                        * 4
                        > bytes
                    || !data.iter().all(|x| x.is_finite())
                {
                    return None;
                }
                let mut bits = Vec::new();
                let floats;
                let contents = if half {
                    bits.reserve(data.len().next_multiple_of(2));
                    for &value in &data {
                        let x = half::f16::from_f32(value as f32);
                        if !x.is_finite() {
                            return None;
                        }
                        bits.push(x.to_bits());
                    }
                    if bits.len() % 2 != 0 {
                        bits.push(0);
                    }
                    bytemuck::cast_slice(&bits)
                } else {
                    floats = data.iter().map(|&x| x as f32).collect::<Vec<_>>();
                    bytemuck::cast_slice(&floats)
                };
                let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("prefetched tensor"),
                    contents,
                    usage: Usage::STORAGE | Usage::COPY_SRC | Usage::COPY_DST,
                });
                Some((key, shape, buffer, half.then_some(data)))
            })
        else {
            return;
        };
        self.pending_files.borrow_mut().push(Pending {
            path,
            reserved: bytes,
            task: Some(job),
        });
        self.account_peak();
        self.prefetch_started.set(self.prefetch_started.get() + 1);
    }
    pub fn take_file(
        self: &Rc<Self>,
        path: &Path,
        key: [u8; 32],
    ) -> Option<(Vec<usize>, DeviceTensor, Option<Vec<f64>>)> {
        let mut files = self.pending_files.borrow_mut();
        let pos = files.iter().position(|p| p.path == path)?;
        let mut pending = files.remove(pos);
        drop(files);
        let (expected, shape, buffer, original) = pending.task.take()?.join().ok()??;
        if expected != key {
            return None;
        }
        self.prefetch_hits.set(self.prefetch_hits.get() + 1);
        self.uploads.set(self.uploads.get() + 1);
        let mut t = self.track(buffer);
        if let Some(data) = &original {
            t.half_len = Some(data.len());
            self.half_bytes.set(self.half_bytes.get() + t.buffer.size());
        }
        Some((shape, t, original))
    }
}
