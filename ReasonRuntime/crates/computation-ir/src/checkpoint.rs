//! Checkpoints are private to a compatible runtime and trusted resource root.
//! Every VM frame can suspend. Rust futures never cross this boundary.
//! A streaming projection log reconstructs Evidence IDs and disk graph indexes
//! without evaluating a single IR instruction or replaying application I/O.
use super::*;
use crate::reason_structure::{ExecutableHandle, ExecutableKind, ReasonUnitSource, TerminalStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, Write};
use tempfile::NamedTempFile;
#[path = "checkpoint_values.rs"]
mod values;

#[path = "checkpoint_delta.rs"]
mod delta;
#[path = "checkpoint_events.rs"]
mod events;
const DICTIONARY_FORMAT: &str = "reasonscript-checkpoint/8.0";
const AUTO_FORMAT: &str = "reasonscript-checkpoint/7.0";
const CHANGE_FORMAT: &str = "reasonscript-checkpoint/6.0";
const ROW_FORMAT: &str = "reasonscript-checkpoint/5.0";
const INCREMENTAL_FORMAT: &str = "reasonscript-checkpoint/4.0";
const SHARED_FORMAT: &str = "reasonscript-checkpoint/3.0";
const STACK_FORMAT: &str = "reasonscript-checkpoint/2.0";
// Keep the original request fingerprint domain for version 1 readers' files.
const FORMAT: &str = "reasonscript-checkpoint/1.0";
fn invalid(message: &str) -> RuntimeError {
    RuntimeError::new("RT-CHECKPOINT-001", message)
}
fn io_error(error: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::new("RT-CHECKPOINT-002", format!("checkpoint: {error}"))
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Action {
    Begin(ExecutableKind, ReasonUnitSource, String, Json, Json),
    Finish(TerminalStatus, Json, Option<String>, Json),
    Relation(String, String, String),
    Record(String, Json, Json),
    Intern(Json),
    Event(String, Json, usize),
    Flush,
}
#[derive(Clone, Default)]
pub(crate) struct History(Option<Rc<RefCell<Spool>>>);
struct Spool {
    replaying: bool,
    writer: BufWriter<NamedTempFile>,
    error: Option<RuntimeError>,
}
impl Spool {
    fn line(&mut self, value: &impl Serialize) -> Result<(), RuntimeError> {
        serde_json::to_writer(&mut self.writer, value).map_err(io_error)?;
        self.writer.write_all(b"\n").map_err(io_error)
    }
}
impl History {
    pub(crate) fn push(&self, make: impl FnOnce() -> Action) {
        if let Some(s) = &self.0 {
            let mut s = s.borrow_mut();
            if !s.replaying && s.error.is_none() {
                s.error = s.line(&make()).err();
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    output: Option<String>,
    resume: Option<String>,
    after_steps: Option<u64>,
    #[serde(default)]
    incremental: bool,
}
pub(super) struct Session {
    fingerprint: String,
    input: Option<(String, File)>,
    incremental: bool,
    parent: Option<delta::Base>,
    output: Option<(String, PathBuf)>,
    interval: Option<u64>,
    base: u64,
    pub index: usize,
    pub names: Vec<String>,
    restored: VecDeque<Restored>,
    live: Vec<Live>,
    paused: Option<Json>,
}
// Preorder expression frontier. None denotes an open evaluation. Finished
// subtrees collapse into one shared value, including calls with side effects.
type Frontier = Vec<Option<Value>>;
struct Restored(Position, Bindings, Frontier);
#[derive(Default)]
struct Live {
    function: String,
    block: usize,
    instruction: usize,
    visits: Vec<u64>,
    frontier: Frontier,
    replay: VecDeque<Option<Value>>,
    continuing: bool,
    shadow: Vec<(String, Option<Value>)>,
}
#[derive(Serialize, Deserialize)]
struct Caller {
    position: Position,
    locals: Vec<(String, usize)>,
    frontier: Vec<Option<usize>>,
}
type Bindings = Vec<(String, Value)>;
#[derive(Serialize, Deserialize)]
pub(super) struct Position {
    function: String,
    pub block: usize,
    pub instruction: usize,
    pub visits: Vec<u64>,
    pub frame_id: u64,
    pub trace: Option<TraceState>,
}
#[derive(Serialize, Deserialize, PartialEq)]
struct ExecutionProfile {
    device: String,
    settings: std::collections::BTreeMap<String, String>,
}

impl Vm<'_> {
    fn execution_profile(&self) -> ExecutionProfile {
        #[cfg(feature = "gpu")]
        let device = self.gpu.as_ref().map_or("cpu", crate::gpu::Session::policy);
        #[cfg(not(feature = "gpu"))]
        let device = "cpu";
        let mut settings = std::collections::BTreeMap::new();
        if let Ok(value) = std::env::var("REASONSCRIPT_MICROBATCH_BYTES") {
            settings.insert("MICROBATCH_BYTES".into(), value);
        }
        // Keep explicit GPU policy switches, never arbitrary environment data
        // or machine-local paths. Numeric mode is in the request fingerprint.
        if device != "cpu" {
            for key in [
                "MIXED",
                "ACTIVATIONS_F16",
                "STORAGE_F16",
                "SIMD",
                "AUTOTUNE",
                "COMPILE",
                "GRAPH",
                "PIPELINE",
                "ASYNC",
                "STEPS",
                "TIMING",
                "FUSE_DW",
                "BIND_CACHE",
                "CACHE_MIB",
                "DATASET_CACHE",
                "PACK_CACHE",
                "PREFETCH",
                "RESIDENT_REUSE",
                "SCHEDULE_CACHE",
            ] {
                if let Ok(value) = std::env::var(format!("REASONSCRIPT_GPU_{key}")) {
                    settings.insert(key.into(), value);
                }
            }
        }
        ExecutionProfile {
            device: device.into(),
            settings,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    // Older snapshots predate device-policy validation.
    #[serde(default)]
    execution_profile: Option<ExecutionProfile>,
    #[serde(default)]
    callers: Vec<Caller>,
    position: Position,
    index: usize,
    nodes: Vec<values::Node>,
    locals: Vec<(String, usize)>,
    results: Vec<(String, usize)>,
    steps: u64,
    #[serde(default)]
    expression_steps: u64,
    #[serde(default)]
    expression_peak: u64,
    #[serde(default)]
    gpu_usage: (u64, u64),
    peak: u64,
    peak_frames: usize,
    loop_frames: HashMap<String, Vec<(i64, Json)>>,
    console_events: Vec<crate::console_dispatch::ConsoleEvent>,
    sampled_tail: VecDeque<Option<Sample>>,
    loop_trace: Vec<Json>,
    tensor_trace: Vec<Json>,
    complex_trace: Vec<Json>,
    vision_trace: Vec<Json>,
    reasoning_trace: Vec<Json>,
    semantic_indices: Vec<usize>,
    trace_bytes: usize,
    shared_trace_bytes: usize,
    trace_suppressed: bool,
    trace_event_id: u64,
    semantic_steps: u64,
    vm_instruction_count: u64,
    branch_count: u64,
    loop_iterations: u64,
    builder_appends: u64,
    relation_rows_scanned: u64,
}

fn resolve(root: &Path, path: &str) -> Result<PathBuf, RuntimeError> {
    if path.contains(['\\', ':', '\0']) || path.split('/').any(|s| matches!(s, "" | "." | "..")) {
        return Err(invalid("expected relative checkpoint path"));
    }
    let root = root.canonicalize().map_err(io_error)?;
    let p = root.join(path);
    let parent = p
        .parent()
        .ok_or_else(|| invalid("invalid checkpoint path"))?
        .canonicalize()
        .map_err(io_error)?;
    if !parent.starts_with(&root) {
        return Err(invalid("checkpoint outside resource root"));
    }
    Ok(parent.join(
        p.file_name()
            .ok_or_else(|| invalid("invalid checkpoint name"))?,
    ))
}

// The final 32 bytes cover the header, every projection record and the VM state.
fn checksum(
    file: &mut File,
    len: u64,
    control: &ExecutionControl,
) -> Result<[u8; 32], RuntimeError> {
    file.rewind().map_err(io_error)?;
    let mut hash = Sha256::new();
    let mut reader = file.take(len);
    let mut buf = [0u8; 16384];
    loop {
        control.check()?;
        let n = reader.read(&mut buf).map_err(io_error)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hash.finalize().into())
}

impl Vm<'_> {
    fn checkpoint_format(&self) -> &'static str {
        if self.trace_config.dictionary_changes {
            DICTIONARY_FORMAT
        } else if self.trace_config.auto_changes {
            AUTO_FORMAT
        } else if self.trace_config.shared_changes {
            CHANGE_FORMAT
        } else if self.trace_config.row_checkpoints {
            ROW_FORMAT
        } else if self.trace_config.incremental_checkpoints {
            INCREMENTAL_FORMAT
        } else if self.trace_config.shared_checkpoints {
            SHARED_FORMAT
        } else {
            STACK_FORMAT
        }
    }

    pub fn configure_checkpoint(
        &mut self,
        request: &Json,
        program: &Program,
    ) -> Result<(), RuntimeError> {
        let Some(config) = request.pointer("/context/checkpoint") else {
            return Ok(());
        };
        let Config {
            output,
            resume,
            after_steps,
            incremental,
        } = serde_json::from_value(config.clone())
            .map_err(|_| invalid("invalid checkpoint configuration"))?;
        if incremental && (resume.is_none() || output.is_none()) {
            return Err(invalid("incremental requires resume and output"));
        }
        if (output.is_none() && (resume.is_none() || after_steps.is_some()))
            || after_steps == Some(0)
            || config
                .as_object()
                .is_none_or(|o| o.values().any(Json::is_null))
        {
            return Err(invalid(
                "checkpoint requires output or resume and a positive optional after_steps",
            ));
        }
        if (resume.is_some() && !self.filesystem_read)
            || (output.is_some() && !self.filesystem_write)
        {
            return Err(invalid(
                "checkpoint requires filesystem_read for resume and filesystem_write for output",
            ));
        }
        if !program.reason_object_bindings.is_empty() {
            return Err(invalid("Reason Object bindings cannot be checkpointed"));
        }
        let mut identity = request.clone();
        identity
            .as_object_mut()
            .unwrap()
            .retain(|k, _| k != "request_id");
        let context = identity["context"].as_object_mut().unwrap();
        context
            .retain(|k, _| !matches!(k.as_str(), "checkpoint" | "capabilities" | "report_limits"));
        let mut hash = Sha256::new();
        hash.update(format!(
            "{FORMAT}/{}/{:?}",
            env!("CARGO_PKG_VERSION"),
            self.tensors.borrow().numeric_mode()
        ));
        hash.update(serde_json::to_vec(&identity).map_err(io_error)?);
        let fingerprint = format!("{FORMAT} {:x}", hash.finalize());
        let input = resume
            .map(|path| delta::open(&self.resource_root, &path).map(|f| (path, f)))
            .transpose()?;
        let output = if let Some(path) = output {
            let p = resolve(&self.resource_root, &path)?;
            if fs::symlink_metadata(&p).is_ok()
                || request
                    .pointer("/context/trace/output")
                    .and_then(Json::as_str)
                    .is_some_and(|t| resolve(&self.resource_root, t).ok().as_ref() == Some(&p))
            {
                return Err(invalid("checkpoint destination occupied or reserved"));
            }
            let mut spool = Spool {
                replaying: false,
                writer: BufWriter::new(
                    NamedTempFile::new_in(p.parent().unwrap()).map_err(io_error)?,
                ),
                error: None,
            };
            writeln!(
                spool.writer,
                "{}",
                fingerprint.replace(FORMAT, self.checkpoint_format())
            )
            .map_err(io_error)?;
            let history = History(Some(Rc::new(RefCell::new(spool))));
            if let Some(file) = self.trace_file.get_mut() {
                file.history = history.clone();
            }
            self.reason_structure.get_mut().history = history;
            Some((path, p))
        } else {
            None
        };
        self.budget.checkpointing = true;
        *self.checkpoint.get_mut() = Some(Session {
            fingerprint,
            input,
            incremental,
            parent: None,
            output,
            interval: after_steps,
            base: 0,
            index: 0,
            names: vec![],
            restored: VecDeque::new(),
            live: Vec::new(),
            paused: None,
        });
        Ok(())
    }

    pub fn paused_checkpoint(&self) -> Option<Json> {
        self.checkpoint.borrow().as_ref()?.paused.clone()
    }
    pub fn publish_checkpoint(&mut self) -> Result<(), RuntimeError> {
        self.budget.control.check()?;
        let s = self
            .checkpoint
            .get_mut()
            .as_mut()
            .filter(|s| s.paused.is_some())
            .ok_or_else(|| invalid("no paused checkpoint"))?;
        if let Some(file) = self.trace_file.get_mut() {
            file.history = History::default();
        }
        let spool = self.reason_structure.get_mut().history.0.take().unwrap();
        let spool = Rc::try_unwrap(spool)
            .map_err(|_| invalid("checkpoint still in use"))?
            .into_inner();
        spool
            .writer
            .into_inner()
            .map_err(io_error)?
            .persist_noclobber(&s.output.as_ref().unwrap().1)
            .map_err(io_error)?;
        Ok(())
    }

    pub(super) fn intern_semantic(&self, value: &Json) -> usize {
        let mut rs = self.reason_structure.borrow_mut();
        rs.history.push(|| Action::Intern(value.clone()));
        rs.pool.intern(value)
    }
    fn project_action(
        &self,
        action: Action,
        stack: &mut Vec<ExecutableHandle>,
    ) -> Result<(), RuntimeError> {
        let bad = || invalid("invalid checkpoint projection");
        match action {
            Action::Begin(k, s, op, subject, input) => stack.push(
                self.reason_structure
                    .borrow_mut()
                    .begin_executable(k, s, &op, subject, input)
                    .ok_or_else(bad)?,
            ),
            Action::Finish(t, out, k, v) => self
                .reason_structure
                .borrow_mut()
                .finish_executable(Some(stack.pop().ok_or_else(bad)?), t, out, k.as_deref(), v)
                .map_err(|_| bad())?,
            Action::Relation(k, s, t) => self
                .reason_structure
                .borrow_mut()
                .record_reason_relation(&k, &s, &t)
                .map_err(|_| bad())?,
            Action::Record(k, s, v) => self.reason_structure.borrow_mut().record(&k, &s, &v),
            Action::Intern(v) => {
                self.intern_semantic(&v);
            }
            Action::Event(k, v, n) => self
                .trace_file
                .borrow_mut()
                .as_mut()
                .ok_or_else(bad)?
                .append(&k, &v, n)?,
            Action::Flush => self.flush_reasoning()?,
        }
        Ok(())
    }
    pub(super) fn restore_checkpoint(&self) -> Result<(usize, Bindings), RuntimeError> {
        let mut session = self.checkpoint.borrow_mut();
        let Some(s) = session.as_mut() else {
            return Ok((0, vec![]));
        };
        let Some((path, file)) = s.input.take() else {
            return Ok((0, vec![]));
        };
        let bad = || invalid("invalid checkpoint data");
        let mut snap = self.load_chain(s, path, file)?;
        if self.trace_config.auto_changes || self.trace_config.incremental_checkpoints {
            events::convert(
                &mut snap.loop_trace,
                &mut snap.sampled_tail,
                self.trace_config.auto_changes,
                true,
                &self.budget.control,
            )?;
        }
        if let Some(profile) = snap.execution_profile {
            if profile != self.execution_profile() {
                return Err(invalid("checkpoint execution profile mismatch: restore the original device policy, precision and optimization settings"));
            }
        }
        let nodes = values::decode(snap.nodes, &self.budget)?;
        let bindings = |rows: Vec<(String, usize)>| {
            rows.into_iter()
                .map(|(k, i)| Ok((k, nodes.get(i).cloned().ok_or_else(bad)?)))
                .collect::<Result<Bindings, RuntimeError>>()
        };
        let results = bindings(snap.results)?;
        s.names = results.iter().map(|(k, _)| k.clone()).collect();
        s.index = snap.index;
        if snap.callers.len() > self.max_call_depth as usize {
            return Err(bad());
        }
        for caller in snap.callers {
            let frontier = caller
                .frontier
                .into_iter()
                .map(|id| {
                    id.map(|i| nodes.get(i).cloned().ok_or_else(bad))
                        .transpose()
                })
                .collect::<Result<Frontier, _>>()?;
            if !frontier.iter().any(Option::is_none) {
                return Err(bad());
            }
            s.restored.push_back(Restored(
                caller.position,
                bindings(caller.locals)?,
                frontier,
            ));
        }
        s.restored
            .push_back(Restored(snap.position, bindings(snap.locals)?, vec![]));
        s.base = snap.steps;
        self.budget.used.set(snap.steps);
        self.budget.expression.used.set(snap.expression_steps);
        self.budget.expression.peak.set(snap.expression_peak);
        self.budget.restore_gpu(snap.gpu_usage.0, snap.gpu_usage.1);
        self.budget.peak.set(snap.peak);
        self.budget.peak_frames.set(snap.peak_frames);
        self.loop_frames.replace(snap.loop_frames);
        self.console_events.replace(snap.console_events);
        self.sampled_tail.replace(snap.sampled_tail);
        self.loop_trace.replace(snap.loop_trace);
        self.tensor_trace.replace(snap.tensor_trace);
        self.complex_trace.replace(snap.complex_trace);
        self.vision_trace.replace(snap.vision_trace);
        self.reasoning_trace.replace(snap.reasoning_trace);
        self.semantic_indices.replace(snap.semantic_indices);
        self.trace_bytes.set(snap.trace_bytes);
        self.shared_trace_bytes.set(snap.shared_trace_bytes);
        self.trace_suppressed.set(snap.trace_suppressed);
        self.trace_event_id.set(snap.trace_event_id);
        self.semantic_steps.set(snap.semantic_steps);
        self.vm_instruction_count.set(snap.vm_instruction_count);
        self.branch_count.set(snap.branch_count);
        self.loop_iterations.set(snap.loop_iterations);
        self.builder_appends.set(snap.builder_appends);
        self.relation_rows_scanned.set(snap.relation_rows_scanned);
        self.budget.control.check()?;
        Ok((s.index, results))
    }
    pub(super) fn restore_frame(
        &self,
        p: &PreparedFunction,
        env: &Env,
    ) -> Result<Option<Position>, RuntimeError> {
        let mut session = self.checkpoint.borrow_mut();
        let s = session.as_mut().unwrap();
        let mut live = Live {
            function: p.function.id.clone(),
            visits: vec![0; p.function.blocks.len()],
            ..Live::default()
        };
        let Some(Restored(pos, locals, frontier)) = s.restored.pop_front() else {
            s.live.push(live);
            return Ok(None);
        };
        live.visits.clone_from(&pos.visits);
        live.continuing = !frontier.is_empty();
        live.replay = frontier.into();
        s.live.push(live);
        if pos.function != p.function.id
            || pos.visits.len() != p.function.blocks.len()
            || p.function
                .blocks
                .get(pos.block)
                .is_none_or(|b| pos.instruction > b.instructions.len())
        {
            return Err(invalid("invalid checkpoint cursor"));
        }
        let mut frame = Frame::new(p.layout.clone());
        for (k, v) in locals {
            frame.insert(&k, v);
        }
        env.replace(frame);
        Ok(Some(pos))
    }
    pub(super) fn discard_frames(&self, depth: usize) {
        self.checkpoint
            .borrow_mut()
            .as_mut()
            .unwrap()
            .live
            .truncate(depth);
    }
    pub(super) fn shadow_bindings(&self, depth: u32, shadow: Vec<(String, Option<Value>)>) {
        self.checkpoint.borrow_mut().as_mut().unwrap().live[depth as usize].shadow = shadow;
    }
    // Both completed values and open ancestors were charged in the
    // original process. Only newly entered nodes consume additional steps.
    pub(super) fn enter_expression(&self, depth: u32) -> (Option<usize>, Option<Value>, bool) {
        let mut session = self.checkpoint.borrow_mut();
        let frame = &mut session.as_mut().unwrap().live[depth as usize];
        let mark = frame.frontier.len();
        let entry = frame.replay.pop_front();
        let replay = entry.is_some();
        let completed = entry.flatten();
        frame.frontier.push(completed.clone());
        (Some(mark), completed, replay)
    }
    pub(super) fn complete_expression(&self, depth: u32, mark: usize, value: &Value) {
        let mut session = self.checkpoint.borrow_mut();
        let frame = &mut session.as_mut().unwrap().live[depth as usize];
        frame.frontier.truncate(mark);
        frame.frontier.push(Some(value.clone()));
    }
    // Return true only for an already charged caller instruction. Rebuild
    // its continuation before considering a new pause at the leaf.
    pub(super) fn pause_at(
        &self,
        block: usize,
        instruction: usize,
        visits: &[u64],
    ) -> Result<bool, RuntimeError> {
        let mut session = self.checkpoint.borrow_mut();
        let s = session.as_mut().unwrap();
        let frame = s.live.last_mut().unwrap();
        frame.block = block;
        frame.instruction = instruction;
        frame.visits[block] = visits[block];
        frame.frontier.clear();
        if std::mem::take(&mut frame.continuing) {
            return Ok(true);
        }
        let Some((path, _)) = &s.output else {
            return Ok(false);
        };
        let steps = self.budget.used.get();
        let control = &self.budget.control;
        if !s.interval.is_some_and(|n| steps - s.base >= n)
            && !control
                .token
                .as_ref()
                .is_some_and(|t| t.1.load(Ordering::Relaxed))
        {
            return Ok(false);
        }
        control.check()?;
        #[cfg(feature = "gpu")]
        if let Some(gpu) = self.gpu.as_ref().filter(|_| self.budget.gpu.enabled()) {
            gpu.flush()?;
            self.budget.check_gpu()?;
        }
        if !self.tensor_metadata().is_empty() {
            return Err(invalid("live tensors cannot be checkpointed"));
        }
        let mut encoder = values::Encoder::default();
        let mut callers = Vec::with_capacity(s.live.len());
        let mut traces = self.trace_states.borrow_mut();
        for (depth, (live, env)) in s
            .live
            .iter()
            .zip(self.active_frames.borrow().iter())
            .enumerate()
        {
            // Guard pattern bindings are installed again by the match walker.
            let mut frame = env.borrow().clone();
            for (name, old) in &live.shadow {
                if let Some(v) = old {
                    frame.insert(name, v.clone());
                } else {
                    frame.remove(name);
                }
            }
            let locals = frame
                .iter()
                .map(|(k, v)| Ok((k.to_owned(), encoder.add(v)?)))
                .collect::<Result<_, RuntimeError>>()?;
            let frontier = live
                .frontier
                .iter()
                .map(|x| x.as_ref().map(|v| encoder.add(v)).transpose())
                .collect::<Result<_, _>>()?;
            let position = Position {
                function: live.function.clone(),
                block: live.block,
                instruction: live.instruction,
                visits: live.visits.clone(),
                trace: traces
                    .get_mut(depth)
                    .and_then(Option::take)
                    .map(|trace| trace.into_saved(self.trace_config.shared_checkpoints, control))
                    .transpose()?,
                frame_id: self.trace_frame_id.get(),
            };
            callers.push(Caller {
                position,
                locals,
                frontier,
            });
        }
        let Caller {
            position, locals, ..
        } = callers.pop().unwrap();
        let results = s
            .names
            .iter()
            .zip(self.active_calculations.borrow().iter())
            .map(|(k, v)| Ok((k.clone(), encoder.add(v)?)))
            .collect::<Result<_, RuntimeError>>()?;
        let mut loop_trace = self.loop_trace.take();
        let mut sampled_tail = self.sampled_tail.take();
        if self.trace_config.auto_changes || self.trace_config.incremental_checkpoints {
            events::convert(
                &mut loop_trace,
                &mut sampled_tail,
                self.trace_config.auto_changes,
                false,
                control,
            )?;
        }
        let snap = Snapshot {
            execution_profile: Some(self.execution_profile()),
            callers,
            position,
            index: s.index,
            nodes: encoder.nodes,
            locals,
            results,
            steps,
            expression_steps: self.budget.expression.used.get(),
            expression_peak: self.budget.expression.peak.get(),
            gpu_usage: self.budget.gpu_usage(),
            peak: self.budget.peak.get(),
            peak_frames: self.budget.peak_frames.get(),
            loop_frames: self.loop_frames.take(),
            console_events: self.console_events.take(),
            sampled_tail,
            loop_trace,
            tensor_trace: self.tensor_trace.take(),
            complex_trace: self.complex_trace.take(),
            vision_trace: self.vision_trace.take(),
            reasoning_trace: self.reasoning_trace.take(),
            semantic_indices: self.semantic_indices.take(),
            trace_bytes: self.trace_bytes.get(),
            shared_trace_bytes: self.shared_trace_bytes.get(),
            trace_suppressed: self.trace_suppressed.get(),
            trace_event_id: self.trace_event_id.get(),
            semantic_steps: self.semantic_steps.get(),
            vm_instruction_count: self.vm_instruction_count.get(),
            branch_count: self.branch_count.get(),
            loop_iterations: self.loop_iterations.get(),
            builder_appends: self.builder_appends.get(),
            relation_rows_scanned: self.relation_rows_scanned.get(),
        };
        let rs = self.reason_structure.borrow();
        let mut spool = rs.history.0.as_ref().unwrap().borrow_mut();
        if let Some(err) = spool.error.take() {
            return Err(err);
        }
        if let Some(base) = &s.parent {
            base.write(&mut spool, &snap, control)?;
        } else {
            spool.line(&("state", snap))?;
        }
        spool.writer.flush().map_err(io_error)?;
        let file = spool.writer.get_mut().as_file_mut();
        let elapsed = control.elapsed.get().saturating_add(
            control
                .started
                .get()
                .map_or(Duration::ZERO, |t| t.elapsed()),
        );
        file.write_all(&elapsed.as_secs().to_le_bytes())
            .map_err(io_error)?;
        file.write_all(&elapsed.subsec_nanos().to_le_bytes())
            .map_err(io_error)?;
        let len = file.stream_position().map_err(io_error)?;
        let digest = checksum(file, len, control)?;
        file.write_all(&digest).map_err(io_error)?;
        file.sync_all().map_err(io_error)?;
        control.check()?;
        let mut descriptor = json!({"schema":self.checkpoint_format(),"path":path,"steps":steps,"bytes":len+32,"frames":s.live.len(),"generation":0});
        if let Some(base) = &s.parent {
            descriptor["parent"] = base.path().into();
            descriptor["generation"] = base.generation.into();
        }
        s.paused = Some(descriptor);
        Err(RuntimeError::new("RT-PAUSED", "execution paused"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_charges_previously_elapsed_time() {
        let program = crate::decode(
            r#"{
            "schema":"reason-computation-ir/0.2", "calculations":["A"],
            "functions":[{"id":"A","parameters":[],"entry_block":"a","blocks":[
              {"id":"a","instructions":[],"terminator":{"kind":"jump","target":"b"}},
              {"id":"b","instructions":[],"terminator":{"kind":"result",
                 "value":{"op":"const","kind":"int","value":1}}}]}]
        }"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let vm = |config| {
            let mut vm = Vm::new(&program);
            vm.filesystem_read = true;
            vm.filesystem_write = true;
            vm.resource_root = dir.path().to_owned();
            vm.configure_execution_control(None, Some(Duration::from_secs(60)));
            vm.configure_checkpoint(&json!({"context":{"checkpoint":config}}), &program)
                .unwrap();
            vm
        };
        let mut first = vm(json!({"output":"saved","after_steps":1}));
        first.budget.control.elapsed.set(Duration::from_secs(50));
        assert_eq!(
            first.run_calculations(&program).unwrap_err().code,
            "RT-PAUSED"
        );
        first.publish_checkpoint().unwrap();
        let second = vm(json!({"resume":"saved"}));
        second.run_calculations(&program).unwrap();
        let control = &second.budget.control;
        assert!(control.elapsed.get() >= Duration::from_secs(50));
        control
            .started
            .set(Some(Instant::now() - Duration::from_secs(11)));
        assert_eq!(control.check().unwrap_err().code, "RT-DEADLINE-001");
    }
}
