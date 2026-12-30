//! Cache a dispatch graph, not a single-use wgpu command buffer. Edges
//! are logical slots; only scratch storage and uniforms survive
//! an iteration. Queue order protects shared scratch during async replay.
use super::*;

#[derive(PartialEq)]
struct Signature {
    op: Op,
    mask: u32,
    edges: [usize; 5],
    lengths: [usize; 5],
    cached: [usize; 2],
    packed: [bool; 5],
}

struct Pass {
    pipeline: wgpu::ComputePipeline,
    params: [u32; 20],
    grid: (usize, usize),
    edges: Vec<(u32, usize)>,
    uniform: wgpu::Buffer,
}

struct Plan {
    schedule: Option<compiled::Schedule>,
    signature: Vec<Signature>,
    passes: Vec<Pass>,
    scratch: Vec<wgpu::Buffer>,
    counters: [u64; 16],
}

struct Capture {
    plan: Plan,
    slots: Vec<wgpu::Buffer>,
}

#[derive(Default)]
pub(crate) struct Cache {
    plans: Vec<Plan>,
    capture: Option<Capture>,
    bytes: u64,
}

impl Cache {
    pub(crate) fn trim(&mut self, limit: u64) -> u64 {
        let mut removed = 0;
        loop {
            let mut unique = std::collections::HashSet::new();
            self.bytes = self
                .plans
                .iter()
                .map(|p| {
                    p.passes.len() as u64 * 80
                        + p.scratch
                            .iter()
                            .filter(|b| unique.insert(*b))
                            .map(wgpu::Buffer::size)
                            .sum::<u64>()
                })
                .sum();
            if self.plans.len() <= 16 && self.total_bytes() <= limit {
                break;
            }
            self.plans.remove(0);
            removed += 1;
        }
        removed
    }
    pub(crate) fn total_bytes(&self) -> u64 {
        self.bytes
            + self
                .plans
                .iter()
                .filter_map(|p| p.schedule.as_ref())
                .map(|s| s.bytes())
                .sum::<u64>()
    }
}

fn slot(slots: &mut Vec<wgpu::Buffer>, b: &wgpu::Buffer) -> usize {
    if let Some(i) = slots.iter().position(|v| v == b) {
        return i;
    }
    slots.push(b.clone());
    slots.len() - 1
}

impl Gpu {
    fn graph_counters(&self) -> [&Cell<u64>; 16] {
        [
            &self.tiled_convolutions,
            &self.optimizer_steps,
            &self.conv_fusions,
            &self.linear_fusions,
            &self.fusions,
            &self.reductions,
            &self.mse_fusions,
            &self.cross_entropy_fusions,
            &self.packed,
            &self.loader_batches,
            &self.simd_dispatches,
            &self.simd_conv,
            &self.simd_grad,
            &self.small_tiles,
            &self.specialized,
            &self.half_grad,
        ]
    }

    fn signature(
        commands: &[Command],
        status: &wgpu::Buffer,
    ) -> (Vec<Signature>, Vec<wgpu::Buffer>) {
        let mut slots = vec![status.clone()];
        let signature = commands
            .iter()
            .map(|cmd| {
                let mut op = cmd.op;
                // These values change without affecting dispatch geometry.
                match &mut op {
                    Op::Update(Update::Adam {
                        correction1,
                        correction2,
                        ..
                    }) => {
                        *correction1 = 0.;
                        *correction2 = 0.;
                    }
                    Op::BatchRows { start, .. } => *start = 0,
                    _ => {}
                }
                let values = [
                    Some(&cmd.a),
                    Some(&cmd.b),
                    cmd.bias.as_ref(),
                    cmd.variance.as_ref(),
                    Some(&cmd.output),
                ];
                Signature {
                    op,
                    mask: cmd.pack_mask,
                    cached: [&cmd.a, &cmd.b]
                        .map(|t| t.cached().map_or(usize::MAX, |b| slot(&mut slots, b))),
                    packed: values.map(|v| v.is_some_and(|t| t.half_len.is_some())),
                    lengths: values.map(|v| v.map_or(0, DeviceTensor::len)),
                    edges: values.map(|v| v.map_or(usize::MAX, |t| slot(&mut slots, &t.buffer))),
                }
            })
            .collect::<Vec<_>>();
        (signature, slots)
    }

