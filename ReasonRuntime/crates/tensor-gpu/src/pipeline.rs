// Compile WGSL entry points on first use. Cloning a module or device
// only increments a handle count. Profiling resolves names up front.
use std::cell::OnceCell;
pub(super) struct Kernel {
    device: wgpu::Device,
    module: wgpu::ShaderModule,
    name: &'static str,
    pipeline: OnceCell<wgpu::ComputePipeline>,
}
impl Kernel {
    pub fn new(device: &wgpu::Device, module: &wgpu::ShaderModule, name: &'static str) -> Self {
        Self {
            device: device.clone(),
            module: module.clone(),
            name,
            pipeline: OnceCell::new(),
        }
    }
}
impl std::ops::Deref for Kernel {
    type Target = wgpu::ComputePipeline;
    fn deref(&self) -> &Self::Target {
        self.pipeline.get_or_init(|| {
            self.device
                .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(self.name),
                    layout: None,
                    module: &self.module,
                    entry_point: Some(self.name),
                    compilation_options: Default::default(),
                    cache: None,
                })
        })
    }
}
