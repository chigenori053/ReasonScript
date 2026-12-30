//! Per-VM placement. Automatic mode never initializes an adapter for small jobs.
use crate::{
    ir::{Expr, Instruction},
    RuntimeError,
};
use reasonscript_tensor_gpu::{Command, DispatchError, Gpu, Op};
use std::{
    cell::{Cell, OnceCell, RefCell},
    rc::Rc,
};

#[derive(Default)]
struct Batch {
    recording: bool,
    reverse: bool,
    combined: bool,
    commands: Vec<Command>,
    recovery: Option<reasonscript_tensor_gpu::Recovery>,
    spans: Vec<Option<serde_json::Value>>,
    current: Option<serde_json::Value>,
}

#[derive(Default)]
struct Group {
    encoder: Option<reasonscript_tensor_gpu::StepGroup>,
    batches: Vec<(Batch, u64)>,
}
struct Capture {
    first: i64,
    count: usize,
    parameters: usize,
    samplers: Vec<bool>,
    offsets: Vec<Vec<usize>>,
}
pub(crate) struct Session {
    group: RefCell<Group>,
    width: usize,
    grouped: Cell<u64>,
    request: RefCell<Option<Capture>>,
    executed: Cell<bool>,
    compile: bool,
    batch: RefCell<Batch>,
    pending: RefCell<Option<(reasonscript_tensor_gpu::Flight, Batch)>>,
    steps: RefCell<Vec<(reasonscript_tensor_gpu::Flight, Batch, u64)>>,
    pipelined: Cell<u64>,
    pipeline: bool,
    asynchronous: bool,
    automatic: bool,
    budget: Rc<reasonscript_tensor_gpu::Budget>,
    adapter: OnceCell<Result<Rc<Gpu>, String>>,
    combined: Cell<u64>,
    joined: Cell<u64>,
    cpu: Cell<u64>,
}

fn prefer_gpu(op: Op, elements: usize, resident: bool) -> bool {
    if resident {
        return true;
    }
    match op {
        Op::Matmul { m, k, n } | Op::Linear { m, k, n, .. } => {
            m.min(n) >= 16 && m.saturating_mul(k).saturating_mul(n) >= 1024usize.pow(3)
        }
        Op::Conv2d { window, groups } => {
            elements
                .saturating_mul(window.input[1] / groups)
                .saturating_mul(window.kernel[0])
                .saturating_mul(window.kernel[1])
                >= 262_144
        }
        Op::Pool2d { window, .. } => window.input.iter().product::<usize>() >= 65_536,
        Op::Transpose(_) => elements >= 65_536,
        Op::Reduce { width, .. } => elements.saturating_mul(width) >= 65_536,
        // Upload and readback dominate a standalone clamp on host data.
        Op::SampleData { .. } => elements >= 4096,
        Op::Relu | Op::ScaleLoss | Op::Unscale => false,
        Op::GatherRows { rows, width } | Op::BatchRows { rows, width, .. } => {
            rows.saturating_mul(width) >= 65536
        }
        Op::Log | Op::Negate | Op::LogGrad | Op::Update(_) | Op::Subtract | Op::Sgd(_) => {
            elements >= 65536
        }
        Op::MatmulGrad { .. }
        | Op::ConvGrad { .. }
        | Op::PoolGrad { .. }
        | Op::SoftmaxGrad { .. }
        | Op::ExpandGrad { .. }
        | Op::ReluGrad => false,
        Op::BatchNorm { .. } | Op::Add | Op::Multiply | Op::BiasAdd { .. } | Op::Softmax { .. } => {
            elements >= 65_536
        }
    }
}

impl Session {
    #[cfg(test)]
    pub fn new(automatic: bool) -> Result<Self, String> {
        Self::with_budget(automatic, Rc::default())
    }

