//! Selection and packing run before graph lookup. Only immutable, in-range
//! uploads own a cache cell. A pool allocation or a speculative output never
//! inherits conversions from its previous contents.
use super::*;

impl DeviceTensor {
    pub(crate) fn cached(&self) -> Option<&wgpu::Buffer> {
        self.conversion.as_ref()?.get()
    }
}

impl Gpu {
    pub(super) fn matrix_simd(&self, m: usize, k: usize, n: usize) -> bool {
        self.simd.is_some()
            && m % 32 == 0
            && n % 32 == 0
            && k % 8 == 0
            && (self.force_simd || (m.min(n) >= 64 && m * n * k >= 128 * 128 * 128))
    }

    fn conv_simd(&self, window: Window, groups: usize) -> bool {
        let [batch, m, h, w] = window.output;
        let n = h * w;
        let k = window.input[1] * window.kernel[0] * window.kernel[1];
        // Bound the grid, including the folded batch axis.
        self.native_half
            && self.simd.is_some()
            && groups == 1
            && m % 32 == 0
            && k % 8 == 0
            && n % 32 == 0
            && n / 32 <= 65535
            && batch * m / 32 <= 65535
            && (self.force_simd || (n >= 128 && k >= 32 && m >= 32))
    }

    pub(super) fn cache_operands(
        &self,
        commands: &[Command],
        encoder: &mut wgpu::CommandEncoder,
        status: &wgpu::Buffer,
    ) {
        if (self.budget.is_some() && self.cache_limit() == 0)
            || !self.native_half
            || self.simd.is_none()
        {
            return;
        }
        for (slot, c) in commands.iter().enumerate() {
            let inputs = match c.op {
                Op::Matmul { m, k, n } | Op::MatmulGrad { m, k, n, .. }
                    if self.matrix_simd(m, k, n) =>
                {
                    [Some(&c.a), Some(&c.b)]
                }
                Op::Conv2d { window, groups } if self.conv_simd(window, groups) => {
                    [Some(&c.a), Some(&c.b)]
                }
                _ => continue,
            };
            for input in inputs.into_iter().flatten() {
                let Some(cell) = &input.conversion else {
                    continue;
                };
                if cell.get().is_some() {
                    self.cache_hits.set(self.cache_hits.get() + 1);
                    continue;
                }
                let size = input.len().div_ceil(2) as u64 * 4;
                if self.cache_bytes.get() + size > 32 * 1024 * 1024 {
                    continue;
                }
                let mut packed = None;
                self.pack_operand(encoder, input, status, slot, &mut packed);
                cell.set(packed.unwrap()).expect("new conversion");
                self.cache_bytes.set(self.cache_bytes.get() + size);
            }
        }
    }

