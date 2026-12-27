// A stream serves one request at a time on the worker thread. Only explicitly saved
// training buffers survive the VM. Keep their memory accounting intact.
use super::*;
use std::cell::RefCell;
thread_local! {
    static DEVICE: RefCell<Option<Rc<Gpu>>> = const { RefCell::new(None) };
}
impl Gpu {
    /// Drop cached buffers while wgpu's thread-local lock tracking is still live.
    pub fn release_worker_device() {
        drop(DEVICE.with(RefCell::take));
    }

    pub fn for_request() -> Result<Rc<Self>, String> {
        if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new("--serve")) {
            return Self::new();
        }
        DEVICE.with(|slot| {
            let mut cached = slot.borrow_mut();
            if let Some(gpu) = cached.as_ref().filter(|g| !g.profiling()) {
                gpu.reset_request();
            } else {
                *cached = Some(Self::new()?);
            }
            Ok(cached.as_ref().unwrap().clone())
        })
    }

    fn reset_request(&self) {
        // Mutable state is rebound per request. Verified immutable dataset
        // slots can be leased again while their bound plan remains cached.
        self.reset_pool_stats();
        self.row_key.set([0; 4]);
        self.retry.set(false);
        self.init_us.set(0);
        self.peak.set(self.resident_bytes());
        self.restore_scale(1024., 0);
        for counter in [
            &self.bind_groups_reused,
            &self.bind_groups_created,
            &self.compiled_copy_bytes,
            &self.dataset_view_bytes,
            &self.prefetch_hits,
            &self.prefetch_started,
            &self.dataset_view_hits,
            &self.dataset_reuse_bytes,
            &self.state_reuse_bytes,
            &self.schedule_rebases,
            &self.cross_entropy_backward_fusions,
            &self.compiled_encode_ns,
            &self.memory_evictions,
            &self.compiled_cache_hits,
            &self.compiled_prepare_ns,
            &self.compiled_steps,
            &self.compiled_runs,
            &self.compiled_fallbacks,
            &self.wait_ns,
            &self.fused_updates,
            &self.graph_captures,
            &self.graph_replays,
            &self.reverse_reuses,
            &self.recovery_released,
            &self.planned_bytes,
            &self.merged_passes,
            &self.waits,
            &self.async_submissions,
            &self.loader_batches,
            &self.scale_retries,
            &self.scale_growths,
            &self.scale_decisions,
            &self.packed,
            &self.mse_fusions,
            &self.cross_entropy_fusions,
            &self.tiled_convolutions,
            &self.backward_passes,
            &self.optimizer_steps,
            &self.conv_fusions,
            &self.linear_fusions,
            &self.fusions,
            &self.operations,
            &self.batches,
            &self.reductions,
            &self.dispatches,
            &self.uploads,
            &self.readbacks,
            &self.loop_steps,
            &self.rows,
            &self.adjustments,
            &self.interval_peak,
            &self.interval_start,
            &self.activation_saved,
            &self.simd_dispatches,
            &self.tune_hits,
            &self.specialized,
            &self.half_grad,
            &self.cnn_steps,
            &self.cnn_submissions,
            &self.simd_grad,
            &self.tunes,
            &self.small_tiles,
            &self.simd_conv,
            &self.cache_hits,
        ] {
            counter.set(0);
        }
    }

    pub fn restore_scale(&self, scale: f32, stable: u32) {
        if self.native_half {
            self.loss_scale.set(scale);
            self.stable.set(stable);
            self.queue.write_buffer(
                &self.scaling,
                0,
                bytemuck::cast_slice(&[scale.to_bits(), stable]),
            );
        }
    }
}
