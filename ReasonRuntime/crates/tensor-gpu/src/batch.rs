//! Record commands without retaining VM handles. Each logical result owns its
//! own status slot, even when two operations share a dispatch.
use super::*;
#[path = "cnn.rs"]
mod cnn;
#[path = "graph.rs"]
pub(crate) mod graph;
#[path = "select.rs"]
mod select;
#[path = "training.rs"]
mod training;

#[path = "recovery.rs"]
mod recovery;
pub use recovery::Recovery;

#[derive(Clone)]
pub struct Command {
    op: Op,
    a: DeviceTensor,
    b: DeviceTensor,
    bias: Option<DeviceTensor>,
    variance: Option<DeviceTensor>,
    pack_mask: u32,
    output: DeviceTensor,
}

// The tape owns every remaining handle of a dead temporary. Reject inputs
// to the current and preceding dispatch (an elementwise pair may fuse).
// Only consider outputs first defined on this tape, so retry is safe.
fn expired<'a>(
    tape: &'a [Command],
    count: usize,
    a: &DeviceTensor,
    b: &DeviceTensor,
    op: Op,
) -> Option<&'a DeviceTensor> {
    if tape.len() > 128 {
        return None;
    }
    let last = tape.last()?;
    let may_fuse = matches!(op, Op::Multiply | Op::Add | Op::Reduce { .. } | Op::Relu);
    tape.iter().rev().take(12).map(|c| &c.output).find(|t| {
        let same = |v: &DeviceTensor| Rc::ptr_eq(&t.buffer, &v.buffer);
        if t.half_len.is_some()
            || t.len() != count
            || !Rc::ptr_eq(&t.gpu, &a.gpu)
            || same(a)
            || same(b)
            || (may_fuse && (same(&last.a) || same(&last.b) || same(&last.output)))
        {
            return false;
        }
        let mut refs = 0;
        for cmd in tape {
            if refs == 0 && (same(&cmd.a) || same(&cmd.b)) {
                return false;
            }
            refs += usize::from(same(&cmd.a))
                + usize::from(same(&cmd.b))
                + usize::from(same(&cmd.output));
        }
        refs == Rc::strong_count(&t.buffer)
    })
}

impl Command {
    pub fn convolution_node(&self) -> bool {
        matches!(self.op, Op::Conv2d { .. })
    }
    fn scale_node(&self) -> bool {
        matches!(self.op, Op::ScaleLoss)
    }

    /// Reverse matrix products have one full-precision upstream gradient.
    pub fn preserve_gradient(&mut self, left: bool) {
        self.pack_mask = if left { 2 } else { 1 };
    }
    fn activates(&self, source: &Self) -> bool {
        !self.has_half()
            && !source.has_half()
            && matches!(self.op, Op::Relu)
            && self.a.buffer == source.output.buffer
    }

    fn bias_after(&self, source: &Self, m: usize, n: usize) -> Option<(&wgpu::Buffer, Bias)> {
        if self.has_half() || source.has_half() {
            return None;
        }
        let layout = match self.op {
            Op::BiasAdd {
                m: rows,
                n: cols,
                bias,
            } if (rows, cols) == (m, n) => bias,
            Op::Add => Bias { rows: m, cols: n },
            _ => return None,
        };
        // A self-add needs the product as both operands, not an external bias.
        match (
            self.a.buffer == source.output.buffer,
            self.b.buffer == source.output.buffer,
        ) {
            (true, false) => Some((&self.b.buffer, layout)),
            (false, true) if matches!(self.op, Op::Add) => Some((&self.a.buffer, layout)),
            _ => None,
        }
    }

    fn elementwise(&self) -> bool {
        matches!(self.op, Op::Add | Op::Multiply)
    }

    fn consumer<'a>(&'a self, next: &'a Self) -> Option<(&'a wgpu::Buffer, bool)> {
        if self.has_half() || next.has_half() || !self.elementwise() || !next.elementwise() {
            return None;
        }
        match (
            self.output.buffer == next.a.buffer,
            self.output.buffer == next.b.buffer,
        ) {
            (true, true) => Some((&self.a.buffer, true)),
            (true, false) => Some((&next.b.buffer, false)),
            (false, true) => Some((&next.a.buffer, false)),
            _ => None,
        }
    }
}

