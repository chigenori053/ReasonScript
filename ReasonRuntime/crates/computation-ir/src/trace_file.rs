//! A request owns one unpublished JSON Lines file. Never expose a completed
//! path until execution and response-size preflight have both succeeded.
use super::{RuntimeError, Vm};
use crate::causal::{disk_graph::DiskGraph, CausalMode, CausalObservation, CausalTrace};
use crate::causal_bridge::{CausalBridgeProjection, CausalObservationSource};
use crate::state_causality::StateCausalityTrace;
use serde::Deserialize;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

fn io_error(error: std::io::Error) -> RuntimeError {
    RuntimeError::new("TRACE-IO-001", format!("trace file: {error}"))
}

#[derive(Serialize)]
struct Record<'a, T> {
    sequence: u64,
    category: &'a str,
    event: &'a T,
}

pub struct TraceFile {
    pub(super) history: super::checkpoint::History,
    file: File,
    staging: PathBuf,
    target: PathBuf,
    path: String,
    hash: Sha256,
    bytes: u64,
    events: u64,
    pub(super) released: usize,
    all: bool,
    pub(crate) graph: Option<DiskGraph>,
    graph_bytes: Option<u64>,
    max_file_bytes: Option<u64>,
    tensor: usize,
    complex: usize,
}

impl TraceFile {
    fn create(root: &Path, path: &str) -> Result<Self, RuntimeError> {
        let invalid = || {
            RuntimeError::new(
                "TRACE-PATH-001",
                "expected a relative trace path inside the resource root",
            )
        };
        if path.split('/').any(|part| matches!(part, "" | "." | ".."))
            || path.contains(['\\', ':', '\0'])
        {
            return Err(invalid());
        }
        let root = root.canonicalize().map_err(io_error)?;
        let requested = root.join(path);
        let parent = requested
            .parent()
            .ok_or_else(invalid)?
            .canonicalize()
            .map_err(io_error)?;
        if !parent.starts_with(&root) {
            return Err(invalid());
        }
        let name = requested
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(invalid)?;
        let target = parent.join(name);
        if fs::symlink_metadata(&target).is_ok() {
            return Err(RuntimeError::new(
                "TRACE-IO-001",
                "trace destination already exists",
            ));
        }
        let staging = parent.join(format!("{name}.partial"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&staging).map_err(io_error)?;
        Ok(Self {
            history: Default::default(),
            file,
            staging,
            target,
            path: path.into(),
            hash: Sha256::new(),
            bytes: 0,
            events: 0,
            released: 0,
            all: false,
            graph: None,
            graph_bytes: None,
            max_file_bytes: None,
            tensor: 0,
            complex: 0,
        })
    }

    pub(crate) fn append<T: Serialize>(
        &mut self,
        category: &str,
        event: &T,
        size: usize,
    ) -> Result<(), RuntimeError> {
        let mut line = serde_json::to_vec(&Record {
            sequence: self.events + 1,
            category,
            event,
        })
        .map_err(|e| RuntimeError::new("TRACE-IO-001", e.to_string()))?;
        line.push(b'\n');
        if self
            .max_file_bytes
            .is_some_and(|max| line.len() as u64 > max.saturating_sub(self.bytes))
        {
            return Err(RuntimeError::new(
                "TRACE-BUDGET-002",
                "trace exceeds max_file_bytes",
            ));
        }
        self.file.write_all(&line).map_err(io_error)?;
        if !category.contains('.') {
            self.history.push(|| {
                super::checkpoint::Action::Event(
                    category.into(),
                    serde_json::to_value(event).unwrap(),
                    size,
                )
            });
        }
        self.hash.update(&line);
        self.events += 1;
        self.bytes += line.len() as u64;
        self.released += size;
        match category {
            "tensor_trace" => self.tensor += 1,
            "complex_trace" => self.complex += 1,
            _ => {}
        }
        Ok(())
    }

    pub fn metadata(&self) -> Value {
        let mut info = json!({"schema":if self.all {"reasonscript-trace-jsonl/2.0"} else {"reasonscript-trace-jsonl/1.0"},"path":self.path,
            "events":self.events,"bytes":self.bytes,"sha256":format!("{:x}",self.hash.clone().finalize())});
        if let Some(bytes) = self.graph_bytes {
            info["graph"] = json!({"storage":"disk","bytes":bytes,"cache_bytes":crate::causal::disk_graph::CACHE_BYTES});
        }
        info
    }

    // A program may itself write files. Do not publish or remove a
    // replacement for the staging file we originally opened.
    fn owns_staging(&self) -> bool {
        let Ok(current) = fs::symlink_metadata(&self.staging) else {
            return false;
        };
        if !current.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            return self
                .file
                .metadata()
                .is_ok_and(|m| m.dev() == current.dev() && m.ino() == current.ino());
        }
        #[cfg(not(unix))]
        {
            true
        }
    }

