//! Training dispatches share the standard status vector and buffer lifetimes.
use super::*;

impl Gpu {
    pub fn prepare_update(
        self: &Rc<Self>,
        op: Op,
        values: &[&DeviceTensor],
    ) -> Result<(DeviceTensor, Command), String> {
        let count = match op {
            Op::Update(Update::Adam { .. }) => 4,
            Op::Update(Update::Momentum { .. }) => 3,
            Op::Update(_) | Op::Sgd(_) => 2,
            _ => return Err("expected optimizer operation".into()),
        };
        if values.len() != count
            || values
                .iter()
                .any(|v| !Rc::ptr_eq(self, &v.gpu) || v.len() != values[0].len())
        {
            return Err("incompatible optimizer tensors".into());
        }
        self.prepare_inner(
            op,
            values[0],
            values[1],
            values.get(2).copied(),
            values.get(3).copied(),
            &[],
        )
    }

    pub(super) fn pack_operand<'a>(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        input: &'a DeviceTensor,
        status: &wgpu::Buffer,
        slot: usize,
        workspace: &'a mut Option<wgpu::Buffer>,
    ) -> &'a wgpu::Buffer {
        if input.half_len.is_some() {
            return &input.buffer;
        }
        if let Some(cache) = input.cached() {
            return cache;
        }
        let count = input.len().div_ceil(2);
        if workspace
            .as_ref()
            .is_none_or(|b| b.size() < count as u64 * 4)
        {
            *workspace = Some(self.output(count));
        }
        let packed = workspace.as_ref().unwrap();
        let mut params = [0; 20];
        params[0] = input.len() as u32;
        params[4] = slot as u32;
        self.encode(
            encoder,
            &self.pack_half,
            params,
            &[(0, &input.buffer), (2, packed), (4, status)],
            (count.div_ceil(256), 1),
        );
        self.packed.set(self.packed.get() + 1);
        packed
    }

    pub(super) fn loss(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        commands: &[Command],
        status: &wgpu::Buffer,
        mut params: [u32; 20],
    ) -> Option<usize> {
        if commands.iter().take(4).any(Command::has_half) {
            return None;
        }
        let [first, second, third, ..] = commands else {
            return None;
        };
        let n = first.output.len();
        if matches!(first.op, Op::Subtract)
            && matches!(second.op, Op::Multiply)
            && second.a.buffer == first.output.buffer
            && second.b.buffer == first.output.buffer
            && matches!(third.op,Op::Reduce{mean:true,width,..} if width==n)
            && third.a.buffer == second.output.buffer
        {
            let tiles = n.div_ceil(256);
            let scale = n.next_power_of_two() as f32;
            params[0] = n as u32;
            params[5] = (1.0 / scale).to_bits();
            params[6] = (if tiles == 1 { scale / n as f32 } else { 1.0 }).to_bits();
            let tmp;
            let dest = if tiles == 1 {
                third.output.buffer.as_ref()
            } else {
                tmp = self.output(tiles);
                &tmp
            };
            self.encode(
                encoder,
                &self.mse,
                params,
                &[
                    (0, &first.a.buffer),
                    (1, &first.b.buffer),
                    (2, &first.output.buffer),
                    (4, status),
                    (6, &second.output.buffer),
                    (7, dest),
                ],
                (tiles, 1),
            );
            if tiles > 1 {
                params[4] += 2;
                self.encode_reduction(encoder, third, status, params, Some(dest.clone()));
            } else {
                self.reductions.set(self.reductions.get() + 1);
            }
            self.mse_fusions.set(self.mse_fusions.get() + 1);
            return Some(3);
        }
        let Op::Softmax { width, stride: 1 } = first.op else {
            return None;
        };
        let sum = commands.get(3)?;
        if !matches!(second.op, Op::Log)
            || second.a.buffer != first.output.buffer
            || !matches!(third.op, Op::Multiply)
            || !matches!(sum.op,Op::Reduce{width:w,rank:0,mean:false,..} if w==width)
            || sum.a.buffer != third.output.buffer
        {
            return None;
        }
        let labels = if third.a.buffer == second.output.buffer {
            &third.b
        } else if third.b.buffer == second.output.buffer {
            &third.a
        } else {
            return None;
        };
        if labels.buffer == second.output.buffer
            || labels.buffer == first.output.buffer
            || labels.len() != n
        {
            return None;
        }
        let rows = n / width;
        params[0] = rows as u32;
        params[1] = width as u32;
        self.encode(
            encoder,
            &self.cross_entropy,
            params,
            &[
                (0, &first.a.buffer),
                (1, &labels.buffer),
                (2, &first.output.buffer),
                (4, status),
                (6, &second.output.buffer),
                (7, &third.output.buffer),
                (9, &sum.output.buffer),
            ],
            (rows.min(65535), rows.div_ceil(65535)),
        );
        self.cross_entropy_fusions
            .set(self.cross_entropy_fusions.get() + 1);
        self.reductions.set(self.reductions.get() + 1);
        Some(4)
    }
}