impl Gpu {
    fn output(&self, count: usize) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: count as u64 * 4,
            usage: Usage::STORAGE | Usage::COPY_SRC,
            mapped_at_creation: false,
        })
    }

    pub fn prepare(
        self: &Rc<Self>,
        op: Op,
        a: &DeviceTensor,
        b: &DeviceTensor,
    ) -> Result<(DeviceTensor, Command), String> {
        self.prepare_with_bias(op, a, b, None)
    }

    pub fn prepare_with_bias(
        self: &Rc<Self>,
        op: Op,
        a: &DeviceTensor,
        b: &DeviceTensor,
        bias: Option<&DeviceTensor>,
    ) -> Result<(DeviceTensor, Command), String> {
        if matches!(op, Op::Update(_)) {
            return Err("use prepare_update for optimizer state".into());
        }
        self.prepare_inner(op, a, b, bias, None, &[])
    }

    /// Only the private adjoint tape may overwrite expired intermediates.
    pub fn prepare_reverse(
        self: &Rc<Self>,
        op: Op,
        a: &DeviceTensor,
        b: &DeviceTensor,
        tape: &[Command],
    ) -> Result<(DeviceTensor, Command), String> {
        self.prepare_inner(op, a, b, None, None, tape)
    }

    fn prepare_inner(
        self: &Rc<Self>,
        op: Op,
        a: &DeviceTensor,
        b: &DeviceTensor,
        bias: Option<&DeviceTensor>,
        variance: Option<&DeviceTensor>,
        tape: &[Command],
    ) -> Result<(DeviceTensor, Command), String> {
        if matches!(op, Op::GatherRows { .. }) && b.half_len.is_some() {
            return Err("packed indices are not supported".into());
        }
        if let Op::Linear {
            m, n, bias: layout, ..
        } = op
        {
            let value = bias.ok_or("missing linear bias")?;
            if !Rc::ptr_eq(self, &value.gpu)
                || Bias::new(&[layout.rows, layout.cols], m, n).is_none()
                || layout.rows.checked_mul(layout.cols) != Some(value.len())
            {
                return Err("invalid linear bias".into());
            }
        }
        if !Rc::ptr_eq(self, &a.gpu) || !Rc::ptr_eq(self, &b.gpu) {
            return Err("GPU context mismatch".into());
        }
        let count = match op {
            Op::BatchNorm {
                channels,
                spatial,
                epsilon,
                gradient,
            } => {
                let coeffs = if gradient == 4 {
                    channels.saturating_mul(2)
                } else {
                    channels
                };
                if channels == 0
                    || channels > 65535
                    || spatial == 0
                    || channels
                        .checked_mul(spatial)
                        .is_none_or(|size| a.len() % size != 0)
                    || gradient > 5
                    || !epsilon.is_finite()
                    || (if gradient == 4 {
                        !(0.0..=1.).contains(&epsilon)
                    } else {
                        epsilon <= 0.
                    })
                    || b.len()
                        != if matches!(gradient, 0 | 4 | 5) {
                            coeffs
                        } else {
                            a.len()
                        }
                    || bias.is_none_or(|t| t.len() != coeffs || !Rc::ptr_eq(self, &t.gpu))
                {
                    return Err("invalid batch normalization".into());
                }
                if matches!(gradient, 2..=4) {
                    coeffs
                } else {
                    a.len()
                }
            }
            Op::SampleData {
                count,
                mode,
                width,
                image,
                transform,
                ..
            } => {
                let [height, pad, mean, sd] = transform;
                if mode == 4
                    && (height == 0
                        || width == 0
                        || image % width != 0
                        || (image / width) % height as usize != 0
                        || pad > height
                        || pad as usize > width
                        || !f32::from_bits(mean).is_finite()
                        || !f32::from_bits(sd).is_finite()
                        || f32::from_bits(sd) <= 0.)
                {
                    return Err("invalid image transform".into());
                }
                if count > 1 << 24
                    || mode > 4
                    || (matches!(mode, 2 | 4)
                        && (width == 0
                            || image == 0
                            || image % width != 0
                            || count % image != 0
                            || a.len() != count))
                {
                    return Err("invalid sampling dimensions".into());
                }
                count
            }
            Op::BatchRows {
                rows,
                width,
                start,
                len,
            } => {
                if rows.checked_mul(width) != Some(a.len()) || start >= rows || len > rows - start {
                    return Err("invalid batch bounds".into());
                }
                len * width
            }
            Op::GatherRows { rows, width } => {
                if rows == 0 || width == 0 || rows.checked_mul(width) != Some(a.len()) {
                    return Err("invalid dataset dimensions".into());
                }
                b.len().checked_mul(width).ok_or("batch size overflow")?
            }
            Op::ConvGrad {
                window,
                groups,
                weights,
            } => {
                let input = window
                    .input
                    .into_iter()
                    .try_fold(1usize, usize::checked_mul)
                    .ok_or("input overflow")?;
                if window.validate(input)? != a.len()
                    || groups == 0
                    || window.input[1] % groups != 0
                    || window.output[1] % groups != 0
                {
                    return Err("invalid convolution gradient".into());
                }
                let weight = [
                    window.output[1],
                    window.input[1] / groups,
                    window.kernel[0],
                    window.kernel[1],
                ]
                .into_iter()
                .try_fold(1usize, usize::checked_mul)
                .ok_or("weight overflow")?;
                if b.len() != if weights { input } else { weight } {
                    return Err("invalid saved tensor".into());
                }
                if weights {
                    weight
                } else {
                    input
                }
            }
            Op::PoolGrad { window, .. } => {
                if window.validate(b.len())? != a.len()
                    || window.input[1] != window.output[1]
                    || window.dilation != [1, 1]
                {
                    return Err("invalid pooling gradient".into());
                }
                b.len()
            }
            Op::ExpandGrad {
                rank, mask, dims, ..
            } => {
                if rank > 8 {
                    return Err("invalid gradient rank".into());
                }
                let mut size = 1usize;
                let mut reduced = 1usize;
                for (i, &dim) in dims[..rank].iter().enumerate() {
                    size = size.checked_mul(dim as usize).ok_or("gradient overflow")?;
                    if mask & (1 << i) != 0 {
                        reduced *= dim as usize;
                    }
                }
                if reduced == 0 || size / reduced != a.len() {
                    return Err("invalid gradient shape".into());
                }
                size
            }
            Op::SoftmaxGrad { width, stride, .. }
                if width
                    .checked_mul(stride)
                    .is_none_or(|span| span == 0 || a.len() % span != 0) =>
            {
                return Err("invalid softmax gradient".into())
            }
            Op::Conv2d { window, groups } => {
                let count = window.validate(a.len())?;
                let ic = window.input[1];
                let oc = window.output[1];
                if groups == 0
                    || ic % groups != 0
                    || oc % groups != 0
                    || [oc, ic / groups, window.kernel[0], window.kernel[1]]
                        .into_iter()
                        .try_fold(1usize, usize::checked_mul)
                        != Some(b.len())
                    || bias.is_some_and(|v| !Rc::ptr_eq(self, &v.gpu) || v.len() != oc)
                {
                    return Err("invalid GPU convolution weights or bias".into());
                }
                count
            }
            Op::Pool2d { window, .. } => {
                let count = window.validate(a.len())?;
                if window.input[1] != window.output[1]
                    || window.dilation != [1, 1]
                    || window.kernel[0] as u128 * window.kernel[1] as u128 > u32::MAX as u128
                {
                    return Err("invalid GPU pooling window".into());
                }
                count
            }
            Op::Transpose(dims) => {
                if !dims
                    .into_iter()
                    .try_fold(1usize, usize::checked_mul)
                    .is_some_and(|block| block > 0 && a.len() % block == 0)
                {
                    return Err("invalid GPU transpose".into());
                }
                a.len()
            }
            Op::Softmax { width, stride } => {
                let span = width.checked_mul(stride).ok_or("softmax stride overflow")?;
                if span == 0 || a.len() % span != 0 {
                    return Err("invalid softmax dimensions".into());
                }
                a.len()
            }
            Op::BiasAdd { m, n, bias } => {
                if m.checked_mul(n) != Some(a.len())
                    || bias.rows.checked_mul(bias.cols) != Some(b.len())
                    || Bias::new(&[bias.rows, bias.cols], m, n).is_none()
                {
                    return Err("invalid bias shape".into());
                }
                a.len()
            }
            Op::MatmulGrad { m, k, n, .. }
            | Op::Matmul { m, k, n }
            | Op::Linear { m, k, n, .. } => {
                if k == 0 || m.checked_mul(k) != Some(a.len()) || k.checked_mul(n) != Some(b.len())
                {
                    return Err("invalid matrix dimensions".into());
                }
                m.checked_mul(n).ok_or("output overflow")?
            }
            Op::Reduce {
                width,
                rank,
                dims,
                mask,
                ..
            } => {
                if width == 0 || a.len() % width != 0 || rank > 8 || (rank == 0 && mask != 0) {
                    return Err("invalid reduction".into());
                }
                if rank > 0 {
                    let mut total = 1usize;
                    let mut reduced = 1usize;
                    for (i, &d) in dims[..rank].iter().enumerate() {
                        total = total.checked_mul(d as usize).ok_or("shape overflow")?;
                        if mask & (1 << i) != 0 {
                            reduced *= d as usize;
                        }
                    }
                    if total != a.len() || reduced != width {
                        return Err("invalid reduction axes".into());
                    }
                }
                a.len() / width
            }
            _ if a.len() == b.len() => a.len(),
            _ => return Err("unequal element counts".into()),
        };
        if count == 0 || !self.supports_dispatch(op, count) {
            return Err("GPU buffer or dispatch limit exceeded".into());
        }
        let mut output =
            if matches!(op, Op::Relu | Op::Pool2d { .. }) && self.activation_half && count >= 2 {
                let bytes = count.div_ceil(2) as u64 * 4;
                if self.resident_bytes() + bytes > RESIDENT_LIMIT {
                    return Err("GPU residency budget exceeded".into());
                }
                let mut out = self.track(self.storage(bytes, None)?);
                out.half_len = Some(count);
                self.half_bytes.set(self.half_bytes.get() + bytes);
                self.activation_saved
                    .set(self.activation_saved.get() + count as u64 * 4 - bytes);
                out
            } else if let Some(buffer) = expired(tape, count, a, b, op) {
                self.reverse_reuses.set(self.reverse_reuses.get() + 1);
                buffer.clone()
            } else {
                if self.resident_bytes() + count as u64 * 4 > RESIDENT_LIMIT {
                    return Err("GPU residency budget exceeded".into());
                }
                self.track(self.storage(count as u64 * 4, None)?)
            };
        if matches!(op, Op::SampleData { mode: 0, .. }) {
            output.order_size = Some(count);
        } else if matches!(op, Op::BatchRows { .. }) {
            output.order_size = a.order_size;
        }
        let command = Command {
            op,
            a: a.clone(),
            b: b.clone(),
            bias: bias.cloned(),
            variance: variance.cloned(),
            pack_mask: if a.half_len.is_some() { 4 } else { 3 },
            output: output.clone(),
        };
        Ok((output, command))
    }

    pub fn submit_backward(&self, commands: &[Command]) -> Result<(), DispatchError> {
        let previous_steps = self.optimizer_steps.get();
        self.finish_backward(commands, previous_steps, self.submit(commands))
    }

    // A scaled attempt must retain its commands until the result is known.
    // Unscaled launches can release all tensor references immediately.
    pub fn finish_backward(
        &self,
        commands: &[Command],
        previous_steps: u64,
        mut attempt: Result<(), DispatchError>,
    ) -> Result<(), DispatchError> {
        let scaled = commands.iter().any(Command::scale_node);
        loop {
            // Dispatches count physical work. Only successful submissions
            // contribute parameter updates visible to the training loop.
            if attempt.is_err() {
                self.optimizer_steps.set(previous_steps);
            }
            match attempt {
                Err(DispatchError::NonFinite { .. }) if scaled && self.retry.replace(false) => {
                    self.scale_retries.set(self.scale_retries.get() + 1);
                    attempt = self.submit(commands);
                }
                result => {
                    result?;
                    break;
                }
            }
        }
        self.backward_passes.set(self.backward_passes.get() + 1);
        Ok(())
    }

    fn status(&self, words: &[u32], scaled: bool) -> Result<(), DispatchError> {
        if !scaled {
            return check_flags(words);
        }
        let (flags, state) = words.split_at(words.len() - 3);
        self.loss_scale.set(f32::from_bits(state[0]));
        self.stable.set(state[1]);
        self.retry.set(state[2] == 1);
        if state[2] == 1 {
            // Restore the GPU-selected state before retry, even if a later
            // speculative step already advanced the queue.
            self.queue
                .write_buffer(&self.scaling, 0, bytemuck::cast_slice(&state[..2]));
        }
        if state[2] == 2 {
            self.scale_growths.set(self.scale_growths.get() + 1);
        }
        check_flags(flags)
    }

    pub fn submit(&self, commands: &[Command]) -> Result<(), DispatchError> {
        if commands.is_empty() {
            return Ok(());
        }
        let (encoder, status) = self.encode_batch(commands)?;
        self.status(
            &self.read_status(encoder, &status)?,
            commands.iter().any(Command::scale_node),
        )
    }

    pub fn launch(&self, commands: &[Command]) -> Result<Flight, DispatchError> {
        if commands.is_empty() || self.timer.is_some() {
            return Err("async requires a nonempty unprofiled batch"
                .to_owned()
                .into());
        }
        let (mut encoder, status) = self.encode_batch(commands)?;
        self.check_submission()?;
        let buffer = self.stage_status(&mut encoder, &status);
        self.queue.submit([encoder.finish()]);
        self.async_submissions.set(self.async_submissions.get() + 1);
        Ok(Flight {
            scaled: commands.iter().any(Command::scale_node),
            range: 0..(buffer.size() as usize / 4),
            mapping: self.map_status(buffer),
        })
    }

    fn stage_status(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        status: &wgpu::Buffer,
    ) -> wgpu::Buffer {
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("async status"),
            size: status.size(),
            usage: Usage::MAP_READ | Usage::COPY_DST,
            mapped_at_creation: false,
        });
        encoder.copy_buffer_to_buffer(status, 0, &buffer, 0, status.size());
        buffer
    }

    fn map_status(&self, buffer: wgpu::Buffer) -> Rc<Mapping> {
        let (tx, rx) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });

        Rc::new(Mapping {
            buffer,
            rx,
            device: self.device.clone(),
            ready: Cell::new(false),
        })
    }

    pub fn profiling(&self) -> bool {
        self.timer.is_some()
    }

    fn encode_batch(
        &self,
        commands: &[Command],
    ) -> Result<(wgpu::CommandEncoder, wgpu::Buffer), DispatchError> {
        self.append_batch(
            self.device.create_command_encoder(&Default::default()),
            commands,
        )
    }

    fn append_batch(
        &self,
        mut encoder: wgpu::CommandEncoder,
        commands: &[Command],
    ) -> Result<(wgpu::CommandEncoder, wgpu::Buffer), DispatchError> {
        if commands
            .iter()
            .any(|c| !std::ptr::eq(c.output.gpu.as_ref(), self))
        {
            return Err(DispatchError::Device("GPU context mismatch".into()));
        }
        let scaled = commands.iter().any(Command::scale_node);
        let status = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("tensor status"),
                contents: bytemuck::cast_slice(&vec![
                    u32::MAX;
                    commands.len() + if scaled { 3 } else { 0 }
                ]),
                usage: Usage::STORAGE | Usage::COPY_SRC,
            });
        self.cache_operands(commands, &mut encoder, &status);
        if !self.replay(commands, &status, &mut encoder) {
            // Commands execute sequentially, so two packed workspaces suffice
            // even for a long batch of different matrix products.
            let mut scratch = [None, None];
            let mut slot = 0;
            while slot < commands.len() {
                let cmd = &commands[slot];
                if self.convolution(&mut encoder, cmd, &status, slot, &mut scratch) {
                    slot += 1;
                    continue;
                }
                let expanded = self.expanded(cmd, slot, &mut encoder);
                let cmd = expanded.as_ref().unwrap_or(cmd);
                let mut params = [0u32; 20];
                params[4] = slot as u32;
                let mut buffers = vec![
                    (0, cmd.a.buffer.as_ref()),
                    (1, cmd.b.buffer.as_ref()),
                    (2, cmd.output.buffer.as_ref()),
                    (4, &status),
                ];
                if let Some(n) = self.loss(&mut encoder, &commands[slot..], &status, params) {
                    slot += n;
                    continue;
                }
                // Narrowing a permutation and gathering images and labels
                // needs only one pass. Preserve the observable index slice.
                if let [ids, x, y, ..] = &commands[slot..] {
                    if let (
                        Op::BatchRows {
                            width: 1,
                            start,
                            len,
                            ..
                        },
                        Op::GatherRows { rows, width },
                        Op::GatherRows { rows: r, width: w },
                    ) = (ids.op, x.op, y.op)
                    {
                        if rows == r
                            && ids.a.half_len.is_none()
                            && ids.output.buffer == x.b.buffer
                            && x.b.buffer == y.b.buffer
                            && [&ids.a, &x.a, &y.a].iter().all(|v| {
                                v.buffer != x.output.buffer
                                    && v.buffer != y.output.buffer
                                    && v.buffer != ids.output.buffer
                            })
                            && x.output.buffer != y.output.buffer
                        {
                            params[..3].copy_from_slice(&[
                                x.output.len() as u32,
                                width as u32,
                                rows as u32,
                            ]);
                            params[5] = start as u32;
                            params[7] = x.a.half_len.is_some() as u32;
                            params[8..12].copy_from_slice(&[
                                y.output.len() as u32,
                                w as u32,
                                y.a.half_len.is_some() as u32,
                                len as u32,
                            ]);
                            self.encode(
                                &mut encoder,
                                &self.gather_window,
                                params,
                                &[
                                    (0, &x.a.buffer),
                                    (1, &ids.a.buffer),
                                    (2, &x.output.buffer),
                                    (4, &status),
                                    (5, &y.a.buffer),
                                    (6, &y.output.buffer),
                                    (7, &ids.output.buffer),
                                ],
                                (x.output.len().max(y.output.len()).div_ceil(256), 1),
                            );
                            self.loader_batches.set(self.loader_batches.get() + 3);
                            slot += 3;
                            continue;
                        }
                    }
                }
                let mut consumed = 1;
                let (pipeline, x, y): (&wgpu::ComputePipeline, usize, usize) = match cmd.op {
                    Op::BatchNorm {
                        channels,
                        spatial,
                        epsilon,
                        gradient,
                    } => {
                        params[..4].copy_from_slice(&[
                            cmd.a.len() as u32,
                            channels as u32,
                            spatial as u32,
                            gradient,
                        ]);
                        params[5] = epsilon.to_bits();
                        buffers.push((5, cmd.bias.as_ref().unwrap().buffer.as_ref()));
                        (&self.batch_norm, channels, 1)
                    }
                    Op::SampleData {
                        count,
                        seed,
                        stream,
                        mode,
                        width,
                        image,
                        flip,
                        noise,
                        transform,
                    } => {
                        params[12..16].copy_from_slice(&transform);
                        buffers.remove(1);
                        params[..4].copy_from_slice(&[count as u32, seed, stream, mode]);
                        params[8..12].copy_from_slice(&[
                            width as u32,
                            image as u32,
                            flip.to_bits(),
                            noise.to_bits(),
                        ]);
                        (&self.sample_data, count.div_ceil(256), 1)
                    }
                    Op::GatherRows { rows, width } | Op::BatchRows { rows, width, .. } => {
                        params[7] = u32::from(cmd.a.half_len.is_some());
                        if let Op::BatchRows { start, .. } = cmd.op {
                            params[3] = 1;
                            params[5] = start as u32;
                        }
                        params[..3].copy_from_slice(&[
                            cmd.output.len() as u32,
                            width as u32,
                            rows as u32,
                        ]);
                        self.loader_batches.set(self.loader_batches.get() + 1);
                        // Two gathers using the same index stream can share a
                        // dispatch. Sequential windows can diverge on replay.
                        let pair = commands.get(slot + 1).filter(|next| {
                            matches!(cmd.op, Op::GatherRows { .. })
                                && matches!(next.op,Op::GatherRows{rows:r,..} if r==rows)
                                && next.b.buffer == cmd.b.buffer
                                && next.a.buffer != cmd.output.buffer
                                && next.output.buffer != cmd.output.buffer
                                && next.output.buffer != cmd.a.buffer
                        });
                        if let Some(next) = pair {
                            params[8] = next.output.len() as u32;
                            params[9] = (next.output.len() / cmd.b.len()) as u32;
                            params[10] = next.a.half_len.is_some() as u32;
                            buffers.extend([
                                (5, next.a.buffer.as_ref()),
                                (6, next.output.buffer.as_ref()),
                            ]);
                            consumed = 2;
                            self.loader_batches.set(self.loader_batches.get() + 1);
                            (
                                &self.gather_pair,
                                cmd.output.len().max(next.output.len()).div_ceil(256),
                                1,
                            )
                        } else {
                            (&self.gather_rows, cmd.output.len().div_ceil(256), 1)
                        }
                    }
                    Op::Update(update) => {
                        let n = cmd.output.len();
                        params[0] = n as u32;
                        update.params(&mut params);
                        let state = cmd.bias.as_ref().unwrap_or(&cmd.b);
                        let variance = cmd.variance.as_ref().unwrap_or(&cmd.b);
                        buffers.extend([(5, state.buffer.as_ref()), (8, variance.buffer.as_ref())]);
                        if matches!(update, Update::Momentum { .. } | Update::Adam { .. }) {
                            self.optimizer_steps.set(self.optimizer_steps.get() + 1);
                        }
                        (&self.optimizer, n.div_ceil(256), 1)
                    }
                    Op::ConvGrad {
                        window,
                        groups,
                        weights,
                    } => {
                        window.params(&mut params);
                        params[3] = groups as u32;
                        params[7] = u32::from(cmd.a.half_len.is_some())
                            | (u32::from(cmd.b.half_len.is_some()) << 1);
                        let n = cmd.output.len();
                        if weights
                            && cmd.b.half_len.is_some()
                            && self.native_half
                            && groups == 1
                            && window.output[1] % 4 == 0
                            && std::env::var("REASONSCRIPT_GPU_FUSE_DW").as_deref() != Ok("1")
                        {
                            let blocks = n / 4;
                            (&self.conv_dw4, blocks.min(65535), blocks.div_ceil(65535))
                        } else if weights {
                            (&self.conv_dw, n.min(65535), n.div_ceil(65535))
                        } else {
                            // Each SIMD group works on a common spatial
                            // region across channels, without splitting sums.
                            let area = window.input[2] * window.input[3];
                            if self.native_half
                                && groups == 1
                                && window.input[1] % 8 == 0
                                && area % 4 == 0
                            {
                                params[6] = 1;
                            }
                            (&self.conv_dx, n.div_ceil(256), 1)
                        }
                    }
                    Op::PoolGrad {
                        window,
                        maximum,
                        include_pad,
                    } => {
                        window.params(&mut params);
                        params[6] = maximum as u32;
                        params[7] = include_pad as u32;
                        (&self.pool_dx, cmd.output.len().div_ceil(256), 1)
                    }
                    Op::ExpandGrad {
                        rank,
                        mask,
                        dims,
                        mean,
                    } => {
                        buffers.remove(1);
                        params[0] = cmd.output.len() as u32;
                        params[3] = mask;
                        params[5] = (if mean {
                            cmd.a.len() as f32 / cmd.output.len() as f32
                        } else {
                            1.0
                        })
                        .to_bits();
                        params[7] = rank as u32;
                        params[8..16].copy_from_slice(&dims);
                        (&self.expand_grad, cmd.output.len().div_ceil(256), 1)
                    }
                    Op::SoftmaxGrad { width, stride, log } => {
                        params[7] = log as u32;
                        let groups = cmd.a.len() / width;
                        params[..3].copy_from_slice(&[groups as u32, width as u32, stride as u32]);
                        (
                            &self.softmax_grad,
                            groups.min(65535),
                            groups.div_ceil(65535),
                        )
                    }
                    Op::Conv2d { window, groups } => {
                        window.params(&mut params);
                        params[3] = groups as u32;
                        params[5] = u32::from(cmd.bias.is_some());
                        buffers.push((5, cmd.bias.as_ref().unwrap_or(&cmd.b).buffer.as_ref()));
                        params[7] = u32::from(cmd.a.half_len.is_some())
                            | (u32::from(cmd.b.half_len.is_some()) << 1);
                        let mut pipeline = &self.conv2d;
                        if let Some(relu) = commands.get(slot + 1).filter(|r| r.activates(cmd)) {
                            pipeline = &self.conv2d_relu;
                            buffers.push((6, relu.output.buffer.as_ref()));
                            consumed = 2;
                            self.conv_fusions.set(self.conv_fusions.get() + 1);
                        }
                        let [batch, channels, h, w] = window.output;
                        let tiles = h.div_ceil(16) * w.div_ceil(16);
                        let planes = batch * channels / 4;
                        if self.native_half
                            && consumed == 1
                            && groups == 1
                            && channels % 4 == 0
                            && window.kernel == [3, 3]
                            && window.dilation == [1, 1]
                            && h.min(w) < 12
                        {
                            (&self.conv_four, (cmd.output.len() / 4).div_ceil(256), 1)
                        } else if groups == 1
                            && window.kernel == [3, 3]
                            && window.stride == [1, 1]
                            && window.dilation == [1, 1]
                            && channels % 4 == 0
                            && h.min(w) >= 8
                            && tiles.max(planes) <= 65535
                        {
                            self.tiled_convolutions
                                .set(self.tiled_convolutions.get() + 1);
                            (
                                if consumed == 2 {
                                    &self.tiled_conv_relu
                                } else {
                                    &self.tiled_conv
                                },
                                tiles,
                                planes,
                            )
                        } else {
                            (pipeline, cmd.output.len().div_ceil(256), 1)
                        }
                    }
                    Op::Pool2d {
                        window,
                        maximum,
                        include_pad,
                    } => {
                        buffers.remove(1);
                        window.params(&mut params);
                        let area = window.kernel[0] * window.kernel[1];
                        params[5] = (1.0f32 / area.next_power_of_two() as f32).to_bits();
                        params[6] = u32::from(maximum);
                        params[7] = u32::from(include_pad);
                        params[3] = cmd.a.half_len.is_some() as u32;
                        if cmd.output.half_len.is_some() {
                            (&self.pool_half, cmd.output.len().div_ceil(512), 1)
                        } else {
                            (&self.pool2d, cmd.output.len().div_ceil(256), 1)
                        }
                    }
                    Op::Transpose(dims) => {
                        buffers.remove(1);
                        params[0] = cmd.output.len() as u32;
                        params[8..12].copy_from_slice(&dims.map(|v| v as u32));
                        (&self.swap_axes, cmd.output.len().div_ceil(256), 1)
                    }
                    Op::MatmulGrad { m, k, n, .. } | Op::Matmul { m, k, n } => {
                        params[..3].copy_from_slice(&[m as u32, k as u32, n as u32]);
                        if let Op::MatmulGrad { transpose_left, .. } = cmd.op {
                            params[3] = if transpose_left { 1 } else { 2 };
                        }
                        let mut pipeline = &self.matmul;
                        if let [add, relu, ..] = &commands[slot + 1..] {
                            if let Some((bias, layout)) =
                                add.bias_after(cmd, m, n).filter(|_| relu.activates(add))
                            {
                                params[8..10].copy_from_slice(&layout.strides());
                                buffers.extend([
                                    (5, bias),
                                    (6, add.output.buffer.as_ref()),
                                    (7, relu.output.buffer.as_ref()),
                                ]);
                                pipeline = &self.matmul_bias_relu;
                                consumed = 3;
                                self.linear_fusions.set(self.linear_fusions.get() + 1);
                            }
                        }
                        if consumed == 1
                            && (!self.mixed || self.native_half)
                            && m % 4 == 0
                            && n % 4 == 0
                            && m >= 32
                            && n >= 32
                        {
                            if let Some(simd) =
                                self.simd.as_ref().filter(|_| self.matrix_simd(m, k, n))
                            {
                                self.simd_dispatches.set(self.simd_dispatches.get() + 1);
                                (simd, n / 32, m / 32)
                            } else {
                                (&self.matmul4, n.div_ceil(32), m.div_ceil(32))
                            }
                        } else {
                            (pipeline, n.div_ceil(16), m.div_ceil(16))
                        }
                    }
                    Op::Linear { m, k, n, bias } => {
                        params[..3].copy_from_slice(&[m as u32, k as u32, n as u32]);
                        params[8..10].copy_from_slice(&bias.strides());
                        buffers.push((
                            5,
                            cmd.bias
                                .as_ref()
                                .expect("validated linear bias")
                                .buffer
                                .as_ref(),
                        ));
                        let mut pipeline = &self.linear;
                        if let Some(relu) = commands.get(slot + 1).filter(|r| r.activates(cmd)) {
                            buffers.push((6, relu.output.buffer.as_ref()));
                            pipeline = &self.linear_relu;
                            consumed = 2;
                            self.linear_fusions.set(self.linear_fusions.get() + 1);
                        }
                        (pipeline, n.div_ceil(16), m.div_ceil(16))
                    }
                    Op::BiasAdd { m, n, bias } => {
                        params[0] = m as u32;
                        params[2] = n as u32;
                        params[8..10].copy_from_slice(&bias.strides());
                        (&self.bias_add, (m * n).div_ceil(256), 1)
                    }
                    Op::ScaleLoss | Op::Unscale => {
                        buffers.remove(1);
                        buffers.push((10, &self.scaling));
                        params[2] = cmd.output.len() as u32;
                        params[3] = u32::from(matches!(cmd.op, Op::Unscale));
                        (&self.apply_scale, cmd.output.len().div_ceil(256), 1)
                    }
                    Op::Relu if cmd.output.half_len.is_some() => {
                        buffers.remove(1);
                        params[0] = cmd.a.len() as u32;
                        (&self.relu_half, cmd.a.len().div_ceil(512), 1)
                    }
                    Op::Relu => {
                        buffers.remove(1);
                        params[2] = cmd.a.len() as u32;
                        (&self.relu, cmd.a.len().div_ceil(256), 1)
                    }
                    Op::Softmax { width, stride } => {
                        buffers.remove(1);
                        let groups = cmd.a.len() / width;
                        params[..3].copy_from_slice(&[groups as u32, width as u32, stride as u32]);
                        (&self.softmax, groups.min(65535), groups.div_ceil(65535))
                    }
                    Op::Reduce { .. } => {
                        self.encode_reduction(&mut encoder, cmd, &status, params, None);
                        slot += 1;
                        continue;
                    }
                    _ => {
                        let n = cmd.output.len();
                        params[2] = n as u32;
                        params[7] = u32::from(cmd.a.half_len.is_some())
                            | (u32::from(cmd.b.half_len.is_some()) << 1);
                        params[3] = match cmd.op {
                            Op::Multiply => 1,
                            Op::Subtract => 2,
                            Op::ReluGrad => 3,
                            Op::Log => 5,
                            Op::Negate => 6,
                            Op::LogGrad => 7,
                            Op::Sgd(rate) => {
                                params[5] = rate.to_bits();
                                self.optimizer_steps.set(self.optimizer_steps.get() + 1);
                                4
                            }
                            _ => 0,
                        };
                        let mut pipeline = &self.elementwise;
                        if let Some(next) = commands.get(slot + 1) {
                            if let Some((other, square)) = cmd.consumer(next) {
                                params[5] = u32::from(matches!(next.op, Op::Multiply));
                                params[6] = u32::from(square);
                                buffers.extend([(5, other), (6, next.output.buffer.as_ref())]);
                                pipeline = &self.fused;
                                consumed = 2;
                                self.fusions.set(self.fusions.get() + 1);
                            }
                        }
                        (pipeline, n.div_ceil(256), 1)
                    }
                };
                // Keep master tensors, accumulation and optimizer state in FP32.
                // In the convolution adjoint only the saved operand needs packing.
                if self.mixed
                    && (!self.native_half || self.simd.as_ref() == Some(pipeline))
                    && matches!(
                        cmd.op,
                        Op::Conv2d { .. }
                            | Op::ConvGrad { .. }
                            | Op::MatmulGrad { .. }
                            | Op::Matmul { .. }
                            | Op::Linear { .. }
                    )
                {
                    let mask = if self.native_half {
                        3
                    } else if matches!(cmd.op, Op::ConvGrad { .. }) {
                        2
                    } else {
                        cmd.pack_mask
                    };
                    for (i, (workspace, input)) in
                        scratch.iter_mut().zip([&cmd.a, &cmd.b]).enumerate()
                    {
                        if mask & (1 << i) != 0 {
                            buffers[i].1 =
                                self.pack_operand(&mut encoder, input, &status, slot, workspace);
                        }
                    }
                    params[7] = mask;
                }
                if self.simd.as_ref() == Some(pipeline) {
                    buffers.push((5, buffers[0].1));
                }
                self.encode(&mut encoder, pipeline, params, &buffers, (x, y));
                slot += consumed;
            }

            if scaled {
                let mut params = [0; 20];
                params[0] = commands.len() as u32;
                params[2] = commands.iter().position(Command::scale_node).unwrap() as u32;
                params[1] = commands
                    .iter()
                    .position(|c| matches!(c.op, Op::Sgd(_) | Op::Update(_)))
                    .unwrap_or(commands.len()) as u32;
                self.encode(
                    &mut encoder,
                    &self.decide_scale,
                    params,
                    &[(4, &status), (10, &self.scaling)],
                    (1, 1),
                );
            }
            self.finish_capture();
        }
        if scaled {
            self.scale_decisions.set(self.scale_decisions.get() + 1);
        }
        self.batches.set(self.batches.get() + 1);
        self.operations
            .set(self.operations.get() + commands.len() as u64);
        Ok((encoder, status))
    }

    fn encode_reduction(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        cmd: &Command,
        status: &wgpu::Buffer,
        mut params: [u32; 20],
        partial: Option<wgpu::Buffer>,
    ) {
        let Op::Reduce {
            mut width,
            mean,
            rank,
            mask,
            dims,
        } = cmd.op
        else {
            unreachable!()
        };
        let groups = cmd.output.len();
        let mut source = cmd.a.buffer.as_ref().clone();
        params[3] = mask;
        params[7] = rank as u32;
        params[8..16].copy_from_slice(&dims);
        // Scale by a power of two before summing so a finite mean does not
        // overflow when summing large inputs. Undo padding only on the last pass.
        let scale = if mean {
            width.next_power_of_two() as f32
        } else {
            1.
        };
        let final_factor = if mean { scale / width as f32 } else { 1. };
        params[5] = (1f32 / scale).to_bits();
        if let Some(first) = partial {
            source = first;
            width = width.div_ceil(256);
            params[5] = 1f32.to_bits();
            params[7] = 0;
        }
        loop {
            let tiles = width.div_ceil(256);
            let count = groups * tiles;
            let output = if tiles == 1 {
                cmd.output.buffer.as_ref().clone()
            } else {
                self.output(count)
            };
            params[..3].copy_from_slice(&[groups as u32, width as u32, tiles as u32]);
            params[6] = if tiles == 1 { final_factor } else { 1. }.to_bits();
            let (pipeline, grid) = if width <= 32 {
                (&self.reduce_short, (groups.div_ceil(256), 1))
            } else {
                (&self.reduce_tile, (count.min(65535), count.div_ceil(65535)))
            };
            self.encode(
                encoder,
                pipeline,
                params,
                &[(0, &source), (2, &output), (4, status)],
                grid,
            );
            if tiles == 1 {
                break;
            }
            source = output;
            width = tiles;
            params[5] = 1f32.to_bits();
            params[7] = 0;
        }
        self.reductions.set(self.reductions.get() + 1);
    }

    fn encode(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::ComputePipeline,
        params: [u32; 20],
        buffers: &[(u32, &wgpu::Buffer)],
        grid: (usize, usize),
    ) {
        let uniform = self.uniform(&params);
        self.record_pass(pipeline, params, buffers, grid, &uniform);
        if !self.building.get() {
            self.dispatch_pass(encoder, pipeline, params, buffers, grid, &uniform);
        }
    }

    fn uniform(&self, params: &[u32; 20]) -> wgpu::Buffer {
        self.device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(params),
                usage: Usage::UNIFORM | Usage::COPY_DST,
            })
    }

    fn dispatch_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::ComputePipeline,
        params: [u32; 20],
        buffers: &[(u32, &wgpu::Buffer)],
        grid: (usize, usize),
        uniform: &wgpu::Buffer,
    ) {
        if !self.admit_dispatch() {
            return;
        }
        let group = self.bind_group(pipeline, buffers, uniform);
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: None,
            timestamp_writes: self
                .timer
                .as_ref()
                .and_then(|t| t.writes(pipeline, &params)),
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(grid.0 as u32, grid.1 as u32, 1);
        self.dispatches.set(self.dispatches.get() + 1);
    }

    fn bind_group(
        &self,
        pipeline: &wgpu::ComputePipeline,
        buffers: &[(u32, &wgpu::Buffer)],
        uniform: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        let entries: Vec<_> = buffers
            .iter()
            .copied()
            .chain([(3, uniform)])
            .map(|(binding, buffer)| wgpu::BindGroupEntry {
                binding,
                resource: buffer.as_entire_binding(),
            })
            .collect();
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries,
        })
    }
}

