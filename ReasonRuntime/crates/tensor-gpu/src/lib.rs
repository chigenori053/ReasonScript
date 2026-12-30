//! Resident f32 kernels. The VM retains ownership of host tensors and the gradient tape.
mod batch;
mod budget;
pub use budget::{Budget, Exhausted};
mod pipeline;
mod pool;
mod resident;
mod stream;
use pipeline::Kernel;
mod simd;
mod spatial;
mod timing;
mod tuning;
pub use batch::{Command, Flight, Recovery, StepGroup};
pub use pool::RESIDENT_LIMIT;
pub use spatial::Window;
use std::{cell::Cell, rc::Rc};
use wgpu::{util::DeviceExt, BufferUsages as Usage};

pub struct Gpu {
    budget: Option<Rc<Budget>>,
    pending_files: std::cell::RefCell<Vec<stream::Pending>>,
    pub prefetch_hits: Cell<u64>,
    pub prefetch_started: Cell<u64>,
    graphs: std::cell::RefCell<batch::graph::Cache>,
    reuse: bool,
    pub graph_captures: Cell<u64>,
    pub graph_replays: Cell<u64>,
    pub reverse_reuses: Cell<u64>,
    pub recovery_released: Cell<u64>,
    pub planned_bytes: Cell<u64>,
    pub merged_passes: Cell<u64>,
    timer: Option<timing::Timer>,
    pub mixed: bool,
    pub native_half: bool,
    pub half_storage: bool,
    pub half_bytes: Cell<u64>,
    pub waits: Cell<u64>,
    pub async_submissions: Cell<u64>,
    pub loader_batches: Cell<u64>,
    pub loss_scale: Cell<f32>,
    pub stable: Cell<u32>,
    pub scale_retries: Cell<u64>,
    pub scale_growths: Cell<u64>,
    scaling: wgpu::Buffer,
    apply_scale: Kernel,
    decide_scale: Kernel,
    retry: Cell<bool>,
    pub scale_decisions: Cell<u64>,
    pub packed: Cell<u64>,
    pub mse_fusions: Cell<u64>,
    pub cross_entropy_fusions: Cell<u64>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pool: std::cell::RefCell<pool::Pool>,
    tiled_convolutions: Cell<u64>,
    backward_passes: Cell<u64>,
    optimizer_steps: Cell<u64>,
    conv_fusions: Cell<u64>,
    linear_fusions: Cell<u64>,
    fusions: Cell<u64>,
    operations: Cell<u64>,
    batches: Cell<u64>,
    reductions: Cell<u64>,
    dispatches: Cell<u64>,
    uploads: Cell<u64>,
    readbacks: Cell<u64>,
    resident: Cell<u64>,
    peak: Cell<u64>,
    train_loop: Kernel,
    cnn_delta: Kernel,
    cnn_decide: Kernel,
    cnn_adamw: Kernel,
    pub loop_steps: Cell<u64>,
    pub rows: Cell<u64>,
    pub adjustments: Cell<u64>,
    interval_peak: Cell<u64>,
    interval_start: Cell<u64>,
    row_key: Cell<[u64; 4]>,
    pub adapter: String,
    gather_rows: Kernel,
    elementwise: Kernel,
    fused: Kernel,
    reduce_tile: Kernel,
    reduce_short: Kernel,
    relu: Kernel,
    relu_half: Kernel,
    widen_half: Kernel,
    activation_half: bool,
    pub activation_saved: Cell<u64>,
    bias_add: Kernel,
    linear: Kernel,
    linear_relu: Kernel,
    matmul_bias_relu: Kernel,
    softmax: Kernel,
    tiled_conv: Kernel,
    tiled_conv_relu: Kernel,
    conv_dx: Kernel,
    sample_data: Kernel,
    conv_dw: Kernel,
    conv_dw4: Kernel,
    fused_dw: Kernel,
    building: Cell<bool>,
    graph_held: Cell<u64>,
    cache_budget: u64,
    pub bind_groups_reused: Cell<u64>,
    pub bind_groups_created: Cell<u64>,
    pub compiled_copy_bytes: Cell<u64>,
    pub dataset_view_bytes: Cell<u64>,
    pub dataset_view_hits: Cell<u64>,
    pub dataset_reuse_bytes: Cell<u64>,
    pub state_reuse_bytes: Cell<u64>,
    pub schedule_rebases: Cell<u64>,
    pub cross_entropy_backward_fusions: Cell<u64>,
    pub compiled_encode_ns: Cell<u64>,
    pub memory_evictions: Cell<u64>,
    pub compiled_cache_hits: Cell<u64>,
    pub compiled_prepare_ns: Cell<u64>,
    pub compiled_steps: Cell<u64>,
    pub fused_updates: Cell<u64>,
    pub compiled_runs: Cell<u64>,
    pub compiled_fallbacks: Cell<u64>,
    pub wait_ns: Cell<u64>,
    pool_dx: Kernel,
    expand_grad: Kernel,
    softmax_grad: Kernel,
    optimizer: Kernel,
    pack_half: Kernel,
    mse: Kernel,
    cross_entropy: Kernel,
    cross_entropy_grad: Kernel,
    conv_four: Kernel,
    gather_window: Kernel,
    gather_pair: Kernel,
    batch_norm: Kernel,
    conv2d: Kernel,
    conv2d_relu: Kernel,
    pool2d: Kernel,
    pool_half: Kernel,
    swap_axes: Kernel,
    pub simd_dispatches: Cell<u64>,
    simd: Option<wgpu::ComputePipeline>,
    force_simd: bool,
    conv_tiles: [[std::cell::OnceCell<Option<wgpu::ComputePipeline>>; 2]; 6],
    pub tune_hits: Cell<u64>,
    pub specialized: Cell<u64>,
    pub half_grad: Cell<u64>,
    group_open: Cell<bool>,
    pub init_us: Cell<u64>,
    pub cnn_steps: Cell<u64>,
    pub cnn_submissions: Cell<u64>,
    tuning_id: u64,
    choices: std::cell::RefCell<Vec<([u32; 20], usize)>>,
    pub simd_grad: Cell<u64>,
    pub tunes: Cell<u64>,
    pub small_tiles: Cell<u64>,
    pub simd_conv: Cell<u64>,
    pub cache_bytes: Cell<u64>,
    pub cache_hits: Cell<u64>,
    matmul4: Kernel,
    matmul: Kernel,
}

/// A matrix bias may repeat along either dimension without expanding it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bias {
    rows: usize,
    cols: usize,
}

impl Bias {
    pub fn new(shape: &[usize], m: usize, n: usize) -> Option<Self> {
        let (rows, cols) = match shape {
            [] => (1, 1),
            &[cols] => (1, cols),
            &[rows, cols] => (rows, cols),
            _ => return None,
        };
        ((rows == 1 || rows == m) && (cols == 1 || cols == n)).then_some(Self { rows, cols })
    }

