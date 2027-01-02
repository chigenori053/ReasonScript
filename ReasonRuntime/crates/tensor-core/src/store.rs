//! Tensor storage and handle registry, matching
//! `frontend/tensor/runtime.py`'s `_Tensor` / `TensorRuntime._new` /
//! `TensorRuntime._refs`.
//!
//! Resource-policy limits, Tensor I/O capabilities, and resource-root path
//! confinement are enforced here. One remaining diagnostic simplification is
//! that non-finite values are rejected with a single `TSF-010` regardless of
//! which operation produced them (Python distinguishes `TSF-010` at
//! creation from `TSF-012` mid-computation). Shape/rank/finite-value
//! *correctness* is enforced.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use crate::autograd::{Autograd, GradOp};
use crate::dtype::{Dtype, NumericMode};
use crate::error::{Result, TensorCoreError};
use crate::shape::product;

#[derive(Clone, Debug)]
pub struct TensorData {
    pub shape: Vec<usize>,
    pub dtype: Dtype,
    pub data: Vec<f64>,
}

#[cfg(feature = "gpu")]
use reasonscript_tensor_gpu::{DeviceTensor, Gpu};

/// Immutable handles share both copies until the VM releases the last root.
/// Shape and dtype are available without forcing a device-to-host transfer.
pub struct StoredTensor {
    pub shape: Vec<usize>,
    pub dtype: Dtype,
    host: std::cell::OnceCell<Result<TensorData>>,
    #[cfg(feature = "gpu")]
    device: std::cell::OnceCell<DeviceTensor>,
    #[cfg(feature = "gpu")]
    checksum: Option<[u8; 32]>,
    #[cfg(feature = "gpu")]
    packed: std::cell::OnceCell<DeviceTensor>,
}

