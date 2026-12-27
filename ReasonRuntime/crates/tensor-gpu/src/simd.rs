//! Optional, fixed Metal shader for Apple silicon. No user-provided MSL.

pub(super) fn pipeline(
    device: &wgpu::Device,
    half: bool,
    kind: usize,
    tile: usize,
) -> Option<wgpu::ComputePipeline> {
    if !device
        .features()
        .contains(wgpu::Features::EXPERIMENTAL_PASSTHROUGH_SHADERS)
    {
        return None;
    }
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    let entries = [0, 1, 2, 3, 4, 5].map(|binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: if binding == 3 {
                wgpu::BufferBindingType::Uniform
            } else {
                wgpu::BufferBindingType::Storage {
                    read_only: binding < 2 || binding == 5,
                }
            },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    });
    let group = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &entries,
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[&group],
        push_constant_ranges: &[],
    });
    let source = format!(
        "#define STRIP_DW {}\n#define SPECIAL {}\n#define PACKED {}\n#define TILE {tile}\n#define DX {}\n#define DW {}\n#define Scalar {}\n{}",
        kind==6, kind==4, kind>=5, kind == 2,
        kind == 3 || kind>=5,
        if half { "half" } else { "float" },
        if kind == 0 {
            include_str!("matmul.metal")
        } else {
            include_str!("conv.metal")
        }
    );
    // SAFETY: this static kernel uses the six contiguous bindings above.
    // prepare_inner validates both input lengths and the output. Dispatch
    // uses one complete SIMD group, whole tiles and K divisible by eight.
    let module = unsafe {
        device.create_shader_module_passthrough(wgpu::ShaderModuleDescriptorPassthrough {
            entry_point: "simd_matmul".into(),
            num_workgroups: (32, 1, 1),
            msl: Some(source.into()),
            ..Default::default()
        })
    };
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("simd_matmul"),
        layout: Some(&layout),
        module: &module,
        entry_point: Some("simd_matmul"),
        compilation_options: Default::default(),
        cache: None,
    });
    if let Some(err) = pollster::block_on(device.pop_error_scope()) {
        eprintln!("SIMD matrix pipeline unavailable: {err}");
        return None;
    }
    Some(pipeline)
}

pub fn conv(device: &wgpu::Device, i: usize, j: usize) -> Option<wgpu::ComputePipeline> {
    pipeline(device, i == 0 || i == 3, i + 1, 32 >> j)
}

pub fn fingerprint(info: &wgpu::AdapterInfo) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    format!("{info:?}").hash(&mut h);
    include_str!("conv.metal").hash(&mut h);
    include_str!("simd.rs").hash(&mut h);
    h.finish()
}
impl super::Gpu {
    pub(super) fn conv_kernel(&self, i: usize, j: usize) -> Option<&wgpu::ComputePipeline> {
        self.simd.as_ref()?;
        self.conv_tiles[i][j]
            .get_or_init(|| conv(&self.device, i, j))
            .as_ref()
    }
}