    pub(super) fn replay(
        &self,
        commands: &[Command],
        status: &wgpu::Buffer,
        encoder: &mut wgpu::CommandEncoder,
    ) -> bool {
        if !self.reuse || commands.len() > 128 {
            return false;
        }
        let (signature, mut slots) = Self::signature(commands, status);
        let mut cache = self.graphs.borrow_mut();
        let Some(plan) = cache.plans.iter_mut().find(|p| p.signature == signature) else {
            cache.capture = Some(Capture {
                slots,
                plan: Plan {
                    schedule: None,
                    signature,
                    passes: vec![],
                    scratch: vec![],
                    counters: self.graph_counters().map(Cell::get),
                },
            });
            return false;
        };
        if self.building.get() {
            return true;
        }
        slots.extend_from_slice(&plan.scratch);
        // Compute resource usage is scoped to each dispatch. Keep timestamped
        // dispatches separate, otherwise encode the entire plan in one pass.
        let mut merged = (!self.profiling() && plan.passes.len() > 1).then(|| {
            encoder
                .begin_compute_pass(&Default::default())
                .forget_lifetime()
        });
        if merged.is_some() {
            self.merged_passes
                .set(self.merged_passes.get() + plan.passes.len() as u64 - 1);
        }
        let mut buffers = Vec::with_capacity(8);
        for pass in &mut plan.passes {
            let mut params = pass.params;
            let cmd = &commands[params[4] as usize];
            match cmd.op {
                Op::Update(update) => update.params(&mut params),
                Op::BatchRows { start, .. } => params[5] = start as u32,
                _ => {}
            }
            buffers.clear();
            buffers.extend(pass.edges.iter().map(|&(binding, i)| (binding, &slots[i])));
            if params != pass.params {
                // Adam corrections and loader offsets can differ within one submission.
                if self.group_open.get() {
                    pass.uniform = self.uniform(&params);
                } else {
                    self.queue
                        .write_buffer(&pass.uniform, 0, bytemuck::cast_slice(&params));
                }
                pass.params = params;
            }
            if let Some(compute) = &mut merged {
                if !self.admit_dispatch() {
                    break;
                }
                let group = self.bind_group(&pass.pipeline, &buffers, &pass.uniform);
                compute.set_pipeline(&pass.pipeline);
                compute.set_bind_group(0, &group, &[]);
                compute.dispatch_workgroups(pass.grid.0 as u32, pass.grid.1 as u32, 1);
                self.dispatches.set(self.dispatches.get() + 1);
            } else {
                self.dispatch_pass(
                    encoder,
                    &pass.pipeline,
                    params,
                    &buffers,
                    pass.grid,
                    &pass.uniform,
                );
            }
        }
        for (counter, delta) in self.graph_counters().into_iter().zip(plan.counters) {
            counter.set(counter.get() + delta);
        }
        self.graph_replays.set(self.graph_replays.get() + 1);
        true
    }

    pub(super) fn record_pass(
        &self,
        pipeline: &wgpu::ComputePipeline,
        params: [u32; 20],
        buffers: &[(u32, &wgpu::Buffer)],
        grid: (usize, usize),
        uniform: &wgpu::Buffer,
    ) {
        let mut cache = self.graphs.borrow_mut();
        let Some(record) = cache.capture.as_mut() else {
            return;
        };
        let edges = buffers
            .iter()
            .map(|&(binding, buffer)| {
                let previous = record.slots.len();
                let i = slot(&mut record.slots, buffer);
                if i == previous {
                    record.plan.scratch.push(buffer.clone());
                }
                (binding, i)
            })
            .collect();
        record.plan.passes.push(Pass {
            pipeline: pipeline.clone(),
            params,
            edges,
            grid,
            uniform: uniform.clone(),
        });
    }