    pub fn with_budget(
        automatic: bool,
        budget: Rc<reasonscript_tensor_gpu::Budget>,
    ) -> Result<Self, String> {
        let session = Self {
            automatic,
            request: RefCell::new(None),
            executed: Cell::new(false),
            budget: budget.clone(),
            compile: std::env::var("REASONSCRIPT_GPU_COMPILE").as_deref() != Ok("0"),
            group: Default::default(),
            width: std::env::var("REASONSCRIPT_GPU_STEPS")
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(4)
                .clamp(1, 8),
            grouped: Cell::new(0),
            batch: Default::default(),
            pending: Default::default(),
            steps: Default::default(),
            pipelined: Cell::new(0),
            pipeline: std::env::var("REASONSCRIPT_GPU_PIPELINE").as_deref() != Ok("0"),
            asynchronous: !budget.enabled()
                && std::env::var("REASONSCRIPT_GPU_ASYNC").as_deref() != Ok("0"),
            adapter: OnceCell::new(),
            combined: Cell::new(0),
            joined: Cell::new(0),
            cpu: Cell::new(0),
        };
        if !automatic {
            session
                .adapter
                .get_or_init(|| Gpu::for_budget(&budget))
                .as_ref()
                .map_err(Clone::clone)?;
        }
        Ok(session)
    }

