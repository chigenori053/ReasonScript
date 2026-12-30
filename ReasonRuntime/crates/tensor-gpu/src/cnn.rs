// GPU training graph kernels.
// Fixed-shape full-batch convolutional regression. Encode all steps in
// queue order, with private weights and moments and one final status read.
use super::*;

impl Gpu {
    pub fn train_conv_adamw(
        self: &Rc<Self>,
        inputs: [&DeviceTensor; 3],
        window: Window,
        steps: usize,
        hyper: [f64; 5],
    ) -> Result<DeviceTensor, String> {
        let [x, y, initial] = inputs;
        let [lr, beta1, beta2, eps, decay] = hyper;
        let n = initial.len();
        if inputs.iter().any(|v| !Rc::ptr_eq(self, &v.gpu))
            || window.validate(x.len())? != y.len()
            || steps == 0
            || steps > 256
            || self.resident_bytes() + n as u64 * 16 + y.len() as u64 * 8 > RESIDENT_LIMIT
        {
            return Err("invalid convolution training graph or memory budget".into());
        }
        let weights = self.track(self.storage(n as u64 * 4, None)?);
        let (z, forward) = self.prepare(Op::Conv2d { window, groups: 1 }, x, &weights)?;
        let dy = self.track(self.storage(y.len() as u64 * 4, None)?);
        let (dw, reverse) = self.prepare(
            Op::ConvGrad {
                window,
                groups: 1,
                weights: true,
            },
            &dy,
            x,
        )?;
        let m = self.track(self.storage(n as u64 * 4, None)?);
        let v = self.track(self.storage(n as u64 * 4, None)?);
        let mut initializing = true;
        let mut first = 1;
        loop {
            let mut flags = [u32::MAX; 8];
            flags[7] = 0;
            let status = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("CNN graph status"),
                    contents: bytemuck::cast_slice(&flags),
                    usage: Usage::STORAGE | Usage::COPY_SRC,
                });
            let mut encoder = self.device.create_command_encoder(&Default::default());
            if initializing {
                encoder.clear_buffer(&m.buffer, 0, None);
                encoder.clear_buffer(&v.buffer, 0, None);
                if initial.half_len.is_some() {
                    let mut p = [0; 20];
                    p[0] = n as u32;
                    self.encode(
                        &mut encoder,
                        &self.widen_half,
                        p,
                        &[(0, &initial.buffer), (2, &weights.buffer)],
                        (n.div_ceil(256), 1),
                    );
                } else {
                    encoder.copy_buffer_to_buffer(
                        &initial.buffer,
                        0,
                        &weights.buffer,
                        0,
                        n as u64 * 4,
                    );
                }
                initializing = false;
            }
            self.cache_operands(std::slice::from_ref(&forward), &mut encoder, &status);
            let mut scratch = [None, None];
            let mut delta = [0; 20];
            delta[0] = y.len() as u32;
            delta[3] = self.native_half as u32;
            delta[4] = 1;
            delta[7] = y.half_len.is_some() as u32;
            for step in first..=steps {
                if !self.convolution(&mut encoder, &forward, &status, 0, &mut scratch) {
                    let mut p = [0; 20];
                    window.params(&mut p);
                    p[3] = 1;
                    p[7] = x.half_len.is_some() as u32;
                    self.encode(
                        &mut encoder,
                        &self.conv2d,
                        p,
                        &[
                            (0, &x.buffer),
                            (1, &weights.buffer),
                            (2, &z.buffer),
                            (4, &status),
                            (5, &weights.buffer),
                        ],
                        (z.len().div_ceil(256), 1),
                    );
                }
                self.encode(
                    &mut encoder,
                    &self.cnn_delta,
                    delta,
                    &[
                        (0, &z.buffer),
                        (1, &y.buffer),
                        (2, &dy.buffer),
                        (10, &self.scaling),
                        (4, &status),
                    ],
                    (y.len().div_ceil(256), 1),
                );
                if !self.convolution(&mut encoder, &reverse, &status, 2, &mut scratch) {
                    let mut p = [0; 20];
                    window.params(&mut p);
                    p[3] = 1;
                    p[4] = 2;
                    p[7] = (x.half_len.is_some() as u32) << 1;
                    self.encode(
                        &mut encoder,
                        &self.conv_dw,
                        p,
                        &[
                            (0, &dy.buffer),
                            (1, &x.buffer),
                            (2, &dw.buffer),
                            (4, &status),
                        ],
                        (n.min(65535), n.div_ceil(65535)),
                    );
                }
                let mut p = [0; 20];
                p[0] = n as u32;
                p[1] = self.native_half as u32;
                p[4] = 3;
                Update::Adam {
                    lr: lr as f32,
                    beta1,
                    beta2,
                    correction1: (1. - beta1.powi(step as i32)) as f32,
                    correction2: (1. - beta2.powi(step as i32)) as f32,
                    epsilon: eps as f32,
                    decay: decay as f32,
                }
                .params(&mut p);
                self.encode(
                    &mut encoder,
                    &self.cnn_adamw,
                    p,
                    &[
                        (0, &dw.buffer),
                        (2, &weights.buffer),
                        (4, &status),
                        (6, &m.buffer),
                        (7, &v.buffer),
                        (10, &self.scaling),
                    ],
                    (n.div_ceil(256), 1),
                );
                if self.native_half {
                    let mut control = [0; 20];
                    control[0] = step as u32;
                    self.encode(
                        &mut encoder,
                        &self.cnn_decide,
                        control,
                        &[(4, &status), (10, &self.scaling)],
                        (1, 1),
                    );
                }
            }
            let flags = self.read_status(encoder, &status)?;
            self.batches.set(self.batches.get() + 1);
            self.cnn_submissions.set(self.cnn_submissions.get() + 1);
            if flags[0] != u32::MAX || flags[3] != u32::MAX {
                return Err("non-finite convolution training result".into());
            }
            if self.native_half {
                self.loss_scale.set(f32::from_bits(flags[4]));
                self.stable.set(flags[5]);
                self.scale_growths
                    .set(self.scale_growths.get() + flags[7] as u64);
                let failed = flags[6] as usize;
                self.scale_decisions
                    .set(self.scale_decisions.get() + (failed.min(steps) - first + 1) as u64);
                if failed <= steps {
                    first = failed;
                    self.scale_retries.set(self.scale_retries.get() + 1);
                    continue;
                }
            }
            if flags[1] != u32::MAX || flags[2] != u32::MAX {
                return Err("non-finite convolution gradient".into());
            }
            break;
        }
        self.operations
            .set(self.operations.get() + 4 * steps as u64);
        for counter in [
            &self.optimizer_steps,
            &self.backward_passes,
            &self.cnn_steps,
        ] {
            counter.set(counter.get() + steps as u64);
        }
        Ok(weights)
    }
}