    fn strides(self) -> [u32; 2] {
        [
            if self.rows == 1 { 0 } else { self.cols as u32 },
            u32::from(self.cols != 1),
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Update {
    Velocity(f32),
    Moment1(f64),
    Moment2(f64),
    Momentum {
        lr: f32,
        beta: f32,
    },
    Adam {
        lr: f32,
        beta1: f64,
        beta2: f64,
        correction1: f32,
        correction2: f32,
        epsilon: f32,
        decay: f32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    BatchNorm {
        channels: usize,
        spatial: usize,
        epsilon: f32,
        gradient: u32,
    },
    SampleData {
        count: usize,
        seed: u32,
        stream: u32,
        mode: u32,
        width: usize,
        image: usize,
        flip: f32,
        noise: f32,
        transform: [u32; 4],
    },
    ScaleLoss,
    Unscale,
    BatchRows {
        rows: usize,
        width: usize,
        start: usize,
        len: usize,
    },
    GatherRows {
        rows: usize,
        width: usize,
    },
    Update(Update),
    Log,
    LogGrad,
    Negate,
    Subtract,
    Sgd(f32),
    ReluGrad,
    SoftmaxGrad {
        log: bool,
        width: usize,
        stride: usize,
    },
    ExpandGrad {
        rank: usize,
        mask: u32,
        dims: [u32; 8],
        mean: bool,
    },
    ConvGrad {
        window: Window,
        groups: usize,
        weights: bool,
    },
    PoolGrad {
        window: Window,
        maximum: bool,
        include_pad: bool,
    },
    Conv2d {
        window: Window,
        groups: usize,
    },
    Pool2d {
        window: Window,
        maximum: bool,
        include_pad: bool,
    },
    Transpose([usize; 4]),
    Relu,
    Softmax {
        width: usize,
        stride: usize,
    },
    BiasAdd {
        m: usize,
        n: usize,
        bias: Bias,
    },
    Linear {
        m: usize,
        k: usize,
        n: usize,
        bias: Bias,
    },
    Reduce {
        width: usize,
        mean: bool,
        rank: usize,
        mask: u32,
        dims: [u32; 8],
    },
    Add,
    Multiply,
    MatmulGrad {
        m: usize,
        k: usize,
        n: usize,
        transpose_left: bool,
    },
    Matmul {
        m: usize,
        k: usize,
        n: usize,
    },
}

#[derive(Clone)]
pub struct DeviceTensor {
    gpu: Rc<Gpu>,
    buffer: Rc<wgpu::Buffer>,
    half_len: Option<usize>,
    order_size: Option<usize>,
    scratch: bool,
    dataset_key: Option<([u8; 32], usize, bool)>,
    graph_view: bool,
    conversion: Option<Rc<std::cell::OnceCell<wgpu::Buffer>>>,
}

impl DeviceTensor {
    /// The index range survives slicing even when the result is a subset.
    pub fn indices_in_range(&self, n: usize) -> bool {
        self.order_size == Some(n)
    }
    pub fn is_permutation(&self, n: usize) -> bool {
        self.len() == n && self.order_size == Some(n)
    }
    pub fn len(&self) -> usize {
        self.half_len.unwrap_or((self.buffer.size() / 4) as usize)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn download(&self) -> Result<Vec<f64>, String> {
        let encoder = self.gpu.device.create_command_encoder(&Default::default());
        let data = self.gpu.read(encoder, &self.buffer)?;
        self.gpu.readbacks.set(self.gpu.readbacks.get() + 1);
        Ok(self.decode(&data))
    }

    // Stage several immutable tensors into disjoint ranges, then map once.
    pub fn download_many(values: &[&Self]) -> Result<Vec<Vec<f64>>, String> {
        let Some(first) = values.first() else {
            return Ok(Vec::new());
        };
        let gpu = &first.gpu;
        let bytes = values
            .iter()
            .try_fold(0u64, |n, v| n.checked_add(v.buffer.size()));
        if !bytes.is_some_and(|n| n <= gpu.device.limits().max_buffer_size.min(64 << 20))
            || values.iter().any(|v| !Rc::ptr_eq(&v.gpu, gpu))
        {
            return values.iter().map(|v| v.download()).collect();
        }
        let encoder = gpu.device.create_command_encoder(&Default::default());
        let sources = values.iter().map(|v| v.buffer.as_ref()).collect::<Vec<_>>();
        let data = gpu.read_ranges(encoder, &sources)?;
        gpu.readbacks.set(gpu.readbacks.get() + 1);
        let mut offset = 0;
        Ok(values
            .iter()
            .map(|v| {
                let begin = offset;
                offset += v.buffer.size() as usize / 4;
                v.decode(&data[begin..offset])
            })
            .collect())
    }

    fn decode(&self, data: &[u32]) -> Vec<f64> {
        if let Some(len) = self.half_len {
            return data
                .iter()
                .copied()
                .flat_map(|v| [v as u16, (v >> 16) as u16])
                .take(len)
                .map(|v| half::f16::from_bits(v).to_f64())
                .collect();
        }
        data.iter().map(|&v| f32::from_bits(v) as f64).collect()
    }
}

impl Drop for DeviceTensor {
    fn drop(&mut self) {
        // Queued commands can outlive the last VM handle.
        if self.scratch || Rc::strong_count(&self.buffer) > 1 {
            return;
        }
        self.gpu
            .resident
            .set(self.gpu.resident.get() - self.buffer.size());
        if self.half_len.is_some() {
            self.gpu
                .half_bytes
                .set(self.gpu.half_bytes.get() - self.buffer.size());
        }
        if let Some(cached) = self.cached() {
            self.gpu
                .cache_bytes
                .set(self.gpu.cache_bytes.get() - cached.size());
        }
        if !self.graph_view {
            self.gpu.recycle(&self.buffer);
        }
    }
}

#[derive(Debug)]
pub enum DispatchError {
    NonFinite { slot: usize, index: u32 },
    Device(String),
}

impl From<String> for DispatchError {
    fn from(message: String) -> Self {
        Self::Device(message)
    }
}

impl Gpu {
    pub fn new() -> Result<Rc<Self>, String> {
        let enabled = |key| std::env::var(key).as_deref() == Ok("1");
        Self::configured(
            enabled("REASONSCRIPT_GPU_MIXED"),
            enabled("REASONSCRIPT_GPU_TIMING"),
        )
    }

    fn configured(mixed: bool, timing: bool) -> Result<Rc<Self>, String> {
        let started = std::time::Instant::now();
        let adapter = pollster::block_on(wgpu::Instance::default().request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            },
        ))
        .map_err(|e| e.to_string())?;
        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu {
            return Err("software adapter is not a hardware GPU".into());
        }
        let timing = timing && adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY);
        let native_half = mixed && adapter.features().contains(wgpu::Features::SHADER_F16);
        let simd = cfg!(all(target_os = "macos", target_arch = "aarch64"))
            && info.backend == wgpu::Backend::Metal
            && info.name.starts_with("Apple M")
            && (!mixed || native_half)
            && match std::env::var("REASONSCRIPT_GPU_SIMD").as_deref() {
                Ok("0") => false,
                Ok("1") => true,
                _ => native_half,
            }
            && adapter
                .features()
                .contains(wgpu::Features::EXPERIMENTAL_PASSTHROUGH_SHADERS);
        let descriptor = wgpu::DeviceDescriptor {
            // SAFETY: only the built-in, dimension-checked MSL kernel uses passthrough.
            experimental_features: if simd {
                unsafe { wgpu::ExperimentalFeatures::enabled() }
            } else {
                Default::default()
            },
            required_limits: wgpu::Limits {
                max_storage_buffers_per_shader_stage: adapter
                    .limits()
                    .max_storage_buffers_per_shader_stage
                    .min(10),
                ..Default::default()
            },
            required_features: (if simd {
                wgpu::Features::EXPERIMENTAL_PASSTHROUGH_SHADERS
            } else {
                wgpu::Features::empty()
            }) | (if timing
                || (adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY)
                    && std::env::var("REASONSCRIPT_GPU_AUTOTUNE").as_deref() == Ok("1"))
            {
                wgpu::Features::TIMESTAMP_QUERY
            } else {
                wgpu::Features::empty()
            }) | if native_half {
                wgpu::Features::SHADER_F16
            } else {
                wgpu::Features::empty()
            },
            ..Default::default()
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&descriptor)).map_err(|e| e.to_string())?;
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        // Inspect the widened exponent before accumulation. Otherwise Metal can
        // contract the multiply into the FP32 accumulator and hide overflow.
        let precision = if native_half {
            r#"
            enable f16;
            alias Product = f16;
            fn widen(x:f16)->f32 {
                let bits=bitcast<u32>(f32(x));
                if (bits & 0x7f800000u)==0x7f800000u { return bitcast<f32>(0x7f800000u); }
                return f32(x);
            }
        "#
        } else {
            "alias Product = f32; fn widen(x:f32)->f32 {return x;}"
        };
        let code = format!("{precision}\n{}", include_str!("compute.wgsl"));
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("compute.wgsl"),
            source: wgpu::ShaderSource::Wgsl(code.into()),
        });
        let mut names = Vec::new();
        let mut pipeline = |name: &'static str| {
            let result = Kernel::new(&device, &module, name);
            if timing {
                names.push((result.clone(), name));
            }
            result
        };
        let gather_rows = pipeline("gather_rows");
        let elementwise = pipeline("elementwise");
        let fused = pipeline("fused");
        let reduce_tile = pipeline("reduce_tile");
        let reduce_short = pipeline("reduce_short");
        let relu_half = pipeline("relu_half");
        let widen_half = pipeline("widen_half");
        let relu = pipeline("relu");
        let bias_add = pipeline("bias_add");
        let linear = pipeline("linear");
        let linear_relu = pipeline("linear_relu");
        let matmul_bias_relu = pipeline("matmul_bias_relu");
        let softmax = pipeline("softmax");
        let tiled_conv = pipeline("tiled_conv");
        let tiled_conv_relu = pipeline("tiled_conv_relu");
        let cnn_decide = pipeline("cnn_decide");
        let cnn_delta = pipeline("cnn_delta");
        let cnn_adamw = pipeline("cnn_adamw");
        let train_loop = pipeline("train_mse_sgd");
        let conv_dx = pipeline("conv_dx");
        let sample_data = pipeline("sample_data");
        let conv_dw4 = pipeline("conv_dw4");
        let conv_dw = pipeline("conv_dw");
        let fused_dw = Kernel::new(&device, &module, "fused_dw");
        let pool_dx = pipeline("pool_dx");
        let expand_grad = pipeline("expand_grad");
        let softmax_grad = pipeline("softmax_grad");
        let optimizer = pipeline("optimizer");
        let pack_half = pipeline("pack_half");
        let mse = pipeline("mse");
        let cross_entropy_grad = pipeline("cross_entropy_grad");
        let cross_entropy = pipeline("cross_entropy");
        let conv_four = pipeline("conv_four");
        let gather_window = pipeline("gather_window");
        let gather_pair = pipeline("gather_pair");
        let batch_norm = pipeline("batch_norm");
        let conv2d = pipeline("conv2d");
        let conv2d_relu = pipeline("conv2d_relu");
        let pool_half = pipeline("pool_half");
        let pool2d = pipeline("pool2d");
        let swap_axes = pipeline("swap_axes");
        let apply_scale = pipeline("apply_scale");
        let decide_scale = pipeline("decide_scale");
        let scaling = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("dynamic scale"),
            contents: bytemuck::cast_slice(&[1024f32.to_bits(), 0]),
            usage: Usage::STORAGE | Usage::COPY_DST,
        });

        let matmul4 = pipeline("matmul4");
        let matmul = pipeline("matmul");
        if let Some(err) = pollster::block_on(device.pop_error_scope()) {
            return Err(err.to_string());
        }
        let simd = simd
            .then(|| simd::pipeline(&device, native_half, 0, 32))
            .flatten();
        let conv_tiles: [[std::cell::OnceCell<Option<wgpu::ComputePipeline>>; 2]; 6] =
            Default::default();
        if timing && native_half && simd.is_some() {
            for (i, tiles) in conv_tiles.iter().enumerate() {
                for (j, cell) in tiles.iter().enumerate() {
                    if let Some(kernel) = cell.get_or_init(|| simd::conv(&device, i, j)) {
                        names.push((
                            kernel.clone(),
                            [
                                "implicit_conv",
                                "simd_dx",
                                "simd_dw",
                                "implicit_3x3",
                                "simd_dw_half",
                                "simd_dw_half_3x3",
                            ][i],
                        ));
                    }
                }
            }
        }
        let tuning_id = simd::fingerprint(&info);
        if let Some(p) = &simd {
            names.push((p.clone(), "simd_matmul"));
        }
        Ok(Rc::new(Self {
            budget: None,
            simd,
            simd_dispatches: Cell::new(0),
            force_simd: std::env::var("REASONSCRIPT_GPU_SIMD").as_deref() == Ok("1"),
            conv_tiles,
            tuning_id,
            tune_hits: Cell::new(0),
            specialized: Cell::new(0),
            half_grad: Cell::new(0),
            group_open: Cell::new(false),
            init_us: Cell::new(started.elapsed().as_micros() as u64),
            cnn_steps: Cell::new(0),
            cnn_submissions: Cell::new(0),
            choices: Default::default(),
            simd_grad: Cell::new(0),
            tunes: Cell::new(0),
            small_tiles: Cell::new(0),
            simd_conv: Cell::new(0),
            cache_bytes: Cell::new(0),
            cache_hits: Cell::new(0),
            pending_files: Default::default(),
            prefetch_hits: Cell::new(0),
            prefetch_started: Cell::new(0),
            graphs: Default::default(),
            reuse: std::env::var("REASONSCRIPT_GPU_GRAPH").as_deref() != Ok("0"),
            graph_captures: Cell::new(0),
            graph_replays: Cell::new(0),
            reverse_reuses: Cell::new(0),
            recovery_released: Cell::new(0),
            planned_bytes: Cell::new(0),
            merged_passes: Cell::new(0),
            timer: timing.then(|| timing::Timer::new(&device, names)),
            mixed,
            native_half,
            half_storage: native_half
                && std::env::var("REASONSCRIPT_GPU_STORAGE_F16").as_deref() == Ok("1"),
            half_bytes: Cell::new(0),
            waits: Cell::new(0),
            async_submissions: Cell::new(0),
            loader_batches: Cell::new(0),
            stable: Cell::new(0),
            loss_scale: Cell::new(if native_half { 1024. } else { 1. }),
            scale_retries: Cell::new(0),
            scale_growths: Cell::new(0),
            scaling,
            apply_scale,
            decide_scale,
            retry: Cell::new(false),
            scale_decisions: Cell::new(0),
            packed: Cell::new(0),
            mse_fusions: Cell::new(0),
            cross_entropy_fusions: Cell::new(0),
            pool: Default::default(),
            tiled_convolutions: Cell::new(0),
            backward_passes: Cell::new(0),
            optimizer_steps: Cell::new(0),
            conv_fusions: Cell::new(0),
            linear_fusions: Cell::new(0),
            fusions: Cell::new(0),
            operations: Cell::new(0),
            batches: Cell::new(0),
            reductions: Cell::new(0),
            dispatches: Cell::new(0),
            uploads: Cell::new(0),
            readbacks: Cell::new(0),
            resident: Cell::new(0),
            peak: Cell::new(0),
            train_loop,
            cnn_delta,
            cnn_decide,
            cnn_adamw,
            loop_steps: Cell::new(0),
            rows: Cell::new(0),
            adjustments: Cell::new(0),
            interval_peak: Cell::new(0),
            interval_start: Cell::new(0),
            row_key: Cell::new([0; 4]),
            adapter: format!("{} ({:?})", info.name, info.backend),
            device,
            queue,
            gather_rows,
            elementwise,
            fused,
            reduce_tile,
            reduce_short,
            relu,
            relu_half,
            widen_half,
            activation_half: native_half
                && std::env::var("REASONSCRIPT_GPU_ACTIVATIONS_F16").as_deref() == Ok("1"),
            activation_saved: Cell::new(0),
            bias_add,
            linear,
            linear_relu,
            matmul_bias_relu,
            softmax,
            tiled_conv,
            tiled_conv_relu,
            conv_dx,
            sample_data,
            conv_dw,
            conv_dw4,
            fused_dw,
            building: Cell::new(false),
            graph_held: Cell::new(0),
            cache_budget: std::env::var("REASONSCRIPT_GPU_CACHE_MIB")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(64)
                .min(256)
                << 20,
            bind_groups_reused: Cell::new(0),
            bind_groups_created: Cell::new(0),
            compiled_copy_bytes: Cell::new(0),
            dataset_view_bytes: Cell::new(0),
            dataset_view_hits: Cell::new(0),
            dataset_reuse_bytes: Cell::new(0),
            state_reuse_bytes: Cell::new(0),
            schedule_rebases: Cell::new(0),
            cross_entropy_backward_fusions: Cell::new(0),
            compiled_encode_ns: Cell::new(0),
            memory_evictions: Cell::new(0),
            compiled_cache_hits: Cell::new(0),
            compiled_prepare_ns: Cell::new(0),
            compiled_steps: Cell::new(0),
            compiled_runs: Cell::new(0),
            fused_updates: Cell::new(0),
            compiled_fallbacks: Cell::new(0),
            wait_ns: Cell::new(0),
            pool_dx,
            expand_grad,
            softmax_grad,
            optimizer,
            pack_half,
            mse,
            cross_entropy,
            cross_entropy_grad,
            conv_four,
            gather_window,
            gather_pair,
            batch_norm,
            conv2d,
            conv2d_relu,
            pool2d,
            pool_half,
            swap_axes,
            matmul4,
            matmul,
        }))
    }

    pub fn dispatches(&self) -> u64 {
        self.dispatches.get()
    }

    pub fn tiled_convolutions(&self) -> u64 {
        self.tiled_convolutions.get()
    }
    pub fn backward_passes(&self) -> u64 {
        self.backward_passes.get()
    }
    pub fn optimizer_steps(&self) -> u64 {
        self.optimizer_steps.get()
    }
    pub fn conv_fusions(&self) -> u64 {
        self.conv_fusions.get()
    }
    pub fn linear_fusions(&self) -> u64 {
        self.linear_fusions.get()
    }
    pub fn fusions(&self) -> u64 {
        self.fusions.get()
    }
    pub fn operations(&self) -> u64 {
        self.operations.get()
    }
    pub fn batches(&self) -> u64 {
        self.batches.get()
    }
    pub fn reductions(&self) -> u64 {
        self.reductions.get()
    }
    pub fn uploads(&self) -> u64 {
        self.uploads.get()
    }
    pub fn readbacks(&self) -> u64 {
        self.readbacks.get()
    }
    pub fn peak_bytes(&self) -> u64 {
        self.peak.get()
    }
    pub fn resident_bytes(&self) -> u64 {
        self.resident.get() + self.prefetch_bytes()
    }

    fn account_peak(&self) {
        let bytes = self.resident_bytes();
        self.observe_resident(bytes);
        self.peak.set(self.peak.get().max(bytes));
        self.interval_peak.set(self.interval_peak.get().max(bytes));
    }

    fn track(self: &Rc<Self>, buffer: wgpu::Buffer) -> DeviceTensor {
        self.resident.set(self.resident.get() + buffer.size());
        self.account_peak();
        DeviceTensor {
            gpu: self.clone(),
            buffer: Rc::new(buffer),
            order_size: None,
            scratch: false,
            dataset_key: None,
            graph_view: false,
            half_len: None,
            conversion: None,
        }
    }

    pub fn supports_dispatch(&self, op: Op, elements: usize) -> bool {
        let limits = self.device.limits();
        let groups = match op {
            Op::MatmulGrad { m, n, .. } | Op::Matmul { m, n, .. } | Op::Linear { m, n, .. } => {
                m.max(n).div_ceil(16)
            }
            _ => elements.div_ceil(256),
        };
        groups <= limits.max_compute_workgroups_per_dimension as usize
            && elements <= (limits.max_storage_buffer_binding_size / 4) as usize
    }

    pub fn upload_half(self: &Rc<Self>, values: &[f64]) -> Result<DeviceTensor, String> {
        let bytes = values.len().div_ceil(2) as u64 * 4;
        if !self.half_storage
            || values.is_empty()
            || bytes > self.device.limits().max_storage_buffer_binding_size as u64
            || self.resident_bytes() + bytes > RESIDENT_LIMIT
        {
            return Err("invalid FP16 dataset size or storage mode".into());
        }
        let mut bits = Vec::with_capacity(bytes as usize / 2);
        for &v in values {
            let x = half::f16::from_f32(v as f32);
            if !x.is_finite() {
                return Err("dataset outside FP16 range".into());
            }
            bits.push(x.to_bits());
        }
        if bits.len() % 2 != 0 {
            bits.push(0);
        }
        let mut tensor = self.track(self.storage(bytes, Some(bytemuck::cast_slice(&bits)))?);
        tensor.half_len = Some(values.len());
        self.half_bytes.set(self.half_bytes.get() + bytes);
        self.uploads.set(self.uploads.get() + 1);
        Ok(tensor)
    }

    pub fn upload(self: &Rc<Self>, values: &[f64]) -> Result<DeviceTensor, String> {
        if values.is_empty()
            || values.len() > self.device.limits().max_storage_buffer_binding_size as usize / 4
        {
            return Err("invalid GPU input size".into());
        }
        let floats: Vec<f32> = values.iter().map(|&v| v as f32).collect();
        let buffer = self.storage(values.len() as u64 * 4, Some(bytemuck::cast_slice(&floats)))?;
        self.uploads.set(self.uploads.get() + 1);
        let mut t = self.track(buffer);
        if self.native_half
            && self.simd.is_some()
            && values.len() >= 256
            && std::env::var("REASONSCRIPT_GPU_PACK_CACHE").as_deref() != Ok("0")
            && floats.iter().all(|x| x.abs() <= 65504.)
        {
            t.conversion = Some(Default::default());
        }
        Ok(t)
    }

    pub fn run(self: &Rc<Self>, op: Op, a: &[f64], b: &[f64]) -> Result<Vec<f64>, String> {
        self.dispatch(op, &self.upload(a)?, &self.upload(b)?)
            .map_err(|e| format!("{e:?}"))?
            .download()
    }

    pub fn dispatch(
        self: &Rc<Self>,
        op: Op,
        a: &DeviceTensor,
        b: &DeviceTensor,
    ) -> Result<DeviceTensor, DispatchError> {
        let (result, command) = self.prepare(op, a, b)?;
        self.submit(&[command])?;
        Ok(result)
    }

    fn read(
        &self,
        encoder: wgpu::CommandEncoder,
        source: &wgpu::Buffer,
    ) -> Result<Vec<u32>, String> {
        self.read_ranges(encoder, &[source])
    }
    fn read_ranges(
        &self,
        mut encoder: wgpu::CommandEncoder,
        sources: &[&wgpu::Buffer],
    ) -> Result<Vec<u32>, String> {
        self.check_submission()?;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: sources.iter().map(|b| b.size()).sum(),
            usage: Usage::MAP_READ | Usage::COPY_DST,
            mapped_at_creation: false,
        });
        let mut offset = 0;
        for source in sources {
            encoder.copy_buffer_to_buffer(source, 0, &readback, offset, source.size());
            offset += source.size();
        }
        self.queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        let waiting = std::time::Instant::now();
        self.waits.set(self.waits.get() + 1);
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| e.to_string())?;
        rx.recv()
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        self.wait_ns
            .set(self.wait_ns.get() + waiting.elapsed().as_nanos() as u64);
        let data = slice.get_mapped_range();
        Ok(bytemuck::cast_slice(&data).to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a hardware GPU"]
    fn odd_sizes_and_invalid_inputs() {
        let gpu = Gpu::new().unwrap();
        let x: Vec<_> = (0..257).map(|i| i as f64 - 128.).collect();
        for op in [Op::Add, Op::Multiply] {
            let actual = gpu.run(op, &x, &x).unwrap();
            let expected: Vec<_> = x
                .iter()
                .map(|v| match op {
                    Op::Add => v + v,
                    _ => v * v,
                })
                .collect();
            assert_eq!(actual, expected);
        }
        let (m, k, n) = (17, 19, 33);
        let a: Vec<_> = (0..m * k).map(|i| (i % 11) as f64 - 5.).collect();
        let b: Vec<_> = (0..k * n).map(|i| (i % 7) as f64 - 3.).collect();
        let op = Op::Matmul { m, k, n };
        let actual = gpu.run(op, &a, &b).unwrap();
        for row in 0..m {
            for col in 0..n {
                let expected: f64 = (0..k).map(|i| a[row * k + i] * b[i * n + col]).sum();
                assert_eq!(actual[row * n + col], expected);
            }
        }
        assert!(gpu.run(op, &a, &x).is_err());
        assert!(gpu.run(Op::Add, &a, &x).is_err());
        assert!(gpu.run(Op::Multiply, &[], &[]).is_err());
        assert_eq!(gpu.dispatches(), 3);
    }

    #[test]
    #[ignore = "requires a hardware GPU"]
    fn packed_four_filter_gradient_keeps_scalar_reduction_order() {
        let mut gpu = Gpu::configured(true, false).unwrap();
        if !gpu.native_half {
            return;
        }
        Rc::get_mut(&mut gpu).unwrap().half_storage = true;
        let input = (0..3 * 5 * 13 * 17)
            .map(|i| (i % 43) as f64 / 64.)
            .collect::<Vec<_>>();
        let packed = gpu.upload_half(&input).unwrap();
        let plain = gpu.upload(&input).unwrap();
        let grad = gpu
            .upload(
                &(0..3 * 8 * 13 * 17)
                    .map(|i| ((i % 31) as f64 - 15.) / 128.)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        let op = Op::ConvGrad {
            window: Window {
                input: [3, 5, 13, 17],
                output: [3, 8, 13, 17],
                kernel: [3, 3],
                stride: [1; 2],
                padding: [1; 2],
                dilation: [1; 2],
            },
            groups: 1,
            weights: true,
        };
        let expected = gpu.dispatch(op, &grad, &plain).unwrap().download().unwrap();
        for _ in 0..2 {
            let actual = gpu
                .dispatch(op, &grad, &packed)
                .unwrap()
                .download()
                .unwrap();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    #[ignore = "requires a hardware GPU"]
    fn packed_prefetch_preserves_host_precision_and_rejects_stale_data() {
        let mut gpu = Gpu::configured(true, false).unwrap();
        if !gpu.native_half {
            return;
        }
        Rc::get_mut(&mut gpu).unwrap().half_storage = true;
        let path = std::path::Path::new("odd.rstensor");
        for key in [1, 2] {
            gpu.prefetch(path.into(), 2048, || {
                Some(([2; 32], vec![1001], vec![1.0001; 1001]))
            });
            let result = gpu.take_file(path, [key; 32]);
            assert_eq!(gpu.prefetch_bytes(), 0);
            if key == 1 {
                assert!(result.is_none());
                continue;
            }
            let (shape, t, host) = result.unwrap();
            assert_eq!(shape, [1001]);
            assert_eq!(t.download().unwrap(), vec![1.; 1001]);
            assert_eq!(host.unwrap(), vec![1.0001; 1001]);
        }
    }

    #[test]
    #[ignore = "requires a hardware GPU"]
    fn channel_normalization_and_adjoint_cross_lane_boundaries() {
        let gpu = Gpu::new().unwrap();
        let input = (0..2 * 3 * 131)
            .map(|i| (i % 19) as f64 / 8.)
            .collect::<Vec<_>>();
        let x = gpu.upload(&input).unwrap();
        let dy = gpu.upload(&vec![1.; input.len()]).unwrap();
        let gamma = gpu.upload(&[1., 2., 3.]).unwrap();
        let beta = gpu.upload(&[2., -1., 0.5]).unwrap();
        for gradient in 0..=3 {
            let (b, extra) = if gradient == 0 {
                (&gamma, &beta)
            } else {
                (&dy, &gamma)
            };
            let (out, cmd) = gpu
                .prepare_with_bias(
                    Op::BatchNorm {
                        channels: 3,
                        spatial: 131,
                        epsilon: 1e-5,
                        gradient,
                    },
                    &x,
                    b,
                    Some(extra),
                )
                .unwrap();
            gpu.submit(&[cmd]).unwrap();
            let v = out.download().unwrap();
            match gradient {
                0 => {
                    for (c, bias) in [2., -1., 0.5].into_iter().enumerate() {
                        let sum: f64 = v
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| i / 131 % 3 == c)
                            .map(|(_, x)| x)
                            .sum();
                        assert!((sum / 262. - bias).abs() < 1e-5);
                    }
                }
                1 | 2 => assert!(v.iter().all(|x| x.abs() < 1e-4)),
                _ => assert_eq!(v, [262.; 3]),
            }
        }
    }

    #[test]
    #[ignore = "requires a hardware GPU"]
    fn paired_gathers_share_indices_and_keep_independent_widths() {
        let mut gpu = Gpu::new().unwrap();
        Rc::get_mut(&mut gpu).unwrap().half_storage = true;
        let x = gpu.upload(&[1., 2., 3., 4., 5., 6.]).unwrap();
        let y = gpu.upload_half(&[0.25, 0.5, 0.75]).unwrap();
        let ids = gpu.upload(&[-1., 0., 1.]).unwrap();
        let (a, first) = gpu
            .prepare(Op::GatherRows { rows: 3, width: 2 }, &x, &ids)
            .unwrap();
        let (b, second) = gpu
            .prepare(Op::GatherRows { rows: 3, width: 1 }, &y, &ids)
            .unwrap();
        gpu.submit(&[first, second]).unwrap();
        assert_eq!(a.download().unwrap(), [5., 6., 1., 2., 3., 4.]);
        assert_eq!(b.download().unwrap(), [0.75, 0.25, 0.5]);
        assert_eq!(gpu.dispatches(), 1);
    }

    #[test]
    #[ignore = "requires a hardware GPU"]
    fn checkpoint_ranges_preserve_order_and_packed_lengths() {
        let mut gpu = Gpu::new().unwrap();
        Rc::get_mut(&mut gpu).unwrap().half_storage = true;
        let a = gpu.upload(&[2., 3.]).unwrap();
        let b = gpu.upload_half(&[0.25, -1., 2.]).unwrap();
        let rows = DeviceTensor::download_many(&[&b, &a, &b]).unwrap();
        assert_eq!(
            rows,
            vec![vec![0.25, -1., 2.], vec![2., 3.], vec![0.25, -1., 2.]]
        );
        assert_eq!(gpu.readbacks(), 1);
        assert_eq!(gpu.waits.get(), 1);
    }

    #[test]
    #[ignore = "requires a hardware GPU"]
    fn graph_admission_reclaims_pooled_storage() {
        let mut gpu = Gpu::new().unwrap();
        Rc::get_mut(&mut gpu).unwrap().cache_budget = 128;
        let a = gpu.upload(&[1.; 8]).unwrap();
        let b = gpu.upload(&[2.; 8]).unwrap();
        let idle = gpu.upload(&[3.; 24]).unwrap();
        drop(idle);
        let (out, cmd) = gpu.prepare(Op::Add, &a, &b).unwrap();
        gpu.submit(&[cmd]).unwrap();
        assert_eq!(out.download().unwrap(), [3.; 8]);
        assert!(gpu.graph_bytes() > 0);
        assert_eq!(gpu.graph_bytes(), gpu.graph_held.get());
        assert!(gpu.pool_stats().2 + gpu.graph_bytes() <= 128);
        assert!(gpu.memory_evictions.get() > 0);
    }

    #[test]
    #[ignore = "requires a hardware GPU"]
    fn storage_reuse_waits_for_command_and_last_handle() {
        let gpu = Gpu::new().unwrap();
        let a = gpu.upload(&[1., 2., 3.]).unwrap();
        let (out, command) = gpu.prepare(Op::Add, &a, &a).unwrap();
        drop(a);
        assert_eq!(gpu.pool_stats(), (0, 2, 0));
        drop(command);
        assert_eq!(gpu.pool_stats(), (0, 2, 12));
        let b = gpu.upload(&[-1., 4., 0.]).unwrap();
        assert_eq!(gpu.pool_stats(), (1, 2, 0));
        assert_eq!(b.download().unwrap(), [-1., 4., 0.]);
        drop((out, b));
        assert_eq!(gpu.resident_bytes(), 0);
        assert_eq!(gpu.pool_stats(), (1, 2, 24));
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn mixed_odd_matrix_and_dispatch_timestamps() {
        let gpu = Gpu::configured(true, true).unwrap();
        let op = Op::Matmul { m: 1, k: 3, n: 1 };
        let value = gpu.run(op, &[1.0001, 2., -3.], &[1., 0.5, 2.]).unwrap();
        assert_eq!(value, [-4.]);
        assert_eq!(gpu.packed.get(), if gpu.native_half { 0 } else { 2 });
        assert_eq!(gpu.dispatches(), if gpu.native_half { 1 } else { 3 });
        if let Some(samples) = gpu.kernel_ns() {
            assert!(samples.values().flatten().all(|v| *v > 0.));
            assert_eq!(
                samples.values().map(|v| v.len() as u64).sum::<u64>() + gpu.timing_dropped(),
                gpu.dispatches()
            );
        }
        assert!(gpu.run(op, &[70000., 1., 1.], &[1., 1., 1.]).is_err());
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn grouped_status_recovers_packed_odd_activation() {
        let mut gpu = Gpu::configured(true, false).unwrap();
        if !gpu.native_half {
            return;
        }
        Rc::get_mut(&mut gpu).unwrap().activation_half = true;
        let x = gpu.upload(&[1., -1., 3.]).unwrap();
        let (h, relu) = gpu.prepare(Op::Relu, &x, &x).unwrap();
        let (y, add) = gpu.prepare(Op::Add, &h, &h).unwrap();
        drop(h);
        let plan = gpu.checkpoint_reverse(vec![relu, add]);
        assert_eq!(gpu.half_bytes.get(), 0);
        let restored = gpu.restore_reverse(plan).unwrap();
        assert_eq!(gpu.half_bytes.get(), 8);
        let one = gpu.upload(&[1.]).unwrap();
        let factor = gpu.upload(&[128.]).unwrap();
        let (seed, s) = gpu.prepare(Op::ScaleLoss, &one, &one).unwrap();
        let (grad, m) = gpu
            .prepare(Op::Matmul { m: 1, k: 1, n: 1 }, &seed, &factor)
            .unwrap();
        let (out, u) = gpu.prepare(Op::Unscale, &grad, &grad).unwrap();
        let second = [s, m, u];
        let mut group = StepGroup::new(&gpu);
        group.push(&restored).unwrap();
        group.push(&second).unwrap();
        let mut flights = group.launch().into_iter();
        flights.next().unwrap().finish(&gpu).unwrap();
        let status = flights.next().unwrap().finish(&gpu);
        assert!(status.is_err());
        gpu.finish_backward(&second, 0, status).unwrap();
        assert_eq!(gpu.scale_retries.get(), 2);
        assert_eq!(out.download().unwrap(), [128.]);
        assert_eq!(y.download().unwrap(), [2., 0., 6.]);
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn joined_cnn_retries_scaled_operations_only() {
        let gpu = Gpu::configured(true, false).unwrap();
        if !gpu.native_half {
            return;
        }
        let one = gpu.upload(&[1.]).unwrap();
        let x = gpu.upload(&[128.]).unwrap();
        let window = Window {
            input: [1; 4],
            output: [1; 4],
            kernel: [1; 2],
            stride: [1; 2],
            padding: [0; 2],
            dilation: [1; 2],
        };
        let (z, conv) = gpu
            .prepare(Op::Conv2d { window, groups: 1 }, &one, &one)
            .unwrap();
        let (seed, a) = gpu.prepare(Op::ScaleLoss, &z, &z).unwrap();
        let op = Op::Matmul { m: 1, k: 1, n: 1 };
        let (dy, b) = gpu.prepare(op, &seed, &x).unwrap();
        let (grad, c) = gpu.prepare(Op::Unscale, &dy, &dy).unwrap();
        gpu.submit_backward(&[conv, a, b, c]).unwrap();
        assert_eq!(gpu.scale_retries.get(), 2);
        assert_eq!(grad.download().unwrap(), [128.]);
        let (_, bad) = gpu.prepare(op, &x, &gpu.upload(&[1024.]).unwrap()).unwrap();
        let (_, scale) = gpu.prepare(Op::ScaleLoss, &one, &one).unwrap();
        assert!(gpu.submit_backward(&[bad, scale]).is_err());
        assert_eq!(gpu.scale_retries.get(), 2);
        assert_eq!(gpu.loss_scale.get(), 256.);
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn half_product_retries_scaled_gradient_and_replays_with_new_scale() {
        let gpu = Gpu::configured(true, false).unwrap();
        if !gpu.native_half {
            return;
        }
        let op = Op::Matmul { m: 1, k: 1, n: 1 };
        assert_eq!(
            gpu.run(op, &[1.0009765625], &[1.0009765625]).unwrap(),
            [1.001953125]
        );
        let one = gpu.upload(&[1.]).unwrap();
        let x = gpu.upload(&[128.]).unwrap();
        let (seed, a) = gpu.prepare(Op::ScaleLoss, &one, &one).unwrap();
        let (dy, b) = gpu.prepare(op, &seed, &x).unwrap();
        let (grad, c) = gpu.prepare(Op::Unscale, &dy, &dy).unwrap();
        let (updated, d) = gpu.prepare(Op::Sgd(1. / 256.), &one, &grad).unwrap();
        let commands = [a, b, c, d];
        gpu.submit_backward(&commands).unwrap();
        assert_eq!(gpu.loss_scale.get(), 256.);
        assert_eq!(gpu.scale_retries.get(), 2);
        assert_eq!(updated.download().unwrap(), [0.5]);
        assert_eq!(one.download().unwrap(), [1.]);
        assert_eq!(grad.download().unwrap(), [128.]);
        for _ in 1..32 {
            gpu.submit_backward(&commands).unwrap();
        }
        assert_eq!(gpu.loss_scale.get(), 512.);
        assert_eq!(gpu.scale_growths.get(), 1);
        gpu.submit_backward(&commands).unwrap();
        assert_eq!(gpu.loss_scale.get(), 256.);
        assert_eq!(gpu.scale_retries.get(), 3);
        assert_eq!(gpu.backward_passes(), 33);
        assert_eq!(gpu.optimizer_steps(), 33);
        assert_eq!(updated.download().unwrap(), [0.5]);
        assert!(gpu.graph_replays.get() >= 32);
    }
}

#[cfg(test)]
mod execution_tests {
    use super::*;
    #[test]
    #[ignore = "requires hardware GPU"]
    fn simd_transposed_rectangles_and_nonfinite_status() {
        let gpu = Gpu::configured(true, false).unwrap();
        if gpu.simd.is_none() {
            return;
        }
        let (m, k, n) = (128, 136, 160);
        let a: Vec<_> = (0..m * k).map(|x| ((x % 17) as f64 - 8.) / 8.).collect();
        let b: Vec<_> = (0..k * n).map(|x| ((x % 11) as f64 - 5.) / 8.).collect();
        for transpose_left in [false, true] {
            let op = Op::MatmulGrad {
                m,
                k,
                n,
                transpose_left,
            };
            let out = gpu.run(op, &a, &b).unwrap();
            for i in 0..m {
                for j in 0..n {
                    let expected = (0..k)
                        .map(|l| {
                            if transpose_left {
                                a[l * m + i] * b[l * n + j]
                            } else {
                                a[i * k + l] * b[j * k + l]
                            }
                        })
                        .sum::<f64>();
                    assert_eq!(out[i * n + j], expected);
                }
            }
        }
        assert_eq!(gpu.simd_dispatches.get(), 2);
        let mut x = a.clone();
        x[5] = 70000.;
        assert!(gpu.run(Op::Matmul { m, k, n }, &x, &b).is_err());
    }
    #[test]
    #[ignore = "requires hardware GPU"]
    fn graph_live_ranges_preserve_branches_and_observable_values() {
        let gpu = Gpu::new().unwrap();
        let x = gpu.upload(&[1., -2., 3.]).unwrap();
        let mut v = x.clone();
        let mut graph = vec![];
        let mut kept = None;
        for i in 0..20 {
            let (out, cmd) = gpu.prepare(Op::Negate, &v, &v).unwrap();
            graph.push(cmd);
            if i == 2 {
                kept = Some(out.clone());
            }
            v = out;
        }
        let (out, cmd) = gpu
            .prepare(Op::Subtract, &v, kept.as_ref().unwrap())
            .unwrap();
        graph.push(cmd);
        drop(v);
        let before = gpu.resident_bytes();
        gpu.plan_storage(&mut graph);
        assert!(gpu.resident_bytes() < before);
        assert_eq!(before - gpu.resident_bytes(), gpu.planned_bytes.get());
        for _ in 0..2 {
            gpu.submit(&graph).unwrap();
            assert_eq!(out.download().unwrap(), [2., -4., 6.]);
            assert_eq!(kept.as_ref().unwrap().download().unwrap(), [-1., 2., -3.]);
        }
    }
}

#[cfg(test)]
mod resident_tests {
    use super::*;

    #[test]
    #[ignore = "requires hardware GPU"]
    fn packed_activations_obey_odd_lengths_and_graph_replay() {
        let mut gpu = Gpu::configured(true, false).unwrap();
        if !gpu.native_half {
            return;
        }
        Rc::get_mut(&mut gpu).unwrap().activation_half = true;
        let window = Window {
            input: [1, 1, 3, 3],
            output: [1, 1, 2, 2],
            kernel: [2, 2],
            stride: [1, 1],
            padding: [0, 0],
            dilation: [1, 1],
        };
        for scale in [1., 2.] {
            let data: Vec<_> = (-4..=4).map(|v| v as f64 * scale).collect();
            let x = gpu.upload(&data).unwrap();
            let (y, a) = gpu.prepare(Op::Relu, &x, &x).unwrap();
            let (z, b) = gpu
                .prepare(
                    Op::Pool2d {
                        window,
                        maximum: true,
                        include_pad: false,
                    },
                    &y,
                    &y,
                )
                .unwrap();
            let (avg, c) = gpu
                .prepare(
                    Op::Pool2d {
                        window,
                        maximum: false,
                        include_pad: false,
                    },
                    &y,
                    &y,
                )
                .unwrap();
            let (sum, d) = gpu.prepare(Op::Add, &z, &avg).unwrap();
            let (tr, e) = gpu.prepare(Op::Transpose([2, 1, 2, 1]), &z, &z).unwrap();
            gpu.submit(&[a, b, c, d, e]).unwrap();
            assert_eq!(y.buffer.size(), 20);
            assert_eq!(z.buffer.size(), 8);
            assert_eq!(
                y.download().unwrap(),
                data.iter().map(|v| v.max(0.)).collect::<Vec<_>>()
            );
            assert_eq!(
                sum.download().unwrap(),
                [0., 1.25, 4.25, 6.].map(|v| v * scale)
            );
            assert_eq!(tr.download().unwrap(), [0., 3., 1., 4.].map(|v| v * scale));
        }
        assert!(gpu.graph_replays.get() > 0);
        assert_eq!(gpu.half_bytes.get(), 0);
        assert!(gpu.run(Op::Relu, &[1., 70000.], &[1., 70000.]).is_err());
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn cached_weights_rebind_and_convolution_respects_batch_padding_and_bias() {
        let gpu = Gpu::configured(true, false).unwrap();
        if gpu.simd.is_none() {
            return;
        }
        let x = gpu.upload(&vec![1.; 2 * 32 * 16 * 16]).unwrap();
        let b = gpu.upload(&[1.; 32]).unwrap();
        let window = Window {
            input: [2, 32, 16, 16],
            output: [2, 32, 16, 16],
            kernel: [3, 3],
            stride: [1, 1],
            padding: [1, 1],
            dilation: [1, 1],
        };
        for value in [0.125, 0.25] {
            let w = gpu.upload(&vec![value; 32 * 32 * 9]).unwrap();
            let (out, c) = gpu
                .prepare_with_bias(Op::Conv2d { window, groups: 1 }, &x, &w, Some(&b))
                .unwrap();
            for _ in 0..2 {
                gpu.submit(std::slice::from_ref(&c)).unwrap();
                let y = out.download().unwrap();
                assert_eq!(y[0], 1. + 4. * 32. * value);
                assert_eq!(y[32 * 256 + 17], 1. + 9. * 32. * value);
            }
        }
        assert_eq!(gpu.simd_conv.get(), 4);
        assert_eq!(gpu.cache_hits.get(), 5);
        assert_eq!(gpu.cache_bytes.get(), 32768);
        assert_eq!(gpu.packed.get(), 3);
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn resident_training_crosses_chunk_boundary_and_adjusts_rows() {
        let gpu = Gpu::configured(false, false).unwrap();
        let key = [257, 1, 1, 1];
        assert_eq!(gpu.adjust_rows(key, 128, 1024), 128);
        let x = gpu.upload(&vec![1.; 257]).unwrap();
        let y = gpu.upload(&vec![1.; 257]).unwrap();
        let w = gpu.upload(&[0.]).unwrap();
        let learned = gpu
            .train_mse_sgd([&x, &y, &w], [257, 1, 1], 2, 0.25)
            .unwrap();
        assert_eq!(learned.download().unwrap(), [0.75]);
        assert_eq!(w.download().unwrap(), [0.]);
        assert_eq!(gpu.dispatches(), 1);
        assert_eq!(gpu.adjust_rows(key, 128, 1024), 32);
        assert_eq!(gpu.adjust_rows(key, 128, 1024), 64);
        assert_eq!(gpu.adjustments.get(), 2);
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn implicit_gradients_match_strided_dilated_reference() {
        let gpu = Gpu::configured(true, false).unwrap();
        if gpu.conv_kernel(2, 0).is_none() {
            return;
        }
        let window = Window {
            input: [2, 32, 16, 16],
            output: [2, 32, 8, 16],
            kernel: [3, 3],
            stride: [2, 1],
            padding: [2, 2],
            dilation: [2, 2],
        };
        let dy = gpu.upload(&vec![1.; 2 * 32 * 128]).unwrap();
        let x = gpu.upload(&vec![1.; 2 * 32 * 256]).unwrap();
        let w = gpu.upload(&vec![1.; 32 * 32 * 9]).unwrap();
        for weights in [false, true] {
            let result = gpu
                .dispatch(
                    Op::ConvGrad {
                        window,
                        groups: 1,
                        weights,
                    },
                    &dy,
                    if weights { &x } else { &w },
                )
                .unwrap()
                .download()
                .unwrap();
            if weights {
                assert_eq!(result[0], 2. * 7. * 14.);
                assert_eq!(result[4], 2. * 8. * 16.);
            } else {
                assert_eq!(result[0], 4. * 32.);
                assert_eq!(result[16], 0.);
                assert_eq!(result[4 * 16 + 4], 9. * 32.);
            }
        }
        assert_eq!(gpu.simd_grad.get(), 2);
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn graph_plans_share_only_temporary_reduction_storage() {
        let gpu = Gpu::configured(false, false).unwrap();
        let x = gpu.upload(&vec![2.; 1024]).unwrap();
        for mean in [false, true, false, true] {
            let result = gpu
                .dispatch(
                    Op::Reduce {
                        width: 1024,
                        mean,
                        rank: 0,
                        mask: 0,
                        dims: [0; 8],
                    },
                    &x,
                    &x,
                )
                .unwrap();
            assert_eq!(result.download().unwrap(), [if mean { 2. } else { 2048. }]);
        }
        assert_eq!(gpu.graph_replays.get(), 2);
        assert_eq!(gpu.graph_bytes(), 4 * 80 + 4 * 4);
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn convolution_graph_keeps_adam_state_and_initial_weights_separate() {
        let gpu = Gpu::configured(false, false).unwrap();
        let x = gpu.upload(&[1.; 4]).unwrap();
        let y = gpu.upload(&[0.; 4]).unwrap();
        let w = gpu.upload(&[1.]).unwrap();
        let window = Window {
            input: [1, 1, 2, 2],
            output: [1, 1, 2, 2],
            kernel: [1, 1],
            stride: [1; 2],
            padding: [0; 2],
            dilation: [1; 2],
        };
        for _ in 0..2 {
            let trained = gpu
                .train_conv_adamw([&x, &y, &w], window, 2, [0.1, 0.5, 0.5, 1e-8, 0.])
                .unwrap();
            let expected =
                0.9 - 0.1 * ((2.0 + 2.0 * 1.8) / 3.0) / ((4.0 + 2.0 * 1.8 * 1.8) / 3.0f64).sqrt();
            assert!((trained.download().unwrap()[0] - expected).abs() < 1e-6);
        }
        assert_eq!(gpu.cnn_submissions.get(), 2);
        assert_eq!(gpu.cnn_steps.get(), 4);
        assert_eq!(w.download().unwrap(), [1.]);
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn cnn_retry_preserves_the_successful_prefix() {
        let gpu = Gpu::configured(true, false).unwrap();
        if !gpu.native_half {
            return;
        }
        let x = gpu.upload(&[1.]).unwrap();
        let y = gpu.upload(&[-20.]).unwrap();
        let window = Window {
            input: [1; 4],
            output: [1; 4],
            kernel: [1; 2],
            stride: [1; 2],
            padding: [0; 2],
            dilation: [1; 2],
        };
        let run = || {
            gpu.train_conv_adamw([&x, &y, &x], window, 35, [0.001, 0.9, 0.999, 1e-5, 0.01])
                .unwrap()
                .download()
                .unwrap()
        };
        // Growth after step 32 makes the next scaled delta overflow.
        let retried = run();
        assert_eq!(gpu.scale_retries.get(), 1);
        assert_eq!(gpu.loss_scale.get(), 1024.);
        assert_eq!(gpu.stable.get(), 3);
        gpu.restore_scale(512., 0);
        assert_eq!(retried, run());
        assert_eq!(gpu.scale_retries.get(), 1);
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn packed_activation_feeds_simd_weight_gradient() {
        let mut gpu = Gpu::configured(true, false).unwrap();
        if !gpu.native_half || gpu.conv_kernel(4, 0).is_none() {
            return;
        }
        Rc::get_mut(&mut gpu).unwrap().activation_half = true;
        let x = gpu.upload(&vec![0.5; 32 * 128]).unwrap();
        let saved = gpu.dispatch(Op::Relu, &x, &x).unwrap();
        assert_eq!(saved.half_len, Some(32 * 128));
        let window = Window {
            input: [1, 32, 8, 16],
            output: [1, 32, 8, 16],
            kernel: [3, 3],
            stride: [1; 2],
            padding: [1; 2],
            dilation: [1; 2],
        };
        for _ in 0..2 {
            let dw = gpu
                .dispatch(
                    Op::ConvGrad {
                        window,
                        groups: 1,
                        weights: true,
                    },
                    &x,
                    &saved,
                )
                .unwrap()
                .download()
                .unwrap();
            assert_eq!(dw[0], 7. * 15. * 0.25);
            assert_eq!(dw[4], 32.);
        }
        assert_eq!(gpu.half_grad.get(), 2);
    }
}

#[cfg(unix)]
pub use timing::thread_cpu_ns;