impl Update {
    pub(super) fn params(self, p: &mut [u32; 20]) {
        let mut values = [0.0; 7];
        p[3] = match self {
            Self::Velocity(beta) => {
                values[1] = beta;
                0
            }
            Self::Moment1(beta) => {
                values[1] = beta as f32;
                p[16] = ((1. - beta) as f32).to_bits();
                1
            }
            Self::Moment2(beta) => {
                values[1] = beta as f32;
                p[16] = ((1. - beta) as f32).to_bits();
                2
            }
            Self::Momentum { lr, beta } => {
                values[0] = lr;
                values[1] = beta;
                3
            }
            Self::Adam {
                lr,
                beta1,
                beta2,
                correction1,
                correction2,
                epsilon,
                decay,
            } => {
                // Form complements before narrowing. 1 - f32(0.999) loses precision.
                p[16] = ((1. - beta1) as f32).to_bits();
                p[17] = ((1. - beta2) as f32).to_bits();
                values = [
                    lr,
                    beta1 as f32,
                    beta2 as f32,
                    epsilon,
                    correction1,
                    correction2,
                    decay,
                ];
                4
            }
        };
        p[8..15].copy_from_slice(&values.map(f32::to_bits));
    }
}

impl Gpu {
    pub fn train_mse_sgd(
        self: &Rc<Self>,
        inputs: [&DeviceTensor; 3],
        shape: [usize; 3],
        steps: usize,
        lr: f32,
    ) -> Result<DeviceTensor, String> {
        let [m, k, n] = shape;
        let [x, y, w] = inputs;
        if shape.contains(&0)
            || k > 256
            || n > 65535
            || m > 65535
            || steps == 0
            || steps > 65535
            || !lr.is_finite()
            || inputs.iter().any(|v| !Rc::ptr_eq(self, &v.gpu))
            || [x.len(), y.len(), w.len()] != [m * k, m * n, k * n]
            || self.resident_bytes() + 4 * (k * n) as u64 > RESIDENT_LIMIT
        {
            return Err("invalid GPU training dimensions or budget".into());
        }
        let out = self.track(self.storage((k * n * 4) as u64, None)?);
        let status = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::bytes_of(&u32::MAX),
                usage: Usage::STORAGE | Usage::COPY_SRC,
            });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut p = [0; 20];
        p[..6].copy_from_slice(&[m as u32, k as u32, n as u32, steps as u32, 0, lr.to_bits()]);
        let mut wide = vec![];
        for v in inputs {
            if let Some(len) = v.half_len {
                let dest = self.output(len);
                let mut params = [0; 20];
                params[0] = len as u32;
                self.encode(
                    &mut encoder,
                    &self.widen_half,
                    params,
                    &[(0, &v.buffer), (2, &dest)],
                    (len.div_ceil(256), 1),
                );
                wide.push(dest);
            } else {
                wide.push(v.buffer.as_ref().clone());
            }
        }
        self.encode(
            &mut encoder,
            &self.train_loop,
            p,
            &[
                (0, &wide[0]),
                (1, &wide[1]),
                (2, &out.buffer),
                (4, &status),
                (5, &wide[2]),
            ],
            (n, 1),
        );
        if self.read_status(encoder, &status)?[0] != u32::MAX {
            return Err("non-finite training result".into());
        }
        self.batches.set(self.batches.get() + 1);
        self.operations.set(self.operations.get() + 1);
        for v in [
            &self.optimizer_steps,
            &self.backward_passes,
            &self.loop_steps,
        ] {
            v.set(v.get() + steps as u64);
        }
        Ok(out)
    }

    // Sample live memory over the interval between calls for the same
    // workload. Limit growth to one doubling and retain the static cap.
    pub fn adjust_rows(&self, key: [u64; 4], cap: u64, budget: u64) -> u64 {
        let now = self.resident_bytes();
        let high = self.interval_peak.replace(now);
        let used = high.saturating_sub(self.interval_start.replace(now))
            + self.graph_bytes()
            + self.cache_bytes.get();
        let mut rows = cap;
        if self.row_key.replace(key) == key && self.rows.get() != 0 {
            let last = self.rows.get();
            if used > budget {
                rows = rows.min((last * budget / used).max(1));
            } else if used > budget * 3 / 4 {
                rows = rows.min(last);
            } else {
                rows = rows.min(last * 2);
            }
        }
        if rows < key[0] && rows >= 32 {
            rows = rows / 32 * 32;
        }
        if self.rows.get() != 0 && self.rows.get() != rows {
            self.adjustments.set(self.adjustments.get() + 1);
        }
        self.rows.set(rows);
        rows
    }
}