impl StoredTensor {
    #[cfg(feature = "gpu")]
    pub fn prefetch_host<'a>(values: impl Iterator<Item = &'a Self>) -> Result<()> {
        let mut pending = Vec::new();
        let mut buffers = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for value in values {
            if value.host.get().is_none() && seen.insert(value as *const Self) {
                if let Some(buffer) = value.device.get() {
                    pending.push(value);
                    buffers.push(buffer);
                }
            }
        }
        if pending.len() > 1 {
            let rows = DeviceTensor::download_many(&buffers)
                .map_err(|e| TensorCoreError::new("RT-GPU-002", e))?;
            for (v, data) in pending.into_iter().zip(rows) {
                let _ = v.host.set(Ok(TensorData {
                    shape: v.shape.clone(),
                    dtype: v.dtype,
                    data,
                }));
            }
        }
        Ok(())
    }

    pub fn device_name(&self) -> &'static str {
        #[cfg(feature = "gpu")]
        if self.device.get().is_some() && self.host.get().is_none() {
            return "gpu";
        }
        "cpu"
    }

    fn host(&self) -> Result<&TensorData> {
        self.host
            .get_or_init(|| {
                #[cfg(feature = "gpu")]
                if let Some(buffer) = self.device.get() {
                    let data = buffer
                        .download()
                        .map_err(|e| TensorCoreError::new("RT-GPU-002", e))?;
                    return Ok(TensorData {
                        shape: self.shape.clone(),
                        dtype: self.dtype,
                        data,
                    });
                }
                Err(TensorCoreError::new("TSF-001", "missing tensor storage"))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    #[cfg(feature = "gpu")]
    pub fn device_buffer(&self) -> Option<&DeviceTensor> {
        self.device.get()
    }

    #[cfg(feature = "gpu")]
    pub fn resident(&self) -> bool {
        self.device.get().is_some()
    }

    #[cfg(feature = "gpu")]
    pub fn dataset(&self, gpu: &std::rc::Rc<Gpu>) -> Result<&DeviceTensor> {
        if let Some(key) = self.checksum.filter(|_| self.device.get().is_none()) {
            let slot = if gpu.half_storage {
                &self.packed
            } else {
                &self.device
            };
            if let Some(existing) = slot.get() {
                return Ok(existing);
            }
            let buf = gpu
                .dataset(key, &self.host()?.data)
                .map_err(|e| TensorCoreError::new("RT-GPU-002", e))?;
            return Ok(slot.get_or_init(|| buf));
        }
        if !gpu.half_storage || self.device.get().is_some() {
            return self.upload(gpu);
        }
        if let Some(buffer) = self.packed.get() {
            return Ok(buffer);
        }
        let buffer = gpu
            .upload_half(&self.host()?.data)
            .map_err(|e| TensorCoreError::new("RT-GPU-002", e))?;
        Ok(self.packed.get_or_init(|| buffer))
    }

    #[cfg(feature = "gpu")]
    pub fn packed_dataset(&self) -> bool {
        self.packed.get().is_some()
    }

    #[cfg(feature = "gpu")]
    pub fn upload(&self, gpu: &std::rc::Rc<Gpu>) -> Result<&DeviceTensor> {
        if let Some(buffer) = self.device.get() {
            return Ok(buffer);
        }
        let buffer = gpu
            .upload(&self.host()?.data)
            .map_err(|e| TensorCoreError::new("RT-GPU-002", e))?;
        Ok(self.device.get_or_init(|| buffer))
    }
}

pub struct TensorStore {
    refs: HashMap<String, StoredTensor>,
    managed_limit: Option<u64>,
    managed_bytes: u64,
    next_id: u64,
    pub autograd: Autograd,
    numeric_mode: NumericMode,
    policy: TensorPolicy,
    resource_root: PathBuf,
    filesystem_read: bool,
    filesystem_write: bool,
}

#[derive(Clone, Debug)]
pub struct TensorPolicy {
    pub max_rank: usize,
    pub max_elements: usize,
    pub max_tensor_bytes: usize,
    pub max_live_tensors: usize,
    pub max_shape_dimension: usize,
    pub max_artifact_bytes: usize,
    pub inline_elements: usize,
    pub max_autograd_nodes: usize,
    pub max_saved_tensor_bytes: usize,
}

impl Default for TensorPolicy {
    fn default() -> Self {
        Self {
            max_rank: 8,
            max_elements: 10_000_000,
            max_tensor_bytes: 256 * 1024 * 1024,
            max_live_tensors: 1_000,
            max_shape_dimension: 10_000_000,
            max_artifact_bytes: 256 * 1024 * 1024,
            inline_elements: 256,
            max_autograd_nodes: 100_000,
            max_saved_tensor_bytes: 512 * 1024 * 1024,
        }
    }
}

impl Default for TensorStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TensorStore {
    pub fn new() -> Self {
        TensorStore {
            refs: HashMap::new(),
            next_id: 1,
            managed_limit: None,
            managed_bytes: 0,
            autograd: Autograd::default(),
            numeric_mode: NumericMode::default(),
            policy: TensorPolicy::default(),
            resource_root: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            filesystem_read: true,
            filesystem_write: true,
        }
    }

    pub fn with_numeric_mode(mode: NumericMode) -> Self {
        TensorStore {
            numeric_mode: mode,
            ..Self::new()
        }
    }

    pub fn numeric_mode(&self) -> NumericMode {
        self.numeric_mode
    }

    pub fn configure_context(
        &mut self,
        policy: TensorPolicy,
        resource_root: PathBuf,
        filesystem_read: bool,
        filesystem_write: bool,
    ) {
        self.policy = policy;
        self.resource_root = resource_root;
        self.filesystem_read = filesystem_read;
        self.filesystem_write = filesystem_write;
    }

    pub fn metadata(&self) -> Vec<serde_json::Value> {
        let mut ids: Vec<_> = self.refs.keys().collect();
        ids.sort();
        ids.into_iter()
            .map(|id| {
                let tensor = &self.refs[id];
                serde_json::json!({
                    "tensor_id": id,
                    "shape": tensor.shape,
                    "rank": tensor.shape.len(),
                    "dtype": tensor.dtype.name(),
                    "device": tensor.device_name(),
                    "backend": "rust",
                    "storage_ref": format!("runtime://tensor/{id}"),
                    "lifecycle": "available",
                })
            })
            .collect()
    }

    pub fn tensor_info(&self, id: &str) -> Option<serde_json::Value> {
        self.refs.get(id).map(|tensor| {
            serde_json::json!({
                "tensor_id": id,
                "shape": tensor.shape,
                "dtype": tensor.dtype.name(),
                "device": tensor.device_name(),
                "backend": "rust",
            })
        })
    }

    #[cfg(feature = "gpu")]
    pub fn handles_created(&self) -> u64 {
        self.next_id - 1
    }

    /// Recomputed by the VM before dispatch, excluding non-tensor storage.
    pub fn set_managed_limit(&mut self, limit: Option<u64>) {
        self.managed_limit = limit;
    }

    /// Logical tensor payloads, including handles retained by autograd.
    pub fn managed_bytes(&self) -> u64 {
        self.managed_bytes
    }

    fn charge(tensor: &StoredTensor) -> u64 {
        (product(&tensor.shape) as u64)
            .saturating_mul(tensor.dtype.byte_width() as u64)
            .saturating_add(24 + tensor.shape.len() as u64 * 8)
    }

    #[doc(hidden)]
    pub fn scan_managed_bytes(&self) -> u64 {
        self.refs.values().map(Self::charge).sum()
    }

    fn retain_live(&mut self, live: impl Fn(&String) -> bool) {
        self.refs.retain(|id, tensor| {
            if live(id) {
                true
            } else {
                self.managed_bytes -= Self::charge(tensor);
                false
            }
        });
    }

    pub fn is_empty(&self) -> bool {
        self.refs.is_empty()
    }

    /// Extend the VM root set with the tape closure once. This avoids
    /// cloning the reachable set and scanning every retained node twice.
    pub fn collect_frame(&mut self, roots: &mut std::collections::HashSet<String>) {
        self.autograd.mark_reachable(roots);
        self.retain_live(|id| roots.contains(id));
    }

    pub fn collect(&mut self, roots: &std::collections::HashSet<String>) -> usize {
        // Keep the VM's borrowed roots separate from the autograd tape.
        let tape = self.autograd.live_tensor_ids();
        let before = self.refs.len();
        self.retain_live(|id| roots.contains(id) || tape.contains(id));
        before - self.refs.len()
    }

    pub fn resolve_io_path(&self, raw: &str, write: bool) -> Result<PathBuf> {
        if write && !self.filesystem_write {
            return Err(TensorCoreError::new(
                "TIO-001",
                "tensor.save requires filesystem_write capability",
            ));
        }
        if !write && !self.filesystem_read {
            return Err(TensorCoreError::new(
                "TIO-001",
                "tensor.load requires filesystem_read capability",
            ));
        }
        if raw.is_empty() || raw.contains('\\') {
            return Err(TensorCoreError::new("TIO-002", "unsafe Tensor path"));
        }
        let path = Path::new(raw);
        if path.is_absolute()
            || path.components().any(|part| {
                matches!(
                    part,
                    Component::ParentDir
                        | Component::CurDir
                        | Component::RootDir
                        | Component::Prefix(_)
                )
            })
        {
            return Err(TensorCoreError::new("TIO-002", "unsafe Tensor path"));
        }
        if path.extension().and_then(|value| value.to_str()) != Some("rstensor") {
            return Err(TensorCoreError::new(
                "TIO-002",
                "Tensor path must use .rstensor",
            ));
        }
        // Reject links (including dangling write targets) before creating parents.
        let mut target = self.resource_root.clone();
        for component in path.components() {
            target.push(component);
            match target.symlink_metadata() {
                Ok(m) => {
                    #[cfg(windows)]
                    let link = std::os::windows::fs::MetadataExt::file_attributes(&m) & 0x400 != 0;
                    #[cfg(not(windows))]
                    let link = m.is_symlink();
                    if link {
                        return Err(TensorCoreError::new(
                            "TIO-002",
                            "Tensor path contains a link",
                        ));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(_) => {
                    return Err(TensorCoreError::new(
                        "TIO-002",
                        "cannot inspect Tensor path",
                    ))
                }
            }
        }
        Ok(target)
    }

    pub fn check_artifact_size(&self, size: usize) -> Result<()> {
        if size > self.policy.max_artifact_bytes {
            Err(TensorCoreError::new(
                "TIO-003",
                "Tensor file exceeds resource policy",
            ))
        } else {
            Ok(())
        }
    }

    pub fn check_inline_size(&self, size: usize) -> Result<()> {
        if size > self.policy.inline_elements {
            Err(TensorCoreError::new(
                "TSF-020",
                "Tensor exceeds to_array policy",
            ))
        } else {
            Ok(())
        }
    }

    /// Check output policy before allocating an accelerator buffer.
    pub fn check_output_shape(&self, shape: &[usize], dtype: Dtype) -> Result<()> {
        validate_shape(shape, dtype, &self.policy)?;
        if let Some(limit) = self.managed_limit {
            let bytes = (product(shape) as u64).saturating_mul(dtype.byte_width() as u64);
            if self
                .managed_bytes()
                .saturating_add(bytes)
                .saturating_add(24 + shape.len() as u64 * 8)
                > limit
            {
                return Err(TensorCoreError::new(
                    "RT-BUDGET-003",
                    "Tensor exceeds remaining max_managed_bytes",
                ));
            }
        }
        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<&TensorData> {
        self.entry(id)?.host()
    }

    pub fn entry(&self, id: &str) -> Result<&StoredTensor> {
        self.refs
            .get(id)
            .ok_or_else(|| TensorCoreError::new("TSF-001", format!("unknown Tensor handle: {id}")))
    }

    /// Validate each file before exposing its identity for device reuse.
    pub fn insert_file(&mut self, bytes: &[u8]) -> Result<String> {
        let (t, _checksum) = crate::io::decode_verified(bytes)?;
        let id = self.insert(t.shape, t.dtype, t.data)?;
        #[cfg(feature = "gpu")]
        if t.dtype == Dtype::F32 && self.numeric_mode == NumericMode::NativeFast {
            self.refs.get_mut(&id).unwrap().checksum = Some(_checksum);
        }
        Ok(id)
    }

    /// Validates shape/dtype/finiteness and stores a fresh Tensor,
    /// returning its handle id (`tensor_%04d`, matching the Python side's
    /// counter format).
    pub fn insert(&mut self, shape: Vec<usize>, dtype: Dtype, data: Vec<f64>) -> Result<String> {
        if self.refs.len() >= self.policy.max_live_tensors {
            return Err(TensorCoreError::new(
                "TSF-013",
                "maximum live Tensor count exceeded",
            ));
        }
        self.check_output_shape(&shape, dtype)?;
        if data.len() != product(&shape) {
            return Err(TensorCoreError::new(
                "TSF-009",
                "Tensor element count does not match shape",
            ));
        }
        // The caller transfers ownership, so conversion needs no second buffer.
        let mut data = data;
        if !matches!(
            (dtype, self.numeric_mode),
            (Dtype::F64, _) | (Dtype::F32, NumericMode::CompatReference)
        ) {
            for value in &mut data {
                *value = dtype.round_for_mode(*value, self.numeric_mode);
            }
        }
        validate_finite(&data)?;
        data.shrink_to_fit();
        Ok(self.register(StoredTensor {
            shape: shape.clone(),
            dtype,
            host: Ok(TensorData { shape, dtype, data }).into(),
            #[cfg(feature = "gpu")]
            checksum: None,
            #[cfg(feature = "gpu")]
            device: Default::default(),
            #[cfg(feature = "gpu")]
            packed: Default::default(),
        }))
    }

    fn register(&mut self, tensor: StoredTensor) -> String {
        let id = format!("tensor_{:04}", self.next_id);
        self.next_id += 1;
        self.managed_bytes += Self::charge(&tensor);
        self.refs.insert(id.clone(), tensor);
        id
    }

    #[cfg(feature = "gpu")]
    pub fn insert_device(
        &mut self,
        shape: Vec<usize>,
        dtype: Dtype,
        buffer: DeviceTensor,
        op: GradOp,
    ) -> Result<String> {
        self.insert_buffer(shape, dtype, buffer, Some(op))
    }

    #[cfg(feature = "gpu")]
    /// Retain original FP32 values for non-loader consumers. Only gathers
    /// may bind the packed buffer directly.
    pub fn insert_prefetched(
        &mut self,
        shape: Vec<usize>,
        data: Vec<f64>,
        buffer: DeviceTensor,
    ) -> Result<String> {
        self.check_output_shape(&shape, Dtype::F32)?;
        if self.refs.len() >= self.policy.max_live_tensors {
            return Err(TensorCoreError::new(
                "TSF-013",
                "maximum live Tensor count exceeded",
            ));
        }
        if data.len() != product(&shape)
            || buffer.len() != data.len()
            || !data.iter().all(|x| x.is_finite())
        {
            return Err(TensorCoreError::new("TSF-009", "invalid packed tensor"));
        }
        Ok(self.register(StoredTensor {
            shape: shape.clone(),
            dtype: Dtype::F32,
            checksum: None,
            device: Default::default(),
            packed: buffer.into(),
            host: Ok(TensorData {
                shape,
                dtype: Dtype::F32,
                data,
            })
            .into(),
        }))
    }
    #[cfg(feature = "gpu")]
    pub fn insert_buffer(
        &mut self,
        shape: Vec<usize>,
        dtype: Dtype,
        buffer: DeviceTensor,
        op: Option<GradOp>,
    ) -> Result<String> {
        self.check_output_shape(&shape, dtype)?;
        if self.refs.len() >= self.policy.max_live_tensors {
            return Err(TensorCoreError::new(
                "TSF-013",
                "maximum live Tensor count exceeded",
            ));
        }
        if buffer.len() != product(&shape) {
            return Err(TensorCoreError::new(
                "TSF-009",
                "Tensor element count does not match shape",
            ));
        }
        let record = match op {
            Some(op) if self.check_grad(dtype, buffer.len(), &op)? => Some(op),
            _ => None,
        };
        let id = self.register(StoredTensor {
            shape,
            dtype,
            host: Default::default(),
            checksum: None,
            device: buffer.into(),
            packed: Default::default(),
        });
        if let Some(op) = record {
            self.autograd.record(&id, op);
        }
        Ok(id)
    }

    /// `insert`, then tapes `op` if at least one of its inputs is
    /// grad-tracked (mirroring `_record_autograd`) -- only meaningful for
    /// f32/f64 outputs, like the Python side (a bool/int-dtype result
    /// can't carry a gradient).
    pub fn insert_with_grad(
        &mut self,
        shape: Vec<usize>,
        dtype: Dtype,
        data: Vec<f64>,
        op: GradOp,
    ) -> Result<String> {
        let should_record = self.check_grad(dtype, data.len(), &op)?;
        let id = self.insert(shape, dtype, data)?;
        if should_record {
            self.autograd.record(&id, op);
        }
        Ok(id)
    }
    fn check_grad(&self, dtype: Dtype, len: usize, op: &GradOp) -> Result<bool> {
        let should_record =
            matches!(dtype, Dtype::F32 | Dtype::F64) && self.autograd.would_record(op);
        if should_record && self.autograd.node_count() >= self.policy.max_autograd_nodes {
            return Err(TensorCoreError::new(
                "AD-005",
                "maximum autograd node count exceeded",
            ));
        }
        if should_record {
            let saved_bytes: usize = self
                .autograd
                .live_tensor_ids()
                .iter()
                .filter_map(|id| self.refs.get(id))
                .map(|tensor| product(&tensor.shape).saturating_mul(tensor.dtype.byte_width()))
                .sum::<usize>()
                .saturating_add(len.saturating_mul(dtype.byte_width()));
            if saved_bytes > self.policy.max_saved_tensor_bytes {
                return Err(TensorCoreError::new(
                    "AD-005",
                    "autograd saved Tensor policy exceeded",
                ));
            }
        }
        Ok(should_record)
    }
}

fn validate_shape(shape: &[usize], dtype: Dtype, policy: &TensorPolicy) -> Result<()> {
    if shape.is_empty() {
        return Ok(()); // rank-0 scalar Tensor
    }
    if shape.contains(&0) {
        return Err(TensorCoreError::new(
            "TSF-009",
            "Empty tensor is not allowed",
        ));
    }
    if shape.len() > policy.max_rank
        || shape
            .iter()
            .any(|dimension| *dimension > policy.max_shape_dimension)
    {
        return Err(TensorCoreError::new("TSF-003", "invalid Tensor shape"));
    }
    let size = shape
        .iter()
        .try_fold(1usize, |n, &d| n.checked_mul(d))
        .ok_or_else(|| TensorCoreError::new("TSF-003", "Tensor element count overflow"))?;
    if size > policy.max_elements
        || size.saturating_mul(dtype.byte_width()) > policy.max_tensor_bytes
    {
        return Err(TensorCoreError::new(
            "TSF-003",
            "Tensor shape exceeds resource policy",
        ));
    }
    Ok(())
}

fn validate_finite(data: &[f64]) -> Result<()> {
    for (index, value) in data.iter().enumerate() {
        if value.is_nan() || value.is_infinite() {
            return Err(TensorCoreError::new(
                "TSF-010",
                format!("Tensor contains a non-finite value at flattened index {index}"),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod memory_tests {
    use super::*;
    #[test]
    fn tensor_charge_tracks_both_collection_paths() {
        let mut store = TensorStore::default();
        let a = store.insert(vec![4], Dtype::F32, vec![0.; 4]).unwrap();
        store.insert(vec![2, 2], Dtype::F64, vec![0.; 4]).unwrap();
        assert_eq!(store.managed_bytes(), store.scan_managed_bytes());
        assert_eq!(store.managed_bytes(), 120);
        store.collect_frame(&mut [a].into_iter().collect());
        assert_eq!(store.managed_bytes(), 48);
        store.collect(&Default::default());
        assert_eq!(store.managed_bytes(), 0);
    }

    use std::collections::HashSet;

    #[test]
    fn collection_keeps_vm_roots_and_untracked_inputs_saved_by_autograd() {
        let mut store = TensorStore::new();
        let mut scalar = || store.insert(vec![], Dtype::F64, vec![1.0]).unwrap();
        let vm = scalar();
        let left = scalar();
        let right = scalar();
        let dead = scalar();
        store.autograd.requires_grad.insert(left.clone());
        let output = store
            .insert_with_grad(
                vec![],
                Dtype::F64,
                vec![1.0],
                GradOp::Broadcast2 {
                    name: "multiply".to_string(),
                    left: left.clone(),
                    right: right.clone(),
                },
            )
            .unwrap();
        let roots = HashSet::from([vm.clone(), left.clone()]);
        assert_eq!(store.collect(&roots), 1);
        assert_eq!(store.get(&dead).unwrap_err().code, "TSF-001");
        assert!(store.get(&vm).is_ok());
        assert_eq!(store.collect(&HashSet::new()), 1);
        assert!(store.get(&vm).is_err());
        for id in [left, right, output] {
            assert!(store.get(&id).is_ok());
        }
    }

    #[test]
    fn owned_buffer_preserves_conversion_and_error_semantics() {
        for mode in [NumericMode::CompatReference, NumericMode::NativeFast] {
            let mut store = TensorStore::with_numeric_mode(mode);
            for dtype in [Dtype::F64, Dtype::F32, Dtype::I32, Dtype::I64, Dtype::Bool] {
                let values = vec![-0.0, 1.00000001, -3.7];
                let ptr = values.as_ptr();
                let expected: Vec<_> = values
                    .iter()
                    .map(|&x| dtype.round_for_mode(x, mode).to_bits())
                    .collect();
                let id = store.insert(vec![3], dtype, values).unwrap();
                let saved = &store.get(&id).unwrap().data;
                assert_eq!(saved.as_ptr(), ptr);
                assert_eq!(
                    saved.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                    expected
                );
            }
            assert_eq!(
                store
                    .insert(vec![2], Dtype::F64, vec![1.0])
                    .unwrap_err()
                    .code,
                "TSF-009"
            );
            assert_eq!(
                store
                    .insert(vec![1], Dtype::F64, vec![f64::NAN])
                    .unwrap_err()
                    .code,
                "TSF-010"
            );
        }
    }
}
