//! Per-device exact-size storage cache. Never pool staging or uniform buffers.
use super::*;

pub const RESIDENT_LIMIT: u64 = 512 * 1024 * 1024;

const CACHE_SLOTS: usize = 64;

#[derive(Default)]
pub(super) struct Pool {
    free: Vec<wgpu::Buffer>,
    bytes: u64,
    hits: u64,
    misses: u64,
}

impl Gpu {
    pub fn cache_limit(&self) -> u64 {
        self.cache_budget
    }
    pub(super) fn reset_pool_stats(&self) {
        let mut pool = self.pool.borrow_mut();
        pool.hits = 0;
        pool.misses = 0;
    }
    // Cache admission favors retained graph bindings over unbound buffers.
    // Under live allocation pressure, return free storage first, then retire
    // the oldest plans. Never invalidate a borrowed plan mid-encoding.
    pub(super) fn cache_room(&self, extra: u64) -> u64 {
        self.cache_budget.min(
            RESIDENT_LIMIT.saturating_sub(self.resident_bytes() + self.cache_bytes.get() + extra),
        )
    }
    pub(super) fn account_graphs(&self, bytes: u64) {
        self.graph_held.set(bytes);
        self.trim_pool(self.cache_room(0).saturating_sub(bytes));
    }
    fn trim_pool(&self, limit: u64) {
        let mut pool = self.pool.borrow_mut();
        while pool.bytes > limit {
            let buffer = pool.free.pop().unwrap();
            pool.bytes -= buffer.size();
            self.memory_evictions.set(self.memory_evictions.get() + 1);
        }
    }
    pub fn pool_stats(&self) -> (u64, u64, u64) {
        let pool = self.pool.borrow();
        (pool.hits, pool.misses, pool.bytes)
    }

    pub(super) fn recycle(&self, buffer: &wgpu::Buffer) {
        let mut pool = self.pool.borrow_mut();
        if pool.free.len() < CACHE_SLOTS
            && pool.bytes + buffer.size() + self.graph_held.get() <= self.cache_room(0)
        {
            pool.bytes += buffer.size();
            pool.free.push(buffer.clone());
        }
    }

    pub(super) fn storage(
        &self,
        size: u64,
        contents: Option<&[u8]>,
    ) -> Result<wgpu::Buffer, String> {
        self.check_storage(size)?;
        let room = self.cache_room(size);
        if self.graph_held.get() > room {
            if let Ok(mut graphs) = self.graphs.try_borrow_mut() {
                self.memory_evictions
                    .set(self.memory_evictions.get() + graphs.trim(room));
                self.graph_held.set(graphs.total_bytes());
            }
        }
        let mut pool = self.pool.borrow_mut();
        // Queue writes precede the entire submission, including earlier steps
        // which may still read a recycled buffer.
        if let Some(slot) = pool
            .free
            .iter()
            .rposition(|b| b.size() == size && (contents.is_none() || !self.group_open.get()))
        {
            let buffer = pool.free.swap_remove(slot);
            pool.bytes -= size;
            pool.hits += 1;
            if let Some(bytes) = contents {
                self.queue.write_buffer(&buffer, 0, bytes);
            }
            return Ok(buffer);
        }
        pool.misses += 1;
        while pool.bytes + self.graph_held.get() > room {
            let Some(buffer) = pool.free.pop() else {
                break;
            };
            pool.bytes -= buffer.size();
            self.memory_evictions.set(self.memory_evictions.get() + 1);
        }
        let usage = Usage::STORAGE | Usage::COPY_SRC | Usage::COPY_DST;
        Ok(match contents {
            Some(contents) => self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: None,
                    contents,
                    usage,
                }),
            None => self.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size,
                usage,
                mapped_at_creation: false,
            }),
        })
    }
}