    pub(super) fn convolution(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        c: &Command,
        status: &wgpu::Buffer,
        slot: usize,
        scratch: &mut [Option<wgpu::Buffer>; 2],
    ) -> bool {
        let (window, kind) = match c.op {
            Op::Conv2d { window, groups: 1 }
                if self.conv_simd(window, 1)
                    && !c.bias.as_ref().is_some_and(|v| v.half_len.is_some()) =>
            {
                (window, 0)
            }
            Op::ConvGrad {
                window,
                groups: 1,
                weights,
            } if self.conv_simd(window, 1)
                && c.bias.is_none()
                && (!c.has_half()
                    || (weights
                        && c.b.half_len.is_some()
                        && c.a.half_len.is_none()
                        && c.output.half_len.is_none()))
                && window.input[1] % 32 == 0
                && window.input[2] * window.input[3] % 32 == 0 =>
            {
                (window, if weights { 2 } else { 1 })
            }
            _ => return false,
        };
        let [batch, m, h, w] = window.output;
        let ci = window.input[1];
        let n = h * w;
        let grid = match kind {
            0 => (n / 32, batch * m / 32),
            1 => (window.input[2] * window.input[3] / 32, batch * ci / 32),
            _ => (ci / 32, window.kernel.iter().product::<usize>() * m / 32),
        };
        let variant = match kind {
            0 if window.kernel == [3, 3]
                && window.stride == [1, 1]
                && window.padding == [1, 1]
                && window.dilation == [1, 1] =>
            {
                3
            }
            2 if c.b.half_len.is_some()
                && window.kernel == [3, 3]
                && window.padding == [1, 1]
                && window.stride == [1, 1]
                && window.dilation == [1, 1]
                && w % 8 == 0 =>
            {
                5
            }
            2 if c.b.half_len.is_some() => 4,
            _ => kind,
        };
        let direct = kind == 0 && window.pointwise();
        if grid.0 > 65535 || grid.1 > 65535 || (!direct && self.conv_kernel(variant, 0).is_none()) {
            return false;
        }
        let [left, right] = scratch;
        let (a, b) = match kind {
            0 => (
                self.pack_operand(encoder, &c.b, status, slot, left),
                self.pack_operand(encoder, &c.a, status, slot, right),
            ),
            1 => (c.b.buffer.as_ref(), c.a.buffer.as_ref()),
            _ => (c.a.buffer.as_ref(), c.b.buffer.as_ref()),
        };
        let mut p = [0; 20];
        window.params(&mut p);
        p[4] = slot as u32;
        p[5] = u32::from(c.bias.is_some());
        p[6] = 1 + variant as u32;
        let bias = c.bias.as_ref().map_or(a, |t| t.buffer.as_ref());
        let (pipeline, grid) = if direct {
            p[..3].copy_from_slice(&[m as u32, ci as u32, n as u32]);
            (self.simd.as_ref().unwrap(), grid)
        } else {
            if variant == 3 {
                self.specialized.set(self.specialized.get() + 1);
            }
            if variant >= 4 {
                self.half_grad.set(self.half_grad.get() + 1);
            }
            let choice = self.tune_conv(variant, p, grid, [a, b, bias], c.output.len());
            if choice == 1 {
                self.small_tiles.set(self.small_tiles.get() + 1);
            }
            (
                self.conv_kernel(variant, choice).unwrap(),
                (grid.0 << choice, grid.1 << choice),
            )
        };
        self.encode(
            encoder,
            pipeline,
            p,
            &[
                (0, a),
                (1, b),
                (2, &c.output.buffer),
                (4, status),
                (5, bias),
            ],
            grid,
        );
        let count = if kind == 0 {
            &self.simd_conv
        } else {
            &self.simd_grad
        };
        count.set(count.get() + 1);
        true
    }

    // The user's encoder has not been submitted yet. Use isolated buffers
    // and status so probes neither consume pending results nor write to them.
    fn tune_conv(
        &self,
        kind: usize,
        mut p: [u32; 20],
        grid: (usize, usize),
        inputs: [&wgpu::Buffer; 3],
        len: usize,
    ) -> usize {
        p[4] = 0;
        if let Some((_, choice)) = self.choices.borrow().iter().find(|(key, _)| key == &p) {
            return *choice;
        }
        if self.budget.is_some()
            || grid.0 > 32767
            || grid.1 > 32767
            || std::env::var("REASONSCRIPT_GPU_AUTOTUNE").as_deref() != Ok("1")
            || inputs.iter().map(|b| b.size()).sum::<u64>() + len as u64 * 4 > 32 << 20
        {
            return 0;
        }
        let mut disk = tuning::load(self.tuning_id);
        if let Some(&(_, choice)) = disk.iter().find(|(key, _)| key == &p) {
            if self.conv_kernel(kind, choice).is_some() {
                self.tune_hits.set(self.tune_hits.get() + 1);
                self.remember(p, choice);
                return choice;
            }
        }
        if !self
            .device
            .features()
            .contains(wgpu::Features::TIMESTAMP_QUERY)
        {
            return 0;
        }
        let Some(small) = self.conv_kernel(kind, 1) else {
            return 0;
        };
        let kernels = [self.conv_kernel(kind, 0).unwrap(), small];
        let [a, b, bias] = inputs.map(|v| self.output(v.size() as usize / 4));
        let out = self.output(len);
        let status = self.output(1);
        let uniform = self.uniform(&p);
        let groups = [0, 1].map(|i| {
            self.bind_group(
                kernels[i],
                &[(0, &a), (1, &b), (2, &out), (4, &status), (5, &bias)],
                &uniform,
            )
        });
        // Alternate the order after a warm-up pair. All probes share
        // one submission and one timestamp readback, outside user profiling.
        let queries = self.device.create_query_set(&wgpu::QuerySetDescriptor {
            label: None,
            ty: wgpu::QueryType::Timestamp,
            count: 18,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        // Metal may omit the final timestamp pair. Exclude a trailing probe.
        let order = [0, 1, 1, 0, 0, 1, 1, 0, 0];
        for (index, i) in order.into_iter().enumerate() {
            let q = index as u32 * 2;
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: None,
                timestamp_writes: Some(wgpu::ComputePassTimestampWrites {
                    query_set: &queries,
                    beginning_of_pass_write_index: Some(q),
                    end_of_pass_write_index: Some(q + 1),
                }),
            });
            pass.set_pipeline(kernels[i]);
            pass.set_bind_group(0, &groups[i], &[]);
            pass.dispatch_workgroups((grid.0 << i) as u32, (grid.1 << i) as u32, 1);
        }
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 128,
            usage: Usage::QUERY_RESOLVE | Usage::COPY_DST | Usage::COPY_SRC,
            mapped_at_creation: false,
        });
        encoder.resolve_query_set(&queries, 0..16, &buf, 0);
        let Ok(data) = self.read(encoder, &buf) else {
            return 0;
        };
        let mut times = [[0u64; 3]; 2];
        for (index, t) in data.chunks_exact(4).enumerate().skip(2) {
            let start = t[0] as u64 | ((t[1] as u64) << 32);
            let end = t[2] as u64 | ((t[3] as u64) << 32);
            if start == 0 || end <= start {
                return 0;
            }
            times[order[index]][index / 2 - 1] = end - start;
        }
        for samples in &mut times {
            samples.sort();
        }
        let choice = usize::from(times[1][1] < times[0][1]);
        self.tunes.set(self.tunes.get() + 1);
        self.remember(p, choice);
        disk.reverse();
        disk.push((p, choice));
        let _ = tuning::save(self.tuning_id, &disk);
        choice
    }

    fn remember(&self, p: [u32; 20], choice: usize) {
        let mut choices = self.choices.borrow_mut();
        if choices.len() == 64 {
            choices.remove(0);
        }
        choices.push((p, choice));
    }
}

