//! Compile the recorded spatial graph into two alternating binding sets.
//! Rebase step uniforms without retaining caller buffers.
use super::*;
use std::collections::HashSet;

struct State {
    input: wgpu::Buffer,
    output: wgpu::Buffer,
    indices: [usize; 2],
}
// Each plan owns at most one specialization. State references are bank
// indices, all other edges are logical slots in the current request.
#[derive(Clone, Copy)]
enum Edge {
    Slot(usize),
    Bank(usize, usize),
    Scale,
}
struct KernelStep {
    pass: usize,
    edges: Vec<(u32, Edge)>,
    uniforms: Vec<wgpu::Buffer>,
    adam: Option<AdamTable>,
    classification: bool,
    fused: bool,
    alternating: bool,
}
// Pack step-dependent Adam uniforms into one aligned table per layer.
// Changing epochs refreshes the table without invalidating its bindings.
struct AdamTable {
    buffer: wgpu::Buffer,
    stride: usize,
    update: Update,
    params: [u32; 20],
}
impl AdamTable {
    fn fill(&self, gpu: &Gpu, first: i64, count: usize) {
        let mut words = vec![0u32; self.stride * count];
        for (j, row) in words.chunks_exact_mut(self.stride).enumerate() {
            let mut update = self.update;
            if let Update::Adam {
                beta1,
                beta2,
                correction1,
                correction2,
                ..
            } = &mut update
            {
                let t = (first + j as i64) as f64;
                *correction1 = (1. - beta1.powf(t)) as f32;
                *correction2 = (1. - beta2.powf(t)) as f32;
            }
            let mut p = self.params;
            update.params(&mut p);
            row[..20].copy_from_slice(&p);
        }
        gpu.queue
            .write_buffer(&self.buffer, 0, bytemuck::cast_slice(&words));
    }
}
// Private physical slots keep bindings stable across VM requests. The
// signature fixes aliasing and buffer lengths. Weak allocation identities
// expire before the pool can recycle the underlying wgpu buffer.
#[derive(Default)]
struct DatasetSlot {
    key: Option<([u8; 32], usize, bool)>,
    reader: std::rc::Weak<wgpu::Buffer>,
}
struct Bound {
    datasets: Vec<DatasetSlot>,
    storage: Vec<wgpu::Buffer>,
    inputs: Vec<usize>,
    owners: Vec<std::rc::Weak<wgpu::Buffer>>,
    program: Vec<Dispatch>,
}
pub(super) struct Schedule {
    bound: Option<Bound>,
    first: i64,
    count: usize,
    starts: Vec<Vec<usize>>,
    streams: Vec<bool>,
    fusion: bool,
    kernels: Vec<KernelStep>,
}
impl Schedule {
    pub(super) fn bytes(&self) -> u64 {
        self.bound
            .as_ref()
            .map_or(0, |b| b.storage.iter().map(wgpu::Buffer::size).sum::<u64>())
            + self
                .kernels
                .iter()
                .map(|k| {
                    80 * k.uniforms.len() as u64 + k.adam.as_ref().map_or(0, |a| a.buffer.size())
                })
                .sum::<u64>()
    }
}
struct Dispatch {
    pipeline: wgpu::ComputePipeline,
    grid: (usize, usize),
    groups: Vec<wgpu::BindGroup>,
    fused: bool,
    once: bool,
    set_pipeline: bool,
    group_mask: usize,
    classification: bool,
    params: [u32; 20],
}

// mean(-sum(log(softmax(x)) * labels)) backward. Only eliminate
// single-use intermediates, accounting for scratch slot recycling.
fn classification_gradient(t: &[Command]) -> bool {
    let [a, b, c, d, e, ..] = t else { return false };
    let Op::ExpandGrad {
        mean: false,
        mask,
        dims,
        rank,
    } = c.op
    else {
        return false;
    };
    let Op::SoftmaxGrad {
        log: true,
        width,
        stride: 1,
    } = e.op
    else {
        return false;
    };
    if t[..5].iter().any(Command::has_half)
        || !matches!(a.op, Op::ExpandGrad { mean: true, .. })
        || !matches!(b.op, Op::Negate)
        || !matches!(d.op, Op::Multiply)
        || width == 0
        || width > 256
        || a.a.len() != 1
        || rank < 2
        || mask != (1 << rank) - 2
        || dims[0] as usize != a.output.len()
        || a.output.len() * width != e.output.len()
        || d.b.len() != e.output.len()
        || c.output.len() != e.output.len()
    {
        return false;
    }
    for (j, op) in t[..4].iter().enumerate() {
        let buf = &op.output.buffer;
        if *buf != t[j + 1].a.buffer || [&a.a, &d.b, &e.b].iter().any(|x| x.buffer == *buf) {
            return false;
        }
        for next in &t[j + 2..] {
            if [&next.a, &next.b]
                .into_iter()
                .chain(&next.bias)
                .chain(&next.variance)
                .any(|x| x.buffer == *buf)
            {
                return false;
            }
            if next.output.buffer == *buf {
                break;
            }
        }
    }
    [&a.a, &d.b, &e.b]
        .iter()
        .all(|x| x.buffer != e.output.buffer)
}