fn check_flags(flags: &[u32]) -> Result<(), DispatchError> {
    if let Some((slot, &index)) = flags.iter().enumerate().find(|(_, v)| **v != u32::MAX) {
        return Err(DispatchError::NonFinite { slot, index });
    }
    Ok(())
}

pub struct Flight {
    scaled: bool,
    mapping: Rc<Mapping>,
    range: std::ops::Range<usize>,
}

struct Mapping {
    ready: Cell<bool>,
    buffer: wgpu::Buffer,
    rx: std::sync::mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    device: wgpu::Device,
}

impl Flight {
    pub fn finish(self, gpu: &Gpu) -> Result<(), DispatchError> {
        let mapping = &self.mapping;
        if mapping.device != gpu.device {
            return Err("incompatible GPU queue".to_owned().into());
        }
        if !mapping.ready.get() {
            let result = match mapping.rx.try_recv() {
                Ok(v) => v,
                Err(_) => {
                    gpu.waits.set(gpu.waits.get() + 1);
                    mapping
                        .device
                        .poll(wgpu::PollType::wait_indefinitely())
                        .map_err(|e| e.to_string())?;
                    mapping.rx.recv().map_err(|e| e.to_string())?
                }
            };
            result.map_err(|e| e.to_string())?;
            mapping.ready.set(true);
        }
        let view = mapping.buffer.slice(..).get_mapped_range();
        gpu.status(&bytemuck::cast_slice(&view)[self.range], self.scaled)
    }
}