impl Window {
    fn pointwise(self) -> bool {
        self.kernel == [1, 1] && self.stride == [1, 1] && self.padding == [0, 0]
    }
}

impl Command {
    pub(super) fn has_half(&self) -> bool {
        [&self.a, &self.b, &self.output]
            .into_iter()
            .chain(&self.bias)
            .chain(&self.variance)
            .any(|v| v.half_len.is_some())
    }
}

impl Gpu {
    // ReLU results stay packed across graph boundaries. Expand only at
    // consumers without a packed input path, on the same GPU queue.
    pub(super) fn expanded(
        &self,
        cmd: &Command,
        slot: usize,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Option<Command> {
        if matches!(
            cmd.op,
            Op::BatchRows { .. }
                | Op::GatherRows { .. }
                | Op::Pool2d { .. }
                | Op::Add
                | Op::Multiply
                | Op::Subtract
                | Op::ReluGrad
                | Op::Log
                | Op::Negate
                | Op::LogGrad
                | Op::Sgd(_)
        ) {
            return None;
        }
        if let Op::Matmul { m, k, n } | Op::MatmulGrad { m, k, n, .. } = cmd.op {
            if self.native_half && self.matrix_simd(m, k, n) {
                return None;
            }
        }
        // Native product helpers can read packed activation pairs directly.
        if self.native_half
            && matches!(cmd.op, Op::Conv2d { .. } | Op::ConvGrad { .. })
            && !cmd.bias.as_ref().is_some_and(|t| t.half_len.is_some())
        {
            return None;
        }
        if !cmd.has_half() {
            return None;
        }
        let mut result = cmd.clone();
        let mut expanded: Vec<(wgpu::Buffer, DeviceTensor)> = vec![];
        for input in [&mut result.a, &mut result.b]
            .into_iter()
            .chain(&mut result.bias)
            .chain(&mut result.variance)
        {
            let Some(len) = input.half_len else {
                continue;
            };
            if let Some((_, t)) = expanded.iter().find(|(b, _)| b == input.buffer.as_ref()) {
                *input = t.clone();
                continue;
            }
            let mut p = [0; 20];
            p[0] = len as u32;
            p[4] = slot as u32;
            let dest = self.output(len);
            self.encode(
                encoder,
                &self.widen_half,
                p,
                &[(0, &input.buffer), (2, &dest)],
                (len.div_ceil(256), 1),
            );
            // The graph owns this scratch allocation, outside the tensor pool.
            let t = DeviceTensor {
                gpu: input.gpu.clone(),
                buffer: Rc::new(dest),
                half_len: None,
                conversion: None,
                order_size: None,
                scratch: true,
                dataset_key: None,
                graph_view: false,
            };
            expanded.push((input.buffer.as_ref().clone(), t.clone()));
            *input = t;
        }
        Some(result)
    }
}