    pub fn policy(&self) -> &'static str {
        if self.automatic {
            "auto"
        } else {
            "gpu"
        }
    }

    pub fn select(
        &self,
        op: Op,
        elements: usize,
        resident: bool,
        extra_bytes: u64,
    ) -> Result<Option<&Rc<Gpu>>, String> {
        if !self.automatic || prefer_gpu(op, elements, resident) {
            if let Ok(gpu) = self.adapter.get_or_init(|| Gpu::for_budget(&self.budget)) {
                if !gpu.supports_dispatch(op, elements) {
                    if self.automatic {
                        self.cpu.set(self.cpu.get() + 1);
                        return Ok(None);
                    }
                    return Err("GPU dispatch limit exceeded".into());
                }
                if gpu.resident_bytes().saturating_add(extra_bytes)
                    <= reasonscript_tensor_gpu::RESIDENT_LIMIT
                {
                    return Ok(Some(gpu));
                }
                if !self.automatic {
                    return Err("GPU residency budget exceeded".into());
                }
            }
        }
        self.cpu.set(self.cpu.get() + 1);
        Ok(None)
    }

    pub fn set_span(&self, span: Option<&serde_json::Value>) {
        let mut batch = self.batch.borrow_mut();
        if batch.recording {
            batch.current = span.cloned();
        }
    }

    // Only simple assignments may cross an instruction boundary. Calls,
    // control flow and side effects must observe all earlier diagnostics.
    pub fn begin(&self, instruction: &Instruction) -> Result<(), RuntimeError> {
        // Only defer a reverse pass when the VM owns its instruction boundary.
        // A direct API call must return a usable result immediately.
        if let Instruction::Assign { expr, .. } = instruction {
            match expr {
                Expr::CallTensor {
                    function_id,
                    source_span,
                    ..
                } if matches!(function_id.as_str(), "tensor.grad" | "grad") => {
                    // Keep CNN activations on the same command graph. The
                    // adjoint records dependencies without reading the host.
                    if !self
                        .batch
                        .borrow()
                        .commands
                        .iter()
                        .any(Command::convolution_node)
                        || self.batch.borrow().reverse
                    {
                        self.launch_forward()?;
                    }
                    let mut batch = self.batch.borrow_mut();
                    batch.recording = true;
                    batch.current = source_span.clone();
                    return Ok(());
                }
                Expr::CallOptimizer {
                    arguments,
                    source_span,
                    ..
                } if arguments.iter().all(|a| match a {
                    Expr::Const { .. } | Expr::Local { .. } => true,
                    Expr::Binary { .. } if self.request.borrow().is_some() => Self::metadata(a),
                    Expr::Index {
                        collection, index, ..
                    } => {
                        matches!(collection.as_ref(), Expr::Local { .. })
                            && matches!(index.as_ref(), Expr::Const { .. } | Expr::Local { .. })
                    }
                    _ => false,
                }) =>
                {
                    let mut batch = self.batch.borrow_mut();
                    batch.recording = true;
                    batch.current = source_span.clone();
                    return Ok(());
                }
                _ => {}
            }
        }
        if let Instruction::Assign {
            expr:
                Expr::CallTensor {
                    function_id,
                    arguments,
                    source_span,
                },
            ..
        } = instruction
        {
            fn supported(name: &str, arguments: &[Expr]) -> bool {
                let mut pending = vec![(name, arguments)];
                while let Some((name, arguments)) = pending.pop() {
                    if !matches!(
                        name.strip_prefix("tensor.").unwrap_or(name),
                        "matmul"
                            | "subtract"
                            | "add"
                            | "multiply"
                            | "sum"
                            | "mean"
                            | "log"
                            | "negate"
                            | "relu"
                            | "softmax"
                            | "linear"
                            | "conv2d"
                            | "max_pool2d"
                            | "avg_pool2d"
                            | "random_normal"
                            | "random_permutation"
                            | "gather"
                            | "narrow"
                            | "transpose"
                    ) || !arguments.iter().all(|arg| match arg {
                        Expr::Local { .. } | Expr::Const { .. } => true,
                        Expr::CallFoundation {
                            function_id,
                            arguments,
                            ..
                        } if name == "tensor.narrow" && function_id == "math.min" => {
                            arguments.iter().all(Session::metadata)
                        }
                        Expr::Binary { .. } if name == "tensor.narrow" => Session::metadata(arg),
                        Expr::Array { elements, .. } => elements
                            .iter()
                            .all(|e| matches!(e, Expr::Const { .. } | Expr::Local { .. })),
                        Expr::CallTensor {
                            function_id,
                            arguments,
                            ..
                        } => {
                            pending.push((function_id.as_str(), arguments.as_slice()));
                            true
                        }
                        _ => false,
                    }) {
                        return false;
                    }
                }
                true
            }
            if supported(function_id, arguments) {
                let mut batch = self.batch.borrow_mut();
                batch.recording = true;
                batch.current = source_span.clone();
                return Ok(());
            }
        }
        match instruction {
            Instruction::Assign { expr, .. } if Self::metadata(expr) => self.checkpoint(),
            Instruction::TraceLoopStart { .. } | Instruction::TraceLoopEnd { .. } => {
                self.checkpoint()
            }
            _ => self.flush(),
        }
    }

    // Only cross control flow with no host tensor reads or external calls.
    pub fn metadata(expr: &Expr) -> bool {
        expr.all_nodes(|node| match node {
            Expr::Const { .. }
            | Expr::Local { .. }
            | Expr::Binary { .. }
            | Expr::Comparison { .. }
            | Expr::Index { .. } => true,
            Expr::CallTensor { function_id, .. } => matches!(
                function_id.strip_prefix("tensor.").unwrap_or(function_id),
                "cast" | "parameter" | "detach"
            ),
            _ => false,
        })
    }

    pub fn starting_backward(&self) -> bool {
        // At this point the old loss and its tape have left the VM roots.
        for (prior, _) in &mut self.group.borrow_mut().batches {
            if let Some(plan) = &mut prior.recovery {
                plan.prune();
            }
        }
        for (_, prior, _) in self.steps.borrow_mut().iter_mut() {
            if let Some(plan) = &mut prior.recovery {
                plan.prune();
            }
        }
        let b = self.batch.borrow();
        b.recording
            && !b.reverse
            && (b.commands.is_empty() || b.commands.iter().any(Command::convolution_node))
    }

    pub fn backward(&self, commands: Vec<Command>) -> Result<(), RuntimeError> {
        let mut batch = self.batch.borrow_mut();
        let span = batch.current.take();
        batch.reverse = true;
        if !batch.commands.is_empty() {
            self.joined.set(self.joined.get() + 1);
        }
        let size = batch.commands.len() + commands.len();
        batch.spans.resize(size, span);
        batch.commands.extend(commands);
        if !batch.recording {
            drop(batch);
            self.flush()?;
        }
        Ok(())
    }

    pub fn update(&self, cmd: Command) -> Result<(), RuntimeError> {
        let mut b = self.batch.borrow_mut();
        b.combined = b.reverse;
        drop(b);
        self.enqueue(cmd)
    }

    pub fn enqueue(&self, cmd: Command) -> Result<(), RuntimeError> {
        let mut batch = self.batch.borrow_mut();
        let span = batch.current.take();
        batch.commands.push(cmd);
        batch.spans.push(span);
        // Release dead intermediates in long forward chains early enough
        // for later allocations in this same graph to use the pool.
        if !batch.reverse && batch.commands.len() % 8 == 0 {
            self.active().unwrap().plan_storage(&mut batch.commands);
        }
        if !batch.recording
            || (batch.commands.len() >= 32 && !batch.commands.iter().any(Command::convolution_node))
        {
            drop(batch);
            self.flush()?;
        }
        Ok(())
    }

    fn located(batch: &Batch, err: DispatchError) -> RuntimeError {
        match err {
            DispatchError::NonFinite { index, slot } => {
                let mut error = RuntimeError::new(
                    "TSF-010",
                    format!("Tensor contains a non-finite value at flattened index {index}"),
                );
                error.source_location = batch.spans[slot].clone();
                error
            }
            DispatchError::Device(e) => RuntimeError::new("RT-GPU-002", e),
        }
    }

    // Keep per-step diagnostics and rollback boundaries in submission order.
    fn submit_group(&self) {
        let Group { encoder, batches } = self.group.take();
        if let Some(group) = encoder {
            if batches.len() > 1 {
                self.grouped.set(self.grouped.get() + 1);
            }
            self.steps.borrow_mut().extend(
                group
                    .launch()
                    .into_iter()
                    .zip(batches)
                    .map(|(f, (b, n))| (f, b, n)),
            );
        }
    }

    fn launch_forward(&self) -> Result<(), RuntimeError> {
        self.submit_group();
        if !self.asynchronous
            || self.pending.borrow().is_some()
            || self.batch.borrow().reverse
            || self.batch.borrow().commands.is_empty()
            || self.active().is_none_or(|g| g.profiling())
        {
            return self.flush();
        }
        let mut batch = self.batch.take();
        self.active().unwrap().plan_storage(&mut batch.commands);
        let flight = self
            .active()
            .unwrap()
            .launch(&batch.commands)
            .map_err(|e| Self::located(&batch, e))?;
        // Submitted storage may be recycled in queue order. Keep diagnostic spans.
        if !self.active().unwrap().native_half || self.steps.borrow().is_empty() {
            batch.commands.clear();
        }
        self.pending.replace(Some((flight, batch)));
        Ok(())
    }

    pub fn can_compile(&self) -> bool {
        self.compile && !self.automatic && self.width > 1 && self.pipeline && self.asynchronous
    }
    pub fn compact_tape(&self) {
        if let Some(gpu) = self.active() {
            gpu.plan_storage(&mut self.batch.borrow_mut().commands);
        }
    }
    pub fn capture(
        &self,
        first: i64,
        count: usize,
        parameters: usize,
        samplers: Vec<bool>,
        offsets: Vec<Vec<usize>>,
    ) -> Result<(), RuntimeError> {
        self.flush()?;
        self.request.replace(Some(Capture {
            first,
            count,
            parameters,
            samplers,
            offsets,
        }));
        self.executed.set(false);
        Ok(())
    }
    pub fn compiled(&self) -> bool {
        self.request.take();
        self.executed.replace(false)
    }

    pub fn checkpoint(&self) -> Result<(), RuntimeError> {
        if self.batch.borrow().commands.is_empty() && self.pending.borrow().is_none() {
            self.batch.borrow_mut().recording = false;
            return Ok(());
        }
        if self.request.borrow().is_some()
            || !self.pipeline
            || !self.asynchronous
            || !self.batch.borrow().combined
            || self.active().is_none_or(|gpu| gpu.profiling())
        {
            return self.flush();
        }
        let gpu = self.active().unwrap();
        let mut batch = self.batch.take();
        gpu.plan_storage(&mut batch.commands);
        let previous = gpu.optimizer_steps();
        if self.width > 1
            && self.pending.borrow().is_none()
            && batch.commands.iter().any(Command::convolution_node)
        {
            let mut group = self.group.borrow_mut();
            group
                .encoder
                .get_or_insert_with(|| reasonscript_tensor_gpu::StepGroup::new(gpu))
                .push(&batch.commands)
                .map_err(|e| Self::located(&batch, e))?;
            if gpu.native_half {
                batch.recovery = Some(gpu.checkpoint_reverse(std::mem::take(&mut batch.commands)));
            } else {
                batch.commands.clear();
            }
            group.batches.push((batch, previous));
            self.combined.set(self.combined.get() + 1);
            self.pipelined.set(self.pipelined.get() + 1);
            let count = group.batches.len();
            drop(group);
            // Allow the preceding submission to execute while the VM
            // records another, bounding memory retained for replay.
            // Packed activations already reduce forward memory. Avoid
            // retaining another full set of FP32 master weights and moments.
            let limit = if !gpu.native_half {
                16
            } else if gpu.half_bytes.get() > 0 {
                2
            } else {
                4
            };
            if count + self.steps.borrow().len() >= limit {
                self.drain_steps()?;
            } else if count >= self.width.min(if gpu.native_half { 2 } else { 8 }) {
                self.submit_group();
            }
            return Ok(());
        }
        self.submit_group();
        let flight = gpu
            .launch(&batch.commands)
            .map_err(|e| Self::located(&batch, e))?;
        // A joined graph retains both halves for recovery. Keep the same
        // two-step mixed-precision window as separate forward/backward flights.
        let limit = if !gpu.native_half {
            8
        } else if batch.commands.iter().any(Command::convolution_node) {
            2
        } else {
            4
        };
        if gpu.native_half {
            batch.recovery = Some(gpu.checkpoint_reverse(std::mem::take(&mut batch.commands)));
        } else {
            batch.commands.clear();
        }
        let mut steps = self.steps.borrow_mut();
        if let Some((forward, spans)) = self.pending.take() {
            steps.push((forward, spans, previous));
        }
        steps.push((flight, batch, previous));
        self.combined.set(self.combined.get() + 1);
        self.pipelined.set(self.pipelined.get() + 1);
        // Bound outstanding status buffers even in a long CPU-only loop.
        if steps.len() >= limit {
            drop(steps);
            self.drain_steps()?;
        }
        Ok(())
    }

    fn drain_steps(&self) -> Result<bool, RuntimeError> {
        self.submit_group();
        let mut replay = false;
        for (flight, mut batch, previous) in self.steps.take() {
            let gpu = self.active().unwrap();
            let retries = gpu.scale_retries.get();
            let status = if replay { Ok(()) } else { flight.finish(gpu) };
            if replay || status.is_err() {
                if let Some(plan) = batch.recovery.take() {
                    batch.commands = gpu
                        .restore_reverse(plan)
                        .map_err(|e| Self::located(&batch, e))?;
                }
            }
            let result = match (replay, batch.reverse) {
                (true, true) => gpu.submit_backward(&batch.commands),
                (true, false) => gpu.submit(&batch.commands),
                (false, true) => gpu.finish_backward(&batch.commands, previous, status),
                (false, false) => status,
            };
            result.map_err(|e| Self::located(&batch, e))?;
            replay |= retries != gpu.scale_retries.get();
        }
        Ok(replay)
    }

    pub fn flush(&self) -> Result<(), RuntimeError> {
        let replay = self.drain_steps()?;
        let mut batch = self.batch.take();
        let mut pending = self.pending.take();
        if replay {
            if let Some((_, forward)) = pending.take() {
                self.active()
                    .unwrap()
                    .submit(&forward.commands)
                    .map_err(|e| Self::located(&forward, e))?;
            }
        }
        if batch.commands.is_empty() && pending.is_none() {
            return Ok(());
        }
        let gpu = self.active().expect("GPU work requires a device");
        gpu.plan_storage(&mut batch.commands);
        if batch.combined {
            self.combined.set(self.combined.get() + 1);
        }
        if let Some(Capture {
            first,
            count,
            parameters,
            samplers,
            offsets,
        }) = self.request.take()
        {
            if batch.combined
                && pending.is_none()
                && batch.commands.iter().any(Command::convolution_node)
                && gpu
                    .repeat_training(
                        &batch.commands,
                        first,
                        count,
                        parameters,
                        &samplers,
                        &offsets,
                    )
                    .map_err(|e| RuntimeError::new("RT-GPU-002", e))?
            {
                self.joined.set(self.joined.get() + count as u64 - 1);
                self.combined.set(self.combined.get() + count as u64 - 1);
                if count > 1 {
                    self.grouped.set(self.grouped.get() + 1);
                }
                self.executed.set(true);
                return Ok(());
            }
        }
        let result = if batch.reverse {
            gpu.submit_backward(&batch.commands)
        } else {
            gpu.submit(&batch.commands)
        };
        if let Some((flight, forward)) = pending {
            flight.finish(gpu).map_err(|e| Self::located(&forward, e))?;
        }
        result.map_err(|e| Self::located(&batch, e))?;
        Ok(())
    }

    pub fn active(&self) -> Option<&Rc<Gpu>> {
        self.adapter.get().and_then(|r| r.as_ref().ok())
    }

    pub fn metrics(&self) -> serde_json::Value {
        let gpu = self.adapter.get().and_then(|result| result.as_ref().ok());
        let (hits, misses, pooled) = gpu.map_or((0, 0, 0), |g| g.pool_stats());
        serde_json::json!({
            "bind_groups_reused":gpu.map_or(0,|g|g.bind_groups_reused.get()),
            "bind_groups_created":gpu.map_or(0,|g|g.bind_groups_created.get()),
            "compiled_copy_bytes":gpu.map_or(0,|g|g.compiled_copy_bytes.get()),
            "dataset_view_bytes":gpu.map_or(0,|g|g.dataset_view_bytes.get()),
            "prefetch_hits":gpu.map_or(0,|g|g.prefetch_hits.get()),
            "prefetch_started":gpu.map_or(0,|g|g.prefetch_started.get()),
            "prefetch_reserved_bytes":gpu.map_or(0,|g|g.prefetch_bytes()),
            "dataset_view_hits":gpu.map_or(0,|g|g.dataset_view_hits.get()),
            "dataset_reuse_bytes":gpu.map_or(0,|g|g.dataset_reuse_bytes.get()),
            "state_reuse_bytes":gpu.map_or(0,|g|g.state_reuse_bytes.get()),
            "schedule_rebases":gpu.map_or(0,|g|g.schedule_rebases.get()),
            "cross_entropy_backward_fusions":gpu.map_or(0,|g|g.cross_entropy_backward_fusions.get()),
            "compiled_encode_ns":gpu.map_or(0,|g|g.compiled_encode_ns.get()),
            "memory_evictions":gpu.map_or(0,|g|g.memory_evictions.get()),
            "cache_budget_bytes":gpu.map_or(0,|g|g.cache_limit()),
            "cache_total_bytes":pooled+gpu.map_or(0,|g|g.graph_bytes()),
            "compiled_cache_hits":gpu.map_or(0,|g|g.compiled_cache_hits.get()),
            "compiled_prepare_ns":gpu.map_or(0,|g|g.compiled_prepare_ns.get()),
            "compiled_steps":gpu.map_or(0,|g|g.compiled_steps.get()),
            "compiled_runs":gpu.map_or(0,|g|g.compiled_runs.get()),
            "compiled_fallbacks":gpu.map_or(0,|g|g.compiled_fallbacks.get()),
            "conv_adamw_fusions":gpu.map_or(0,|g|g.fused_updates.get()),
            "multi_step_submissions":self.grouped.get(),
            "joined_training_graphs":self.joined.get(),
            "resident_reuse":gpu.is_some_and(|g|g.init_us.get()==0),
            "pipelined_steps": self.pipelined.get(),
            "backward_update_batches":self.combined.get(),
            "mixed_precision":gpu.is_some_and(|g|g.mixed),
            "graph_replays":gpu.map_or(0,|g|g.graph_replays.get()),
            "graph_captures":gpu.map_or(0,|g|g.graph_captures.get()),
            "recovery_released_bytes":gpu.map_or(0,|g|g.recovery_released.get()),
            "planned_reuse_bytes":gpu.map_or(0,|g|g.planned_bytes.get()),
            "reverse_reuses":gpu.map_or(0,|g|g.reverse_reuses.get()),
            "initialization_us":gpu.map_or(0,|g|g.init_us.get()),
            "autotune_disk_hits":gpu.map_or(0,|g|g.tune_hits.get()),
            "conv_3x3":gpu.map_or(0,|g|g.specialized.get()),
            "conv_half_gradients":gpu.map_or(0,|g|g.half_grad.get()),
            "cnn_steps":gpu.map_or(0,|g|g.cnn_steps.get()),
            "cnn_submissions":gpu.map_or(0,|g|g.cnn_submissions.get()),
            "training_loop_steps":gpu.map_or(0,|g|g.loop_steps.get()),
            "microbatch_rows":gpu.map_or(0,|g|g.rows.get()),
            "microbatch_adjustments":gpu.map_or(0,|g|g.adjustments.get()),
            "simd_conv_gradients":gpu.map_or(0,|g|g.simd_grad.get()),
            "autotune_shapes":gpu.map_or(0,|g|g.tunes.get()),
            "conv_tiles_16":gpu.map_or(0,|g|g.small_tiles.get()),
            "simd_convolutions":gpu.map_or(0,|g|g.simd_conv.get()),
            "pack_cache_hits":gpu.map_or(0,|g|g.cache_hits.get()),
            "pack_cache_bytes":gpu.map_or(0,|g|g.cache_bytes.get()),
            "simd_dispatches":gpu.map_or(0,|g|g.simd_dispatches.get()),
            "merged_passes":gpu.map_or(0,|g|g.merged_passes.get()),
            "graph_bytes":gpu.map_or(0,|g|g.graph_bytes()),
            "activation_saved_bytes":gpu.map_or(0,|g|g.activation_saved.get()),
            "fp16_storage_bytes":gpu.map_or(0,|g|g.half_bytes.get()),
            "native_fp16":gpu.is_some_and(|g|g.native_half),
            "loss_scale":gpu.map_or(1.,|g|g.loss_scale.get()),
            "scale_retries":gpu.map_or(0,|g|g.scale_retries.get()),
            "scale_decisions":gpu.map_or(0,|g|g.scale_decisions.get()),
            "scale_growths":gpu.map_or(0,|g|g.scale_growths.get()),
            "loader_batches":gpu.map_or(0,|g|g.loader_batches.get()),
            "async_submissions":gpu.map_or(0,|g|g.async_submissions.get()),
            "fp16_packs":gpu.map_or(0,|g|g.packed.get()),
            "mse_fusions":gpu.map_or(0,|g|g.mse_fusions.get()),
            "cross_entropy_fusions":gpu.map_or(0,|g|g.cross_entropy_fusions.get()),
            "wait_ns":gpu.map_or(0,|g|g.wait_ns.get()),
            "kernel_ns":gpu.and_then(|g|g.kernel_ns()),
            "timing_dropped":gpu.map_or(0,|g|g.timing_dropped()),
            "mode": if self.automatic {"auto"} else {"gpu"},
            "adapter":gpu.map(|g| &g.adapter),
            "initialization_error": self.adapter.get().and_then(|r| r.as_ref().err()),
            "cpu_selections":self.cpu.get(),
            "batches":gpu.map_or(0,|g|g.batches()),
            "synchronizations":gpu.map_or(0,|g|g.waits.get()),
            "operations":gpu.map_or(0,|g|g.operations()),
            "backward_passes":gpu.map_or(0,|g|g.backward_passes()),
            "optimizer_steps":gpu.map_or(0,|g|g.optimizer_steps()),
            "tiled_convolutions":gpu.map_or(0,|g|g.tiled_convolutions()),
            "conv_relu_fusions":gpu.map_or(0,|g|g.conv_fusions()),
            "buffer_pool_hits":hits,
            "buffer_pool_misses":misses,
            "pooled_bytes":pooled,
            "linear_relu_fusions":gpu.map_or(0,|g|g.linear_fusions()),
            "fused_pairs":gpu.map_or(0,|g|g.fusions()),
            "reductions":gpu.map_or(0,|g|g.reductions()),
            "dispatches":gpu.map_or(0,|g|g.dispatches()),
            "uploads":gpu.map_or(0,|g|g.uploads()),
            "readbacks":gpu.map_or(0,|g|g.readbacks()),
            "peak_resident_bytes":gpu.map_or(0,|g|g.peak_bytes()),
            "resident_bytes":gpu.map_or(0,|g|g.resident_bytes()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn placement() {
        let mul = |n| Op::Matmul { m: n, k: n, n };
        assert!(!prefer_gpu(mul(512), 512 * 512, false));
        assert!(prefer_gpu(mul(1024), 1024 * 1024, false));
        assert!(prefer_gpu(Op::Multiply, 65_536, false));
        assert!(prefer_gpu(Op::Add, 4, true));
        assert!(!prefer_gpu(Op::Relu, 1 << 20, false));
        assert!(prefer_gpu(Op::Relu, 4, true));
        assert!(prefer_gpu(
            Op::Softmax {
                width: 256,
                stride: 1
            },
            65536,
            false
        ));
        let swap = Op::Transpose([256, 1, 256, 1]);
        assert!(!prefer_gpu(swap, 65535, false));
        assert!(prefer_gpu(swap, 65536, false));
        assert!(prefer_gpu(swap, 4, true));
        let session = Session::new(true).unwrap();
        assert!(session.select(Op::Add, 4, false, 48).unwrap().is_none());
        assert!(session.adapter.get().is_none());
    }
}