    pub fn publish(self) -> Result<(), RuntimeError> {
        // Linking within the same directory is atomic and cannot overwrite a
        // destination created by another writer during execution.
        if !self.owns_staging() || self.file.metadata().map_err(io_error)?.len() != self.bytes {
            return Err(RuntimeError::new(
                "TRACE-IO-001",
                "trace staging file changed",
            ));
        }
        fs::hard_link(&self.staging, &self.target).map_err(io_error)
    }
}

impl Drop for TraceFile {
    fn drop(&mut self) {
        if self.owns_staging() {
            let _ = fs::remove_file(&self.staging);
        }
    }
}

impl Vm<'_> {
    pub fn start_trace_file(&mut self, path: &str) -> Result<(), RuntimeError> {
        if !self.filesystem_write {
            return Err(RuntimeError::new(
                "TRACE-PERM-001",
                "trace output requires filesystem_write (--allow-write)",
            ));
        }
        if !self.trace_enabled || self.trace_file.get_mut().is_some() {
            return Err(RuntimeError::new(
                "RTH-PROTO-004",
                "trace output requires an active trace mode and one destination",
            ));
        }
        *self.trace_file.get_mut() = Some(TraceFile::create(&self.resource_root, path)?);
        Ok(())
    }

    pub fn set_trace_file_limit(&mut self, bytes: u64) -> Result<(), RuntimeError> {
        let file = self.trace_file.get_mut().as_mut().ok_or_else(|| {
            RuntimeError::new("RTH-PROTO-004", "max_file_bytes requires trace.output")
        })?;
        file.max_file_bytes = Some(bytes);
        Ok(())
    }

    pub fn stream_reasoning(
        &mut self,
        source: CausalObservationSource,
        mode: CausalMode,
    ) -> Result<(), RuntimeError> {
        let Some(file) = self.trace_file.get_mut().as_mut() else {
            return Err(RuntimeError::new(
                "RTH-PROTO-004",
                "trace.scope=all requires trace.output",
            ));
        };
        file.all = true;
        self.reason_structure.get_mut().enable_journal(source, mode);
        Ok(())
    }

    pub fn start_disk_graph(&mut self, limit: Option<u64>) -> Result<(), RuntimeError> {
        let Some(file) = self.trace_file.get_mut().as_mut().filter(|f| f.all) else {
            return Err(RuntimeError::new(
                "RTH-PROTO-004",
                "disk graph requires trace.output and scope=all",
            ));
        };
        file.graph = Some(DiskGraph::create(file.target.parent().unwrap(), limit)?);
        Ok(())
    }

    /// External observations are already in the request. Decode one row at
    /// a time, after native rows, to preserve first-wins merge semantics.
    pub fn finish_disk_graph(
        &mut self,
        bridge: &mut CausalBridgeProjection,
        external: &[Value],
        config: &crate::causal::CausalConfig,
        state: &[crate::causal::CausalRelation],
        suppress: bool,
    ) -> Result<CausalTrace, RuntimeError> {
        let file = self
            .trace_file
            .get_mut()
            .as_mut()
            .ok_or_else(|| RuntimeError::new("RTH-PROTO-004", "missing trace file"))?;
        let mut graph = file
            .graph
            .take()
            .ok_or_else(|| RuntimeError::new("RTH-PROTO-004", "missing disk graph"))?;
        let control = &self.budget.control;
        graph.arm(control);
        let result = (|| {
            if bridge.source != CausalObservationSource::Native {
                for value in external {
                    let observation = CausalObservation::deserialize(value)
                        .map_err(|e| RuntimeError::new("CAUSAL-001", e.to_string()))?;
                    if graph.observe(
                        &observation,
                        bridge.source == CausalObservationSource::Merge,
                    )? {
                        file.append("causal_bridge.observations", &observation, 0)?;
                    }
                }
            }
            graph.finish(
                bridge,
                config,
                state,
                file,
                suppress || file.max_file_bytes.is_some(),
            )
        })();
        control.check()?;
        let trace = result?;
        file.graph_bytes = Some(graph.bytes()?);
        Ok(trace)
    }

    pub(super) fn flush_reasoning(&self) -> Result<(), RuntimeError> {
        if let Some(file) = self.trace_file.borrow_mut().as_mut().filter(|f| f.all) {
            self.budget.control.check()?;
            if let Some(graph) = &mut file.graph {
                graph.arm(&self.budget.control);
            }
            file.history.push(|| super::checkpoint::Action::Flush);
            let result = self.reason_structure.borrow_mut().flush_journal(file);
            self.budget.control.check()?;
            result?;
        }
        Ok(())
    }

    pub fn take_native_projection(&mut self) -> CausalBridgeProjection {
        self.reason_structure
            .get_mut()
            .take_projection()
            .unwrap_or_else(|| self.causal_bridge(CausalObservationSource::Native))
    }

    pub fn evaluate_causal_trace(
        &mut self,
        bridge: &CausalBridgeProjection,
        config: &crate::causal::CausalConfig,
        extend_state: bool,
    ) -> Result<CausalTrace, RuntimeError> {
        if let Some(file) = self
            .trace_file
            .get_mut()
            .as_mut()
            .filter(|f| f.all && !extend_state && config.mode != CausalMode::Off)
        {
            if let Some(trace) = crate::causal::stream_temporal(&bridge.observations, |row| {
                self.budget.control.check()?;
                file.append("causal_trace.relations", row, 0)
            })? {
                return Ok(trace);
            }
        }
        Ok(crate::causal::evaluate(&bridge.observations, config))
    }

    /// Flush only after merge, counterfactual evaluation, global ordering
    /// and final relation numbering. Do not build a second JSON graph.
    pub fn write_causal_records(
        &mut self,
        bridge: &mut CausalBridgeProjection,
        trace: &mut CausalTrace,
        state: &mut StateCausalityTrace,
        suppress_timing: bool,
    ) -> Result<(), RuntimeError> {
        let Some(file) = self.trace_file.get_mut().as_mut().filter(|f| f.all) else {
            return Ok(());
        };
        if suppress_timing || file.max_file_bytes.is_some() {
            for row in &mut trace.counterfactuals {
                row.runtime_ns = 0;
            }
        }
        fn drain<T: Serialize>(
            file: &mut TraceFile,
            control: &super::ExecutionControl,
            category: &str,
            rows: &mut Vec<T>,
        ) -> Result<(), RuntimeError> {
            for row in std::mem::take(rows) {
                control.check()?;
                file.append(category, &row, 0)?;
            }
            Ok(())
        }
        let control = &self.budget.control;
        drain(
            file,
            control,
            "causal_bridge.observations",
            &mut bridge.observations,
        )?;
        drain(
            file,
            control,
            "causal_trace.relations",
            &mut trace.relations,
        )?;
        drain(
            file,
            control,
            "causal_trace.counterfactuals",
            &mut trace.counterfactuals,
        )?;
        drain(
            file,
            control,
            "state_causality.transitions",
            &mut state.transitions,
        )?;
        drain(
            file,
            control,
            "state_causality.relations",
            &mut state.relations,
        )
    }

    pub fn finish_trace_file(&mut self) -> Result<Option<TraceFile>, RuntimeError> {
        let Some(mut stream) = self.trace_file.get_mut().take() else {
            return Ok(None);
        };
        for sample in self.sampled_tail.get_mut().drain(..).flatten() {
            self.budget.control.check()?;
            stream.append("loop_trace", &sample.event, sample.bytes)?;
        }
        stream.file.sync_all().map_err(io_error)?;
        self.budget.control.check()?;
        Ok(Some(stream))
    }

    pub(super) fn next_tensor(&self) -> usize {
        self.trace_file
            .borrow()
            .as_ref()
            .map_or_else(|| self.tensor_trace.borrow().len(), |s| s.tensor)
            + 1
    }

    pub(super) fn next_complex(&self) -> usize {
        self.trace_file
            .borrow()
            .as_ref()
            .map_or_else(|| self.complex_trace.borrow().len(), |s| s.complex)
            + 1
    }

    /// True requests in-memory retention. File events go straight to disk,
    /// including semantic evidence before any in-memory interning.
    pub(super) fn retain_inline(
        &self,
        category: &str,
        event: &Value,
    ) -> Result<bool, RuntimeError> {
        let Some(size) = self.reserve_trace(event) else {
            return Ok(false);
        };
        if let Some(stream) = self.trace_file.borrow_mut().as_mut() {
            self.budget.control.check()?;
            stream.append(category, event, size)?;
            return Ok(false);
        }
        Ok(true)
    }
}