/// One command buffer, with independent status and scale decisions per step.
pub struct StepGroup {
    gpu: Rc<Gpu>,
    encoder: Option<wgpu::CommandEncoder>,
    statuses: Vec<(wgpu::Buffer, bool)>,
}
impl StepGroup {
    pub fn new(gpu: &Rc<Gpu>) -> Self {
        assert!(!gpu.group_open.replace(true));
        Self {
            gpu: gpu.clone(),
            encoder: Some(gpu.device.create_command_encoder(&Default::default())),
            statuses: Vec::new(),
        }
    }
    pub fn push(&mut self, commands: &[Command]) -> Result<(), DispatchError> {
        let (encoder, status) = self
            .gpu
            .append_batch(self.encoder.take().unwrap(), commands)?;
        self.gpu.check_submission()?;
        self.statuses
            .push((status, commands.iter().any(Command::scale_node)));
        self.encoder = Some(encoder);
        Ok(())
    }
    pub fn launch(mut self) -> Vec<Flight> {
        let mut encoder = self.encoder.take().unwrap();
        let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("multi-step status"),
            size: self.statuses.iter().map(|(s, _)| s.size()).sum(),
            usage: Usage::MAP_READ | Usage::COPY_DST,
            mapped_at_creation: false,
        });
        let mut offset = 0;
        for (s, _) in &self.statuses {
            encoder.copy_buffer_to_buffer(s, 0, &buffer, offset, s.size());
            offset += s.size();
        }
        self.gpu.queue.submit([encoder.finish()]);
        self.gpu
            .async_submissions
            .set(self.gpu.async_submissions.get() + 1);
        let mapping = self.gpu.map_status(buffer);
        let mut start = 0;
        self.statuses
            .drain(..)
            .map(|(b, scaled)| {
                let end = start + b.size() as usize / 4;
                let range = start..end;
                start = end;
                Flight {
                    scaled,
                    range,
                    mapping: mapping.clone(),
                }
            })
            .collect()
    }
}
impl Drop for StepGroup {
    fn drop(&mut self) {
        self.gpu.group_open.set(false);
    }
}