impl Gpu {
    /// A graph's immutable input doubles as the next VM's dataset. Recheck
    /// the file on every load. Only the device upload and private copy disappear.
    pub fn dataset(
        self: &Rc<Self>,
        digest: [u8; 32],
        values: &[f64],
    ) -> Result<DeviceTensor, String> {
        let key = (digest, values.len(), self.half_storage);
        let enabled = std::env::var("REASONSCRIPT_GPU_DATASET_CACHE").as_deref() != Ok("0")
            && std::env::var("REASONSCRIPT_GPU_RESIDENT_REUSE").as_deref() != Ok("0");
        if enabled {
            let mut graphs = self.graphs.borrow_mut();
            for plan in graphs.plans.iter_mut().rev() {
                let Some(bound) = plan.schedule.as_mut().and_then(|s| s.bound.as_mut()) else {
                    continue;
                };
                for &i in &bound.inputs {
                    let entry = &mut bound.datasets[i];
                    if entry.key != Some(key) || entry.reader.strong_count() != 0 {
                        continue;
                    }
                    // Charge a live view conservatively even if the plan is
                    // evicted while the caller still owns the tensor.
                    let bytes = bound.storage[i].size();
                    if self.resident_bytes() + self.cache_bytes.get() + bytes
                        > self.resident_limit()
                    {
                        continue;
                    }
                    let mut t = self.track(bound.storage[i].clone());
                    t.graph_view = true;
                    t.dataset_key = Some(key);
                    if self.half_storage {
                        t.half_len = Some(values.len());
                        self.half_bytes.set(self.half_bytes.get() + bytes);
                    }
                    entry.reader = Rc::downgrade(&t.buffer);
                    self.dataset_view_hits.set(self.dataset_view_hits.get() + 1);
                    self.dataset_view_bytes
                        .set(self.dataset_view_bytes.get() + bytes);
                    return Ok(t);
                }
            }
        }
        let mut t = if self.half_storage {
            self.upload_half(values)?
        } else {
            self.upload(values)?
        };
        if enabled {
            t.dataset_key = Some(key);
        }
        Ok(t)
    }