    pub(super) fn finish_capture(&self) {
        let mut cache = self.graphs.borrow_mut();
        let Some(Capture { mut plan, .. }) = cache.capture.take() else {
            return;
        };
        for (delta, counter) in plan.counters.iter_mut().zip(self.graph_counters()) {
            *delta = counter.get() - *delta;
        }
        // Only replay references are changed. The capture itself already
        // encoded its own buffers. Keep same-size slots within a plan distinct.
        for i in 0..plan.scratch.len() {
            let (previous, current) = plan.scratch.split_at_mut(i);
            let b = &mut current[0];
            if *b == self.scaling {
                continue;
            }
            if let Some(shared) = cache
                .plans
                .iter()
                .flat_map(|p| &p.scratch)
                .find(|v| **v != self.scaling && v.size() == b.size() && !previous.contains(v))
            {
                *b = shared.clone();
            }
        }
        if plan.scratch.iter().map(wgpu::Buffer::size).sum::<u64>() + plan.passes.len() as u64 * 80
            > self.cache_room(0)
        {
            return;
        }
        cache.plans.push(plan);
        self.memory_evictions
            .set(self.memory_evictions.get() + cache.trim(self.cache_room(0)));
        self.account_graphs(cache.total_bytes());
        self.graph_captures.set(self.graph_captures.get() + 1);
    }

    pub fn graph_bytes(&self) -> u64 {
        self.graphs.borrow().total_bytes()
    }
}

// Linear scan over a complete submitted graph. Inputs, saved tape values,
// VM roots and references in other batches must keep their own storage.
// A physical slot reused earlier by the reverse recorder is conservatively
// live from its first definition to the last use of any of its versions.
impl Gpu {
    pub fn plan_storage(&self, commands: &mut [Command]) {
        use std::collections::HashMap;
        if commands.len() < 3 || !self.reuse {
            return;
        }
        struct Life {
            first: usize,
            last: usize,
            refs: usize,
            defined: bool,
        }
        let key = |t: &DeviceTensor| Rc::as_ptr(&t.buffer);
        let mut lives = HashMap::new();
        for (i, c) in commands.iter().enumerate() {
            for (t, output) in [(&c.a, false), (&c.b, false)]
                .into_iter()
                .chain(c.bias.iter().chain(&c.variance).map(|v| (v, false)))
                .chain([(&c.output, true)])
            {
                let life = lives.entry(key(t)).or_insert(Life {
                    first: i,
                    last: i,
                    refs: 0,
                    defined: output,
                });
                life.refs += 1;
                life.last = i;
            }
        }
        // A fused dispatch can span multiple logical commands. Treat the
        // entire region as one lifetime boundary, including all its reads.
        let mut end: Vec<_> = (0..commands.len()).collect();
        for (i, c) in commands.iter().enumerate() {
            let span = match c.op {
                Op::Softmax { .. } => 4,
                Op::Matmul { .. } | Op::MatmulGrad { .. } | Op::Subtract => 3,
                Op::Add | Op::Multiply | Op::Linear { .. } | Op::Conv2d { .. } => 2,
                _ => 1,
            };
            let stop = (i + span).min(commands.len());
            for e in &mut end[i..stop] {
                *e = (*e).max(stop - 1);
            }
        }
        let mut slots: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
        let mut replacements = HashMap::new();
        for (i, c) in commands.iter().enumerate() {
            let t = &c.output;
            let l = &lives[&key(t)];
            if t.half_len.is_some()
                || !l.defined
                || l.first != i
                || l.refs != Rc::strong_count(&t.buffer)
            {
                continue;
            }
            let group = slots.entry(t.len()).or_default();
            if let Some((until, slot)) = group.iter_mut().find(|(last, _)| *last < i) {
                replacements.insert(key(t), commands[*slot].output.clone());
                *until = end[l.last];
                self.planned_bytes
                    .set(self.planned_bytes.get() + t.buffer.size());
            } else {
                group.push((end[l.last], i));
            }
        }
        if replacements.is_empty() {
            return;
        }
        for c in commands {
            for t in [&mut c.a, &mut c.b, &mut c.output]
                .into_iter()
                .chain(c.bias.iter_mut())
                .chain(&mut c.variance)
            {
                if let Some(other) = replacements.get(&key(t)) {
                    *t = other.clone();
                }
            }
        }
    }
}

#[path = "compiled.rs"]
mod compiled;