    pub fn repeat_training(
        self: &Rc<Self>,
        tape: &[Command],
        first: i64,
        count: usize,
        parameters: usize,
        samplers: &[bool],
        starts: &[Vec<usize>],
    ) -> Result<bool, String> {
        if self.budget.is_some() || count == 0 || count > 256 || tape.len() > 128 || !self.reuse {
            return Ok(false);
        }
        if tape
            .iter()
            .filter(|c| matches!(c.op, Op::SampleData { .. }))
            .count()
            != samplers.len()
        {
            return Ok(false);
        }
        #[cfg(unix)]
        let prepare_start = thread_cpu_ns();
        // Obtain a dispatch plan without launching a warmup step. Changing
        // parameters must be repacked inside the loop, never cached as uploads.
        let mut commands = tape.to_vec();
        for c in &mut commands {
            c.a.conversion = None;
            c.b.conversion = None;
        }
        let tape = &commands[..];
        let scaled = tape.iter().any(Command::scale_node);
        let status = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("compiled training status"),
                contents: bytemuck::cast_slice(&vec![
                    u32::MAX;
                    tape.len() + if scaled { 3 } else { 0 }
                ]),
                usage: Usage::STORAGE | Usage::COPY_SRC,
            });
        let (signature, mut slots) = Self::signature(tape, &status);
        if !self
            .graphs
            .borrow()
            .plans
            .iter()
            .any(|p| p.signature == signature)
        {
            let counters = self.graph_counters().map(Cell::get);
            let counts = [&self.batches, &self.operations, &self.scale_decisions];
            let saved = counts.map(Cell::get);
            self.building.set(true);
            let result = self.encode_batch(tape);
            self.building.set(false);
            for (c, n) in self
                .graph_counters()
                .into_iter()
                .zip(counters)
                .chain(counts.into_iter().zip(saved))
            {
                c.set(n);
            }
            drop(result.map_err(|e| format!("{e:?}"))?);
        }
        let mut cache = self.graphs.borrow_mut();
        let available = self.cache_room(0).saturating_sub(cache.total_bytes());
        let logical = slots.len();
        let Some(plan) = cache.plans.iter_mut().find(|p| p.signature == signature) else {
            return Ok(false);
        };
        slots.extend_from_slice(&plan.scratch);
        let allow_fusion = std::env::var("REASONSCRIPT_GPU_FUSE_DW").as_deref() == Ok("1")
            && self.device.limits().max_storage_buffers_per_shader_stage >= 10;
        let retained = plan.schedule.as_ref().map_or(0, Schedule::bytes);
        let mut modes = samplers.iter();
        let mut advance = vec![false; tape.len()];
        for (i, c) in tape.iter().enumerate() {
            if let Op::SampleData { stream, .. } = c.op {
                advance[i] = *modes.next().unwrap();
                if advance[i] && stream != first as u32 {
                    return Ok(false);
                }
            }
        }
        let mut windows = starts.iter();
        let mut slices = vec![None; tape.len()];
        for (i, c) in tape.iter().enumerate() {
            if let Op::BatchRows {
                start, rows, len, ..
            } = c.op
            {
                let Some(window) = windows.next() else {
                    return Ok(false);
                };
                if window.len() != count
                    || window[0] != start
                    || window.iter().any(|&s| s > rows - len)
                {
                    return Ok(false);
                }
                slices[i] = Some(window);
            }
        }
        if windows.next().is_some() {
            return Ok(false);
        }
        let reuse = std::env::var("REASONSCRIPT_GPU_SCHEDULE_CACHE").as_deref() != Ok("0");
        let hit = reuse
            && plan.schedule.as_ref().is_some_and(|s| {
                (s.first == first || !samplers.contains(&true))
                    && s.count == count
                    && s.starts == starts
                    && s.streams == samplers
                    && s.fusion == allow_fusion
            });
        let mut state = Vec::new();
        let mut seen = HashSet::new();
        let mut skip = HashSet::new();
        let mut fuse = std::collections::HashMap::new();
        for (i, c) in tape.iter().enumerate() {
            let Op::Update(Update::Adam { beta1, beta2, .. }) = c.op else {
                continue;
            };
            let moment = |op| {
                tape.iter()
                    .enumerate()
                    .find(|(_, m)| m.op == Op::Update(op) && m.a.buffer == c.b.buffer)
            };
            let (Some((mi, m)), Some((vi, v))) = (
                moment(Update::Moment1(beta1)),
                moment(Update::Moment2(beta2)),
            ) else {
                return Ok(false);
            };
            if c.bias.as_ref().map(|x| &x.buffer) != Some(&m.b.buffer)
                || c.variance.as_ref().map(|x| &x.buffer) != Some(&v.b.buffer)
            {
                return Ok(false);
            }
            for (src, dst) in [(&c.a, &c.output), (&m.b, &m.output), (&v.b, &v.output)] {
                if src.cached().is_some()
                    || src.half_len.is_some()
                    || src.len() != dst.len()
                    || !seen.insert(src.buffer.clone())
                    || !seen.insert(dst.buffer.clone())
                    || self.resident_bytes() + src.buffer.size() > RESIDENT_LIMIT
                {
                    return Ok(false);
                }
                state.push(State {
                    input: (*src.buffer).clone(),
                    output: (*dst.buffer).clone(),
                    indices: [&src.buffer, &dst.buffer]
                        .map(|v| slots.iter().position(|b| b == v.as_ref()).unwrap()),
                });
            }
            // Fuse only a private, single-consumer dW (possibly unscaled).
            // SIMD and shared-weight gradients keep their original plan.
            if hit || !allow_fusion {
                continue;
            }
            let producer = |before: usize, t: &DeviceTensor| {
                tape[..before]
                    .iter()
                    .rposition(|x| x.output.buffer == t.buffer)
            };
            let Some(g) = producer(i, &c.b) else { continue };
            let dw = if scaled {
                if !matches!(tape[g].op, Op::Unscale) {
                    continue;
                }
                let Some(d) = producer(g, &tape[g].a) else {
                    continue;
                };
                d
            } else {
                g
            };
            if !matches!(tape[dw].op, Op::ConvGrad { weights: true, .. })
                || !plan
                    .passes
                    .iter()
                    .any(|p| p.params[4] as usize == dw && p.pipeline == *self.conv_dw)
            {
                continue;
            }
            if tape.iter().enumerate().skip(dw + 1).any(|(j, d)| {
                ![g, i, mi, vi].contains(&j)
                    && [&d.a, &d.b].iter().any(|x| {
                        x.buffer == c.b.buffer || (j <= g && x.buffer == tape[dw].output.buffer)
                    })
            }) {
                continue;
            }
            fuse.insert(dw, (i, mi, vi));
            skip.extend([i, mi, vi]);
            if scaled {
                skip.insert(g);
            }
        }
        if state.len() != 3 * parameters
            || tape
                .iter()
                .filter(|c| matches!(c.op, Op::Update(_)))
                .count()
                != state.len()
        {
            return Ok(false);
        }
        // A constant input sharing a recurrent buffer would otherwise be
        // rebound to the new state on the next iteration.
        if tape.iter().any(|c| {
            !matches!(c.op, Op::Update(_))
                && state.iter().any(|s| {
                    *c.a.buffer == s.input
                        || (*c.b.buffer == s.input
                            && !matches!(
                                c.op,
                                Op::Conv2d { .. }
                                    | Op::ConvGrad { weights: false, .. }
                                    | Op::BatchNorm { gradient: 0, .. }
                            ))
                        || (!matches!(c.op, Op::BatchNorm { .. })
                            && c.bias.as_ref().is_some_and(|b| *b.buffer == s.input))
                })
        }) {
            return Ok(false);
        }
        let mut fresh = None;
        let schedule = if hit {
            self.compiled_cache_hits
                .set(self.compiled_cache_hits.get() + 1);
            let s = plan.schedule.as_mut().unwrap();
            if s.first != first {
                for k in &s.kernels {
                    if let Some(a) = &k.adam {
                        a.fill(self, first, count);
                    }
                }
                self.schedule_rebases.set(self.schedule_rebases.get() + 1);
                s.first = first;
            }
            s
        } else {
            let mut gradients = HashSet::new();
            for i in 0..tape.len().saturating_sub(4) {
                if classification_gradient(&tape[i..])
                    && (i..=i + 4).all(|j| {
                        plan.passes
                            .iter()
                            .filter(|p| p.params[4] as usize == j)
                            .count()
                            == 1
                    })
                {
                    gradients.insert(i + 4);
                    skip.extend(i..i + 4);
                }
            }
            let mut kernels = Vec::new();
            let edge = |k: usize| {
                for (i, s) in state.iter().enumerate() {
                    if slots[k] == s.input {
                        return Edge::Bank(i, 0);
                    }
                    if slots[k] == s.output {
                        return Edge::Bank(i, 1);
                    }
                }
                Edge::Slot(k)
            };
            for (pass_id, pass) in plan.passes.iter().enumerate() {
                let slot = pass.params[4] as usize;
                if skip.contains(&slot) {
                    continue;
                }
                let fusion = fuse
                    .get(&slot)
                    .copied()
                    .filter(|_| pass.pipeline == *self.conv_dw);
                let update = fusion.map_or(slot, |f| f.0);
                let mut edges = pass
                    .edges
                    .iter()
                    .map(|&(b, k)| (b, edge(k)))
                    .collect::<Vec<_>>();
                if let Some((a, m, v)) = fusion {
                    let input = |cmd: usize, index: usize| edge(signature[cmd].edges[index]);
                    edges.retain(|(b, _)| *b != 2);
                    edges.extend([
                        (2, input(a, 4)),
                        (5, input(m, 1)),
                        (6, input(m, 4)),
                        (7, input(v, 4)),
                        (8, input(v, 1)),
                        (10, Edge::Scale),
                        (12, input(a, 0)),
                    ]);
                }
                let classification = gradients.contains(&slot);
                if classification {
                    edges = vec![
                        (0, edge(signature[slot - 1].edges[1])),
                        (1, edge(signature[slot].edges[1])),
                        (2, edge(signature[slot].edges[4])),
                        (4, Edge::Slot(0)),
                        (5, edge(signature[slot - 4].edges[0])),
                    ];
                }
                let alternating = edges.iter().any(|(_, e)| matches!(e, Edge::Bank(..)));
                let mut uniforms = Vec::new();
                let mut adam = None;
                if classification {
                    let mut p = pass.params;
                    p[5] = (1f32 / p[0] as f32).to_bits();
                    uniforms.push(self.uniform(&p));
                }
                match tape[update].op {
                    Op::Update(u @ Update::Adam { .. }) => {
                        let mut params = pass.params;
                        if fusion.is_some() {
                            params = [0; 20];
                            params[2] = scaled as u32;
                            params[4] = update as u32;
                        }
                        let alignment =
                            self.device.limits().min_uniform_buffer_offset_alignment as usize;
                        let stride = 80usize.next_multiple_of(alignment) / 4;
                        let table = AdamTable {
                            buffer: self.device.create_buffer(&wgpu::BufferDescriptor {
                                label: Some("AdamW step corrections"),
                                size: (count * stride * 4) as u64,
                                usage: Usage::UNIFORM | Usage::COPY_DST,
                                mapped_at_creation: false,
                            }),
                            stride,
                            update: u,
                            params,
                        };
                        table.fill(self, first, count);
                        adam = Some(table);
                    }
                    Op::SampleData { .. }
                        if advance[update] && pass.pipeline == *self.sample_data =>
                    {
                        for j in 0..count {
                            let mut p = pass.params;
                            p[2] = first as u32 + j as u32;
                            uniforms.push(self.uniform(&p));
                        }
                    }
                    Op::BatchRows { .. }
                        if pass.pipeline == *self.gather_rows
                            || pass.pipeline == *self.gather_window =>
                    {
                        let window = slices[update].unwrap();
                        let n = if window.iter().all(|&v| v == window[0]) {
                            1
                        } else {
                            count
                        };
                        for &start in &window[..n] {
                            let mut p = pass.params;
                            p[5] = start as u32;
                            uniforms.push(self.uniform(&p));
                        }
                    }
                    _ => {}
                }
                kernels.push(KernelStep {
                    pass: pass_id,
                    edges,
                    uniforms,
                    adam,
                    classification,
                    fused: fusion.is_some(),
                    alternating,
                });
            }
            let s = Schedule {
                bound: None,
                first,
                count,
                starts: starts.to_vec(),
                streams: samplers.to_vec(),
                fusion: allow_fusion,
                kernels,
            };
            // Bound retained uniform storage to 1 MiB per spatial plan.
            if reuse
                && s.bytes()
                    <= (1024 * 1024)
                        .min(available + plan.schedule.as_ref().map_or(0, Schedule::bytes))
            {
                plan.schedule.insert(s)
            } else {
                fresh.insert(s)
            }
        };
        // Large graphs can still use the schedule without duplicating their
        // storage. Binding reuse is enabled only inside the shared budget.
        let bytes = slots[..logical].iter().map(wgpu::Buffer::size).sum::<u64>();
        let persistent = reuse
            && std::env::var("REASONSCRIPT_GPU_BIND_CACHE").as_deref() != Ok("0")
            && schedule.bytes() <= 1024 * 1024
            && schedule.bytes() + bytes <= available + retained;
        // A lease may outlive this schedule or appear at a different slot.
        // Detach the bindings before overwriting a live immutable input.
        if schedule.bound.as_ref().is_some_and(|b| {
            b.inputs
                .iter()
                .any(|&i| b.datasets[i].reader.strong_count() != 0 && b.storage[i] != slots[i])
        }) {
            schedule.bound = None;
        }
        if persistent && schedule.bound.is_none() {
            let outputs: HashSet<_> = signature.iter().map(|s| s.edges[4]).collect();
            let inputs = (0..logical).filter(|i| !outputs.contains(i)).collect();
            let storage = slots[..logical]
                .iter()
                .map(|b| self.storage(b.size(), None))
                .collect::<Result<Vec<_>, _>>()?;
            schedule.bound = Some(Bound {
                storage,
                inputs,
                datasets: (0..logical).map(|_| DatasetSlot::default()).collect(),
                owners: vec![Default::default(); logical],
                program: vec![],
            });
        }
        let mut transient = Vec::new();
        let mut alternate = Vec::new();
        let (stable, inputs, owners, datasets, program) = if let Some(bound) = &mut schedule.bound {
            (
                Some(&bound.storage),
                &bound.inputs[..],
                &mut bound.owners[..],
                &mut bound.datasets[..],
                &mut bound.program,
            )
        } else {
            for s in &state {
                if self.resident_bytes() + s.input.size() > RESIDENT_LIMIT {
                    return Ok(false);
                }
                alternate.push(self.track(self.storage(s.input.size(), None)?));
            }
            (None, &[][..], &mut [][..], &mut [][..], &mut transient)
        };
        let group_count = |p: &[Dispatch]| p.iter().map(|d| d.groups.len() as u64).sum::<u64>();
        if program.is_empty() {
            program.reserve(schedule.kernels.len());

            for k in &schedule.kernels {
                let pass = &plan.passes[k.pass];
                let pipeline = if k.classification {
                    &*self.cross_entropy_grad
                } else if k.fused {
                    &*self.fused_dw
                } else {
                    &pass.pipeline
                };
                let n = if k.adam.is_some() {
                    count
                } else {
                    k.uniforms.len().max(if k.alternating { 2 } else { 1 })
                };
                let mut groups = Vec::with_capacity(n);
                let layout = pipeline.get_bind_group_layout(0);
                let mut entries = Vec::with_capacity(k.edges.len() + 2);
                for j in 0..n {
                    entries.clear();
                    fn add<'a>(
                        entries: &mut Vec<wgpu::BindGroupEntry<'a>>,
                        binding: u32,
                        buf: &'a wgpu::Buffer,
                    ) {
                        entries.push(wgpu::BindGroupEntry {
                            binding,
                            resource: buf.as_entire_binding(),
                        });
                    }
                    for &(binding, edge) in &k.edges {
                        add(
                            &mut entries,
                            binding,
                            match edge {
                                Edge::Bank(i, offset) => {
                                    let bank = (j + offset) % 2;
                                    if let Some(buffers) = stable {
                                        &buffers[state[i].indices[bank]]
                                    } else if bank == count % 2 {
                                        &state[i].output
                                    } else {
                                        &alternate[i].buffer
                                    }
                                }
                                Edge::Slot(i) if i < logical && stable.is_some() => {
                                    &stable.unwrap()[i]
                                }
                                Edge::Slot(i) => &slots[i],
                                Edge::Scale => &self.scaling,
                            },
                        );
                    }
                    let u = k
                        .uniforms
                        .get(j)
                        .or(k.uniforms.first())
                        .unwrap_or(&pass.uniform);
                    if let Some(table) = &k.adam {
                        entries.push(wgpu::BindGroupEntry {
                            binding: if k.fused { 11 } else { 3 },
                            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                buffer: &table.buffer,
                                offset: (j * table.stride * 4) as u64,
                                size: std::num::NonZeroU64::new(80),
                            }),
                        });
                        if k.fused {
                            add(&mut entries, 3, &pass.uniform);
                        }
                    } else {
                        add(&mut entries, 3, u);
                    }
                    groups.push(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        layout: &layout,
                        entries: &entries,
                        label: None,
                    }));
                }
                // A permutation constant over this segment can feed all its
                // batches unless the liveness planner reuses its output slot.
                let i = pass.params[4] as usize;
                let once = matches!(tape[i].op, Op::SampleData { mode: 0, .. })
                    && pass.pipeline == *self.sample_data
                    && !advance[i]
                    && signature
                        .iter()
                        .filter(|e| e.edges[4] == signature[i].edges[4])
                        .count()
                        == 1;
                // Groups are constant, ping-pong, or indexed directly by step.
                // Resolve pipeline transitions once, including skipped samplers.
                let set_pipeline = program
                    .last()
                    .is_none_or(|prev| prev.once || prev.pipeline != *pipeline);
                let group_mask = match n {
                    1 => 0,
                    2 => 1,
                    _ => {
                        debug_assert_eq!(n, count);
                        usize::MAX
                    }
                };
                program.push(Dispatch {
                    set_pipeline,
                    group_mask,
                    once,
                    classification: k.classification,
                    pipeline: pipeline.clone(),
                    grid: pass.grid,
                    groups,
                    fused: k.fused,
                    params: pass.params,
                });
            }
            self.bind_groups_created
                .set(self.bind_groups_created.get() + group_count(program));
        } else {
            self.bind_groups_reused
                .set(self.bind_groups_reused.get() + group_count(program));
        }
        let program: &[Dispatch] = program;
        let fused_count = program.iter().filter(|d| d.fused).count();
        #[cfg(unix)]
        let encode_start = thread_cpu_ns();
        #[cfg(unix)]
        if let Some(ns) = prepare_start
            .zip(encode_start)
            .and_then(|(a, b)| b.checked_sub(a))
        {
            self.compiled_prepare_ns
                .set(self.compiled_prepare_ns.get() + ns);
        }
        // All VM tensors are immutable. A recycled physical buffer acquires
        // a different Rc, even if its driver handle is identical.
        // Resolve external slots in one pass rather than scanning the
        // command tape separately for every tensor and AdamW moment.
        let mut identities = vec![std::rc::Weak::new(); logical];
        let mut sources = vec![None; logical];
        if stable.is_some() {
            for (c, s) in tape.iter().zip(&signature) {
                if matches!(c.op, Op::BatchRows { .. } | Op::GatherRows { .. }) {
                    sources[s.edges[0]] = Some(&c.a);
                }
                for (v, i) in [
                    Some(&c.a),
                    Some(&c.b),
                    c.bias.as_ref(),
                    c.variance.as_ref(),
                    Some(&c.output),
                ]
                .into_iter()
                .zip(s.edges)
                {
                    if let Some(v) = v {
                        identities[i] = Rc::downgrade(&v.buffer);
                    }
                }
            }
        }
        let identity = |i: usize| identities[i].clone();
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut copied = 0;
        let resident = std::env::var("REASONSCRIPT_GPU_RESIDENT_REUSE").as_deref() != Ok("0");
        if let Some(buffers) = stable {
            for &i in inputs {
                let data = sources[i].is_some();
                datasets[i].key = sources[i].and_then(|v| v.dataset_key);
                let recurrent = state.iter().find(|s| s.indices[0] == i);
                let key = if resident && (data || recurrent.is_some()) {
                    identity(i)
                } else {
                    Default::default()
                };
                if slots[i] == buffers[i] || (key.strong_count() > 0 && owners[i].ptr_eq(&key)) {
                    let counter = if recurrent.is_some() {
                        &self.state_reuse_bytes
                    } else {
                        &self.dataset_reuse_bytes
                    };
                    counter.set(counter.get() + slots[i].size());
                } else {
                    encoder.copy_buffer_to_buffer(&slots[i], 0, &buffers[i], 0, slots[i].size());
                    copied += slots[i].size();
                }
                // The original input bank will be overwritten. Only the
                // successful final state may claim it on the next call.
                owners[i] = if recurrent.is_some() {
                    Default::default()
                } else {
                    key
                };
            }
        } else {
            for (i, s) in state.iter().enumerate() {
                let dst = if count % 2 == 0 {
                    &s.output
                } else {
                    &alternate[i].buffer
                };
                encoder.copy_buffer_to_buffer(&s.input, 0, dst, 0, s.output.size());
                copied += s.output.size();
            }
        }
        if let Some(timer) = &self.timer {
            // Metal may timestamp only the first dispatch of a merged pass.
            for j in 0..count {
                for d in program {
                    if j > 0 && d.once {
                        continue;
                    }
                    let writes = if d.classification {
                        timer.named("cross_entropy_grad")
                    } else if d.fused {
                        timer.named("conv_dw_adamw")
                    } else {
                        timer.writes(&d.pipeline, &d.params)
                    };
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: None,
                        timestamp_writes: writes,
                    });
                    pass.set_pipeline(&d.pipeline);
                    pass.set_bind_group(0, &d.groups[j & d.group_mask], &[]);
                    pass.dispatch_workgroups(d.grid.0 as u32, d.grid.1 as u32, 1);
                }
            }
        } else {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("compiled CNN loop"),
                timestamp_writes: None,
            });

            for j in 0..count {
                for d in program {
                    if j > 0 && d.once {
                        continue;
                    }
                    if d.set_pipeline {
                        pass.set_pipeline(&d.pipeline);
                    }
                    pass.set_bind_group(0, &d.groups[j & d.group_mask], &[]);
                    pass.dispatch_workgroups(d.grid.0 as u32, d.grid.1 as u32, 1);
                }
            }
        }
        let status = if let Some(buffers) = stable {
            for s in &state {
                copied += s.output.size();
                encoder.copy_buffer_to_buffer(
                    &buffers[s.indices[count % 2]],
                    0,
                    &s.output,
                    0,
                    s.output.size(),
                );
            }
            &buffers[0]
        } else {
            &status
        };
        #[cfg(unix)]
        if let Some(ns) = encode_start
            .zip(thread_cpu_ns())
            .and_then(|(a, b)| b.checked_sub(a))
        {
            self.compiled_encode_ns
                .set(self.compiled_encode_ns.get() + ns);
        }
        let scale = self.loss_scale.get();
        let words = self.read_status(encoder, status).inspect_err(|_| {
            // Submission or readback failed. Do not advertise unconfirmed copies.
            for slot in datasets.iter_mut() {
                slot.key = None;
            }
            owners.fill(Default::default());
        })?;
        self.compiled_runs.set(self.compiled_runs.get() + 1);
        self.dispatches.set(
            self.dispatches.get()
                + (count * program.len() - (count - 1) * program.iter().filter(|d| d.once).count())
                    as u64,
        );
        self.compiled_copy_bytes
            .set(self.compiled_copy_bytes.get() + copied);
        if resident
            && stable.is_some()
            && count % 2 == 0
            && check_flags(&words[..tape.len()]).is_ok()
        {
            for s in &state {
                owners[s.indices[0]] = identity(s.indices[1]);
            }
        }
        self.cross_entropy_backward_fusions.set(
            self.cross_entropy_backward_fusions.get()
                + (count * program.iter().filter(|d| d.classification).count()) as u64,
        );
        let deltas = plan.counters;
        self.account_graphs(cache.total_bytes());
        if check_flags(&words[..tape.len()]).is_err() {
            // No bank has been published. Restore the pre-loop scale and
            // let the VM retry in order, preserving source diagnostics.
            self.restore_scale(scale, self.stable.get());
            self.compiled_fallbacks
                .set(self.compiled_fallbacks.get() + 1);
            return Ok(false);
        }
        if scaled {
            let end = f32::from_bits(words[tape.len()]);
            self.loss_scale.set(end);
            self.stable.set(words[tape.len() + 1]);
            self.scale_growths
                .set(self.scale_growths.get() + (end / scale).log2() as u64);
            self.scale_decisions
                .set(self.scale_decisions.get() + count as u64);
        }
        for (counter, delta) in self.graph_counters().into_iter().zip(deltas) {
            counter.set(counter.get() + delta * count as u64);
        }
        self.compiled_steps
            .set(self.compiled_steps.get() + count as u64);
        self.fused_updates
            .set(self.fused_updates.get() + (count * fused_count) as u64);
        self.backward_passes
            .set(self.backward_passes.get() + count as u64);
        self.operations
            .set(self.operations.get() + (count * tape.len()) as u64);
        self.batches.set(self.batches.get() + 1);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a hardware GPU"]
    fn classification_fusion_requires_private_row_gradients() {
        let gpu = Gpu::new().unwrap();
        let seed = gpu.upload(&[8.]).unwrap();
        let labels = gpu.upload(&[0.25, 0.75, 1., 0.]).unwrap();
        let probs = gpu.upload(&[0.5; 4]).unwrap();
        let expand = |mean| Op::ExpandGrad {
            rank: if mean { 1 } else { 2 },
            mask: if mean { 1 } else { 2 },
            dims: [2, 2, 1, 1, 1, 1, 1, 1],
            mean,
        };
        let (rows, a) = gpu.prepare(expand(true), &seed, &seed).unwrap();
        let (neg, b) = gpu.prepare(Op::Negate, &rows, &rows).unwrap();
        let (terms, c) = gpu.prepare(expand(false), &neg, &neg).unwrap();
        let (weighted, d) = gpu.prepare(Op::Multiply, &terms, &labels).unwrap();
        let (_, e) = gpu
            .prepare(
                Op::SoftmaxGrad {
                    log: true,
                    width: 2,
                    stride: 1,
                },
                &weighted,
                &probs,
            )
            .unwrap();
        let mut tape = vec![a, b, c, d, e];
        assert!(classification_gradient(&tape));
        tape.push(gpu.prepare(Op::Add, &weighted, &labels).unwrap().1);
        assert!(!classification_gradient(&tape));
        tape.pop();
        tape[4].op = Op::SoftmaxGrad {
            log: false,
            width: 2,
            stride: 1,
        };
        assert!(!classification_gradient(&tape));
    }
}
