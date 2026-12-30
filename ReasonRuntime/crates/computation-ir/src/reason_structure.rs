#[path = "reason_journal.rs"]
mod reason_journal;
use serde::Serialize;
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::io::{self, Write};

use crate::reasoning_state::{
    EvidenceRef, ReasoningStateMode, ReasoningStateTrace, RefResolver, RuRef,
    RuntimeReasoningState, StateEffect, StateUpdate,
};
use crate::state_causality::{StateCausality, StateCausalityMode, StateCausalityTrace};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ExecutableMode {
    #[default]
    Off,
    Count,
    Full,
}

impl ExecutableMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "count" => Some(Self::Count),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ReasonUnitSource {
    Runtime,
    LegacyReasoningEvent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ExecutableKind {
    Hypothesis,
    Verification,
    ConstraintDerivation,
    GoalEvaluation,
    TerminationCheck,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum TerminalStatus {
    Verified,
    Rejected,
    Completed,
}

#[derive(Clone, Debug)]
pub(crate) enum ExecutableHandle {
    Count {
        sequence: u64,
        kind: ExecutableKind,
        operation: Cow<'static, str>,
        subject: CanonicalFragment,
        input: CanonicalFragment,
    },
    Full(usize),
}

#[derive(Clone)]
struct RollingJsonArrayHash {
    hasher: Sha256,
    items: u64,
    updates: u64,
    bytes: u64,
}

impl Default for RollingJsonArrayHash {
    fn default() -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"[");
        Self {
            hasher,
            items: 0,
            updates: 1,
            bytes: 1,
        }
    }
}

impl RollingJsonArrayHash {
    fn write(&mut self, bytes: &[u8]) {
        self.hasher.update(bytes);
        self.updates += 1;
        self.bytes += bytes.len() as u64;
    }

    fn begin_item(&mut self) {
        if self.items > 0 {
            self.write(b",");
        }
        self.items += 1;
    }

    fn lifecycle(&mut self, kind: ExecutableKind, sequence: u64, transition: &str, revision: u64) {
        self.begin_item();
        self.write(b"[\"ru:");
        self.write(executable_kind_id(kind).as_bytes());
        self.write(b":");
        write_zero_padded_u64(self, sequence, 8);
        self.write(b"\",\"");
        write_json_string_content(self, transition);
        self.write(b"\",");
        write_u64(self, revision);
        self.write(b"]");
    }

    fn sequence(
        &mut self,
        kind: ExecutableKind,
        operation: &str,
        subject: &CanonicalFragment,
        input: &CanonicalFragment,
        terminal: TerminalStatus,
    ) {
        self.begin_item();
        self.write(b"[\"");
        write_json_string_content(self, executable_kind(kind));
        self.write(b"|");
        write_json_string_content(self, operation);
        self.write(b"|");
        write_json_string_bytes(self, subject.as_slice());
        self.write(b"|");
        write_json_string_bytes(self, input.as_slice());
        self.write(b"\",\"");
        self.write(executable_kind(kind).as_bytes());
        self.write(b"\",\"");
        self.write(terminal_status(terminal).as_bytes());
        self.write(b"\",");
        self.write(subject.as_slice());
        self.write(b"]");
    }

    fn finish(&self) -> String {
        let mut hasher = self.hasher.clone();
        hasher.update(b"]");
        format!("sha256:{:x}", hasher.finalize())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CanonicalFragment {
    inline: [u8; 128],
    len: usize,
    overflow: Option<Vec<u8>>,
    visits: u64,
}

impl CanonicalFragment {
    fn new(value: &serde_json::Value) -> Self {
        let mut fragment = Self {
            inline: [0; 128],
            len: 0,
            overflow: None,
            visits: 0,
        };
        write_canonical_fragment(&mut fragment, value);
        fragment
    }

    fn as_slice(&self) -> &[u8] {
        self.overflow.as_deref().unwrap_or(&self.inline[..self.len])
    }
}

impl Write for CanonicalFragment {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(overflow) = &mut self.overflow {
            overflow.extend_from_slice(bytes);
        } else if self.len + bytes.len() <= self.inline.len() {
            self.inline[self.len..self.len + bytes.len()].copy_from_slice(bytes);
            self.len += bytes.len();
        } else {
            let mut overflow = Vec::with_capacity((self.len + bytes.len()).next_power_of_two());
            overflow.extend_from_slice(&self.inline[..self.len]);
            overflow.extend_from_slice(bytes);
            self.overflow = Some(overflow);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_u64(hash: &mut RollingJsonArrayHash, value: u64) {
    let mut buffer = [0_u8; 20];
    let start = decimal_u64(value, &mut buffer);
    hash.write(&buffer[start..]);
}

fn write_zero_padded_u64(hash: &mut RollingJsonArrayHash, value: u64, width: usize) {
    let mut buffer = [0_u8; 20];
    let start = decimal_u64(value, &mut buffer);
    for _ in 0..width.saturating_sub(buffer.len() - start) {
        hash.write(b"0");
    }
    hash.write(&buffer[start..]);
}

fn decimal_u64(mut value: u64, buffer: &mut [u8; 20]) -> usize {
    let mut cursor = buffer.len();
    loop {
        cursor -= 1;
        buffer[cursor] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            return cursor;
        }
    }
}

fn write_json_string_content(hash: &mut RollingJsonArrayHash, value: &str) {
    write_json_string_bytes(hash, value.as_bytes());
}

fn write_json_string_bytes(hash: &mut RollingJsonArrayHash, bytes: &[u8]) {
    let mut start = 0;
    for (index, byte) in bytes.iter().copied().enumerate() {
        let escape = match byte {
            b'"' => Some(b"\\\"".as_slice()),
            b'\\' => Some(b"\\\\".as_slice()),
            b'\x08' => Some(b"\\b".as_slice()),
            b'\t' => Some(b"\\t".as_slice()),
            b'\n' => Some(b"\\n".as_slice()),
            b'\x0c' => Some(b"\\f".as_slice()),
            b'\r' => Some(b"\\r".as_slice()),
            0x00..=0x1f => None,
            _ => continue,
        };
        if start < index {
            hash.write(&bytes[start..index]);
        }
        if let Some(escape) = escape {
            hash.write(escape);
        } else {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            hash.write(&[
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[(byte >> 4) as usize],
                HEX[(byte & 15) as usize],
            ]);
        }
        start = index + 1;
    }
    if start < bytes.len() {
        hash.write(&bytes[start..]);
    }
}

fn write_canonical_fragment(writer: &mut CanonicalFragment, value: &serde_json::Value) {
    writer.visits += 1;
    match value {
        serde_json::Value::Null => writer.write_all(b"null").unwrap(),
        serde_json::Value::Bool(value) => writer
            .write_all(if *value { b"true" } else { b"false" })
            .unwrap(),
        serde_json::Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                write_i64_fragment(writer, value);
            } else if let Some(value) = value.as_u64() {
                write_u64_fragment(writer, value);
            } else {
                let mut buffer = ryu::Buffer::new();
                let encoded = buffer.format_finite(value.as_f64().unwrap()).as_bytes();
                if let Some(exponent) = encoded.iter().position(|byte| *byte == b'e') {
                    writer.write_all(&encoded[..=exponent]).unwrap();
                    if encoded.get(exponent + 1) != Some(&b'-') {
                        writer.write_all(b"+").unwrap();
                    }
                    writer.write_all(&encoded[exponent + 1..]).unwrap();
                } else {
                    writer.write_all(encoded).unwrap();
                }
            }
        }
        serde_json::Value::String(value) => write_json_string_fragment(writer, value),
        serde_json::Value::Array(values) => {
            writer.write_all(b"[").unwrap();
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    writer.write_all(b",").unwrap();
                }
                write_canonical_fragment(writer, value);
            }
            writer.write_all(b"]").unwrap();
        }
        serde_json::Value::Object(values) => {
            writer.write_all(b"{").unwrap();
            for (index, (key, value)) in values.iter().enumerate() {
                if index > 0 {
                    writer.write_all(b",").unwrap();
                }
                write_json_string_fragment(writer, key);
                writer.write_all(b":").unwrap();
                write_canonical_fragment(writer, value);
            }
            writer.write_all(b"}").unwrap();
        }
    }
}

fn write_i64_fragment(writer: &mut CanonicalFragment, value: i64) {
    if value < 0 {
        writer.write_all(b"-").unwrap();
    }
    write_u64_fragment(writer, value.unsigned_abs());
}

fn write_u64_fragment(writer: &mut CanonicalFragment, value: u64) {
    let mut buffer = [0_u8; 20];
    let start = decimal_u64(value, &mut buffer);
    writer.write_all(&buffer[start..]).unwrap();
}

fn write_json_string_fragment(writer: &mut CanonicalFragment, value: &str) {
    writer.write_all(b"\"").unwrap();
    let bytes = value.as_bytes();
    let mut start = 0;
    for (index, byte) in bytes.iter().copied().enumerate() {
        let escape = match byte {
            b'"' => Some(b"\\\"".as_slice()),
            b'\\' => Some(b"\\\\".as_slice()),
            b'\x08' => Some(b"\\b".as_slice()),
            b'\t' => Some(b"\\t".as_slice()),
            b'\n' => Some(b"\\n".as_slice()),
            b'\x0c' => Some(b"\\f".as_slice()),
            b'\r' => Some(b"\\r".as_slice()),
            0x00..=0x1f => None,
            _ => continue,
        };
        if start < index {
            writer.write_all(&bytes[start..index]).unwrap();
        }
        if let Some(escape) = escape {
            writer.write_all(escape).unwrap();
        } else {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            writer
                .write_all(&[
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    HEX[(byte >> 4) as usize],
                    HEX[(byte & 15) as usize],
                ])
                .unwrap();
        }
        start = index + 1;
    }
    if start < bytes.len() {
        writer.write_all(&bytes[start..]).unwrap();
    }
    writer.write_all(b"\"").unwrap();
}

#[derive(Debug)]
pub(crate) struct ExecutableReasonUnit {
    pub(crate) id: String,
    semantic_signature: String,
    operation: Cow<'static, str>,
    kind: ExecutableKind,
    pub(crate) source: ReasonUnitSource,
    subject: serde_json::Value,
    input: serde_json::Value,
    output: Option<usize>,
    evidence_refs: Vec<String>,
    status: &'static str,
    pub(crate) terminal_status: Option<TerminalStatus>,
    lifecycle_revision: u64,
    lifecycle: Vec<&'static str>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ReasonUnitMode {
    #[default]
    Off,
    Ru,
    Rus,
    RusWithState,
}

impl ReasonUnitMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "ru" => Some(Self::Ru),
            "rus" => Some(Self::Rus),
            "rus_with_state" => Some(Self::RusWithState),
            _ => None,
        }
    }

    fn has_execution_states(self) -> bool {
        self == Self::RusWithState
    }

    fn has_execution_bindings(self) -> bool {
        self == Self::RusWithState
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Ru => "ru",
            Self::Rus => "rus",
            Self::RusWithState => "rus_with_state",
        }
    }
}

/// Indices are assigned in first-use order. Compare wire bytes on a digest
/// match so key ordering, signed zero and hash collisions cannot merge values.
#[derive(Default)]
pub(crate) struct EvidencePool {
    pub(crate) values: Vec<Json>,
    by_digest: std::collections::HashMap<[u8; 32], Vec<usize>>,
    bytes: u64,
}

impl EvidencePool {
    pub(crate) fn intern(&mut self, value: &Json) -> usize {
        let wire = serde_json::to_vec(value).unwrap();
        let bucket = self
            .by_digest
            .entry(Sha256::digest(&wire).into())
            .or_default();
        for &id in bucket.iter() {
            if serde_json::to_vec(&self.values[id]).unwrap() == wire {
                return id;
            }
        }
        let id = self.values.len();
        bucket.push(id);
        self.values.push(value.clone());
        // Digest, index and deterministic slot cost, plus one encoded payload.
        self.bytes = self.bytes.saturating_add(72 + wire.len() as u64);
        id
    }

    pub(crate) fn view(&self, index: usize, compact: bool) -> Payload<'_> {
        if compact {
            Payload::Index(index)
        } else {
            Payload::Value(&self.values[index])
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Payload<'a> {
    Index(usize),
    Value(&'a Json),
}

#[derive(Serialize)]
pub(crate) struct Evidence {
    pub(crate) id: String,
    kind: String,
    subject: Json,
    value: usize,
    source_ru: String,
}

#[derive(Serialize)]
struct EvidenceView<'a> {
    id: &'a str,
    kind: &'a str,
    subject: &'a Json,
    value: Payload<'a>,
    source_ru: &'a str,
}

// Each journal batch appends immutable records. Include JSON array
// punctuation only for non-empty batches, exactly as the wire encoder does.
#[derive(Default)]
struct RowCost(std::cell::Cell<(usize, u64)>);
impl RowCost {
    fn bytes<T: Serialize>(&self, rows: &[T]) -> u64 {
        let (start, mut bytes) = self.0.get();
        for (i, row) in rows.iter().enumerate().skip(start) {
            bytes += crate::vm::managed_memory::encoded(row) + if i == 0 { 2 } else { 1 };
        }
        self.0.set((rows.len(), bytes));
        bytes
    }
}
#[derive(Default)]
struct Charges {
    evidence: RowCost,
    executable_evidence: RowCost,
    rows: [RowCost; 7],
    completed: std::cell::Cell<(usize, u64)>,
}
#[derive(Default)]
pub struct ReasonStructure {
    charges: Charges,
    pub(crate) history: crate::vm::checkpoint::History,
    journal: Option<Box<reason_journal::Journal>>,
    pub(crate) pool: EvidencePool,
    mode: ReasonUnitMode,
    units: Vec<serde_json::Value>,
    execution_states: Vec<serde_json::Value>,
    execution_bindings: Vec<serde_json::Value>,
    evidence: Vec<Evidence>,
    execution_relations: Vec<serde_json::Value>,
    executable_mode: ExecutableMode,
    executable_units: Vec<ExecutableReasonUnit>,
    executable_evidence: Vec<Evidence>,
    executable_relations: Vec<serde_json::Value>,
    executable_sequence: Vec<serde_json::Value>,
    executable_lifecycle: Vec<serde_json::Value>,
    executable_metrics: [u64; 21],
    executable_active: Vec<u64>,
    executable_sequence_hash: RollingJsonArrayHash,
    executable_lifecycle_hash: RollingJsonArrayHash,
    reasoning_state: RuntimeReasoningState,
    state_causality: StateCausality,
}

impl ReasonStructure {
    pub fn new(mode: ReasonUnitMode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }

    pub fn set_executable_mode(&mut self, mode: ExecutableMode) {
        self.executable_mode = mode;
    }

    pub fn set_reasoning_state_mode(&mut self, mode: ReasoningStateMode) {
        self.reasoning_state.set_mode(mode);
    }

    /// Enabling state causality also enables the reasoning state it projects,
    /// so configure the reasoning state first.
    pub fn set_state_causality_mode(&mut self, mode: StateCausalityMode) {
        self.state_causality.set_mode(mode);
        if mode.enabled() {
            self.reasoning_state
                .set_mode(ReasoningStateMode::Lightweight);
        }
    }

    pub(crate) fn reasoning_state_enabled(&self) -> bool {
        self.reasoning_state.enabled()
    }

    /// The only gateway through which reasoning state is mutated: the state
    /// diffs the update itself and the resulting transition is projected into
    /// state causality. Returns whether the state changed.
    pub(crate) fn apply_reasoning_state_update(
        &mut self,
        source_ru: Option<RuRef>,
        updates: &[StateUpdate],
        evidence: &[EvidenceRef],
    ) -> bool {
        if !self.reasoning_state.enabled() {
            self.reasoning_state.diagnose("RUS-005");
            return false;
        }
        let Some(transition) = self.reasoning_state.apply(source_ru, updates, evidence) else {
            return false;
        };
        self.state_causality.observe(transition);
        true
    }

    fn apply_state_effect(
        &mut self,
        source_ru: RuRef,
        effect: StateEffect,
        evidence: Option<EvidenceRef>,
    ) {
        let evidence = evidence.as_slice();
        match effect {
            StateEffect::Initialize(values) => {
                // Refusals are recorded as RUS diagnostics by the state itself.
                let _ = self.reasoning_state.initialize(&values);
            }
            StateEffect::Update1(updates) => {
                self.apply_reasoning_state_update(Some(source_ru), &updates, evidence);
            }
            StateEffect::Update2(updates) => {
                self.apply_reasoning_state_update(Some(source_ru), &updates, evidence);
            }
        }
    }

    pub fn reasoning_state_trace(&self) -> ReasoningStateTrace {
        debug_assert!(
            !self.state_causality.enabled()
                || RuntimeReasoningState::replay(
                    &self.reasoning_state.initial_state(),
                    self.state_causality.transitions()
                )
                .is_ok_and(|replayed| replayed.hash() == self.reasoning_state.hash()),
            "recorded transitions must replay to the final reasoning state"
        );
        self.reasoning_state.trace()
    }

    pub fn state_causality_trace(&self) -> StateCausalityTrace {
        self.state_causality
            .trace(self, self.reasoning_state.diagnostics())
    }

    pub(crate) fn executable_mode(&self) -> ExecutableMode {
        self.executable_mode
    }

    pub(crate) fn executable_causal_parts(
        &self,
    ) -> (&[ExecutableReasonUnit], &[Evidence], &[serde_json::Value]) {
        (
            &self.executable_units,
            &self.executable_evidence,
            &self.executable_relations,
        )
    }

    pub(crate) fn executable_ref(&self, handle: &Option<ExecutableHandle>) -> Option<String> {
        let ExecutableHandle::Full(index) = handle.as_ref()? else {
            return None;
        };
        self.executable_units
            .get(*index)
            .map(|unit| unit.id.clone())
    }

    pub(crate) fn evidence_ref_for_ru(&self, ru_ref: &str) -> Option<String> {
        self.executable_evidence
            .iter()
            .rev()
            .find_map(|evidence| (evidence.source_ru == ru_ref).then(|| evidence.id.clone()))
    }

    pub(crate) fn record_reason_relation(
        &mut self,
        kind: &str,
        source_ref: &str,
        target_ref: &str,
    ) -> Result<(), &'static str> {
        self.history.push(|| {
            crate::vm::checkpoint::Action::Relation(
                kind.into(),
                source_ref.into(),
                target_ref.into(),
            )
        });
        const KINDS: &[&str] = &[
            "PRODUCES", "REQUIRES", "ENABLES", "PREVENTS", "DERIVES", "VERIFIES", "REJECTS",
            "UPDATES",
        ];
        if !KINDS.contains(&kind) {
            return Err("CAUSAL-BRIDGE-005");
        }
        if self.executable_mode == ExecutableMode::Count {
            self.executable_metrics[17] += 1;
            return Ok(());
        }
        if self.executable_mode != ExecutableMode::Full {
            return Ok(());
        }
        self.executable_relations.push(serde_json::json!({
            "id": format!("relation:ru:{:08}", self.executable_metrics[17] + 1),
            "kind": kind,
            "source_ref": source_ref,
            "target_ref": target_ref,
        }));
        self.executable_metrics[17] += 1;
        Ok(())
    }

    pub(crate) fn begin_executable(
        &mut self,
        kind: ExecutableKind,
        source: ReasonUnitSource,
        operation: &str,
        subject: serde_json::Value,
        input: serde_json::Value,
    ) -> Option<ExecutableHandle> {
        if self.executable_mode == ExecutableMode::Off {
            return None;
        }
        self.history.push(|| {
            crate::vm::checkpoint::Action::Begin(
                kind,
                source,
                operation.into(),
                subject.clone(),
                input.clone(),
            )
        });
        let sequence = self.executable_metrics[0] + 1;
        self.executable_metrics[0] += 1; // created
        self.executable_metrics[1] += 1; // activated
        self.executable_metrics[6] += 2; // lifecycle transitions
        self.executable_metrics[8 + executable_kind_index(kind)] += 1;
        match source {
            ReasonUnitSource::Runtime => self.executable_metrics[13] += 1,
            ReasonUnitSource::LegacyReasoningEvent => self.executable_metrics[14] += 1,
        }
        if self.executable_mode == ExecutableMode::Count {
            let subject = CanonicalFragment::new(&subject);
            let input = CanonicalFragment::new(&input);
            self.executable_metrics[18] += subject.visits + input.visits;
            self.executable_lifecycle_hash
                .lifecycle(kind, sequence, "CREATED", 0);
            self.executable_lifecycle_hash
                .lifecycle(kind, sequence, "ACTIVE", 1);
            self.executable_active.push(sequence);
            return Some(ExecutableHandle::Count {
                sequence,
                kind,
                operation: executable_operation(operation),
                subject,
                input,
            });
        }
        let semantic_signature = format!(
            "{}|{}|{}|{}",
            executable_kind(kind),
            operation,
            canonical(&subject),
            canonical(&input)
        );
        let id = format!("ru:{}:{sequence:08}", executable_kind_id(kind));
        let unit = ExecutableReasonUnit {
            id: id.clone(),
            semantic_signature,
            operation: executable_operation(operation),
            kind,
            source,
            subject,
            input,
            output: None,
            evidence_refs: Vec::new(),
            status: "ACTIVE",
            terminal_status: None,
            lifecycle_revision: 1,
            lifecycle: vec!["CREATED", "ACTIVE"],
        };
        self.executable_lifecycle
            .push(serde_json::json!([id, "CREATED", 0]));
        self.executable_lifecycle
            .push(serde_json::json!([id, "ACTIVE", 1]));
        self.executable_units.push(unit);
        self.state_causality
            .link_next_ru(RuRef(sequence as u32 - 1), kind);
        Some(ExecutableHandle::Full(self.executable_units.len() - 1))
    }

    pub(crate) fn finish_executable(
        &mut self,
        handle: Option<ExecutableHandle>,
        terminal: TerminalStatus,
        output: serde_json::Value,
        evidence_kind: Option<&str>,
        evidence_value: serde_json::Value,
    ) -> Result<(), &'static str> {
        let Some(handle) = handle else { return Ok(()) };
        self.history.push(|| {
            crate::vm::checkpoint::Action::Finish(
                terminal,
                output.clone(),
                evidence_kind.map(String::from),
                evidence_value.clone(),
            )
        });
        if let ExecutableHandle::Count {
            sequence,
            kind,
            operation,
            subject,
            input,
        } = handle
        {
            let Some(position) = self
                .executable_active
                .iter()
                .rposition(|active| *active == sequence)
            else {
                self.executable_metrics[7] += 1;
                return Err("RU-LIFECYCLE-001");
            };
            self.executable_active.swap_remove(position);
            let mut revision = 2;
            self.executable_lifecycle_hash.lifecycle(
                kind,
                sequence,
                terminal_status(terminal),
                revision,
            );
            self.executable_metrics[6] += 1;
            if terminal != TerminalStatus::Completed {
                revision += 1;
                self.executable_lifecycle_hash
                    .lifecycle(kind, sequence, "COMPLETED", revision);
                self.executable_metrics[6] += 1;
            }
            self.executable_sequence_hash
                .sequence(kind, &operation, &subject, &input, terminal);
            self.executable_metrics[19] += 1; // subject canonical fragment reused
            self.finish_counters(terminal, evidence_kind.is_some());
            return Ok(());
        }
        let ExecutableHandle::Full(index) = handle else {
            unreachable!()
        };
        let Some(unit) = self.executable_units.get_mut(index) else {
            self.executable_metrics[7] += 1;
            return Err("RU-LIFECYCLE-001");
        };
        if unit.status != "ACTIVE" {
            self.executable_metrics[7] += 1;
            return Err("RU-LIFECYCLE-001");
        }
        unit.output = Some(self.pool.intern(&output));
        unit.terminal_status = Some(terminal);
        unit.status = "COMPLETED";
        unit.lifecycle_revision += 1;
        unit.lifecycle.push(terminal_status(terminal));
        self.executable_metrics[6] += 1;
        self.executable_lifecycle.push(serde_json::json!([
            unit.id,
            terminal_status(terminal),
            unit.lifecycle_revision
        ]));
        if terminal != TerminalStatus::Completed {
            unit.lifecycle_revision += 1;
            unit.lifecycle.push("COMPLETED");
            self.executable_metrics[6] += 1;
            self.executable_lifecycle.push(serde_json::json!([
                unit.id,
                "COMPLETED",
                unit.lifecycle_revision
            ]));
        }
        let mut evidence_ref = None;
        if let Some(kind) = evidence_kind {
            let evidence_id = format!("evidence:ru:{:08}", self.executable_metrics[15] + 1);
            unit.evidence_refs.push(evidence_id.clone());
            self.executable_evidence.push(Evidence {
                id: evidence_id.clone(),
                kind: kind.into(),
                subject: unit.subject.clone(),
                value: self.pool.intern(&evidence_value),
                source_ru: unit.id.clone(),
            });
            self.executable_relations.push(serde_json::json!({
                "id": format!("relation:ru:{:08}", self.executable_metrics[17] + 1),
                "kind": "PRODUCES",
                "source_ref": unit.id,
                "target_ref": evidence_id,
            }));
            evidence_ref = Some(EvidenceRef(self.executable_metrics[15] as u32));
        }
        self.executable_sequence.push(serde_json::json!([
            unit.semantic_signature,
            executable_kind(unit.kind),
            terminal_status(terminal),
            unit.subject
        ]));
        if self.reasoning_state.enabled() {
            let unit = &self.executable_units[index];
            match self.reasoning_state.effect_of(
                &unit.operation,
                terminal == TerminalStatus::Verified,
                &unit.subject,
            ) {
                Ok(Some(effect)) => {
                    self.apply_state_effect(
                        RuRef(
                            index as u32
                                + self.journal.as_ref().map_or(0, |j| j.ru_ids.len() as u32),
                        ),
                        effect,
                        evidence_ref,
                    );
                }
                Ok(None) => {}
                Err(code) => self.reasoning_state.diagnose(code),
            }
        }
        self.finish_counters(terminal, evidence_kind.is_some());
        Ok(())
    }

    fn finish_counters(&mut self, terminal: TerminalStatus, evidence: bool) {
        self.executable_metrics[2] += 1; // executed
        self.executable_metrics[5] += 1; // completed
        match terminal {
            TerminalStatus::Verified => self.executable_metrics[3] += 1,
            TerminalStatus::Rejected => self.executable_metrics[4] += 1,
            TerminalStatus::Completed => {}
        }
        if evidence {
            self.executable_metrics[15] += 1; // evidence created
            self.executable_metrics[16] += 1; // evidence attached
            self.executable_metrics[17] += 1; // relation created
        }
    }

    pub fn record_legacy_executable(
        &mut self,
        event_type: &str,
        subject: serde_json::Value,
        evidence: serde_json::Value,
    ) -> Result<(), &'static str> {
        let (kind, terminal, evidence_kind) = executable_event(event_type);
        let handle = self.begin_executable(
            kind,
            ReasonUnitSource::LegacyReasoningEvent,
            event_type,
            subject,
            serde_json::Value::Null,
        );
        self.finish_executable(handle, terminal, evidence.clone(), evidence_kind, evidence)
    }

    fn evidence_views<'a>(&'a self, rows: &'a [Evidence], compact: bool) -> Vec<EvidenceView<'a>> {
        rows.iter()
            .map(|e| EvidenceView {
                id: &e.id,
                kind: &e.kind,
                subject: &e.subject,
                value: self.pool.view(e.value, compact),
                source_ru: &e.source_ru,
            })
            .collect()
    }

    pub fn executable_trace(&self) -> Json {
        serde_json::to_value(self.executable_view(false)).unwrap()
    }

    pub(crate) fn executable_view(&self, compact: bool) -> impl Serialize + '_ {
        let full = self.executable_mode == ExecutableMode::Full;
        let sequence_hash = if full {
            self.journal
                .as_ref()
                .map_or_else(|| hash(&self.executable_sequence), |j| j.sequence.finish())
        } else {
            self.executable_sequence_hash.finish()
        };
        let lifecycle_hash = if full {
            self.journal.as_ref().map_or_else(
                || hash(&self.executable_lifecycle),
                |j| j.lifecycle.finish(),
            )
        } else {
            self.executable_lifecycle_hash.finish()
        };
        #[derive(Serialize)]
        struct Trace<'a> {
            mode: &'static str,
            reason_units: Vec<UnitView<'a>>,
            evidence: Vec<EvidenceView<'a>>,
            relations: &'a [Json],
            ru_sequence_hash: String,
            ru_lifecycle_hash: String,
        }
        Trace {
            mode: match self.executable_mode {
                ExecutableMode::Off => "off",
                ExecutableMode::Count => "count",
                ExecutableMode::Full => "full",
            },
            reason_units: if full {
                self.unit_views(compact)
            } else {
                vec![]
            },
            evidence: if full {
                self.evidence_views(&self.executable_evidence, compact)
            } else {
                vec![]
            },
            relations: if full {
                &self.executable_relations
            } else {
                &[]
            },
            ru_sequence_hash: sequence_hash,
            ru_lifecycle_hash: lifecycle_hash,
        }
    }

    fn unit_views(&self, compact: bool) -> Vec<UnitView<'_>> {
        self.executable_units
            .iter()
            .map(|unit| unit_view(unit, &self.pool, compact))
            .collect()
    }

    pub fn record(
        &mut self,
        event_type: &str,
        subject: &serde_json::Value,
        evidence_value: &serde_json::Value,
    ) {
        if self.mode == ReasonUnitMode::Off {
            return;
        }
        self.history.push(|| {
            crate::vm::checkpoint::Action::Record(
                event_type.into(),
                subject.clone(),
                evidence_value.clone(),
            )
        });
        let sequence =
            self.units.len() + 1 + self.journal.as_ref().map_or(0, |j| j.units.items as usize);
        let ru_id = format!("ru:reasoning-event:{sequence:08}");
        let (kind, status) = classify(event_type);
        self.units.push(serde_json::json!({
            "id": ru_id,
            "kind": kind,
            "content": {"subject": subject, "event_type": event_type},
        }));
        let evidence_id = format!("evidence:reasoning:{sequence:08}");
        self.evidence.push(Evidence {
            id: evidence_id.clone(),
            kind: evidence_kind(event_type).into(),
            subject: subject.clone(),
            value: self.pool.intern(evidence_value),
            source_ru: ru_id.clone(),
        });
        let relation_id = format!("execution-relation:reasoning:{sequence:08}");
        self.execution_relations.push(serde_json::json!({
            "id": relation_id,
            "kind": relation_kind(event_type),
            "source_ref": ru_id,
            "target_ref": evidence_id,
        }));

        if self.mode.has_execution_states() {
            let revision = sequence - 1;
            self.execution_states.push(serde_json::json!({
                "id": format!("state:reasoning@rev{revision}"),
                "revision": revision,
                "changed_fields": changed_fields(event_type),
                "goal_status": goal_status(event_type),
                "semantic_subject": subject,
            }));
        }
        if self.mode.has_execution_bindings() {
            self.execution_bindings.push(serde_json::json!({
                "id": format!("binding:reasoning:{sequence:08}"),
                "reason_unit_ref": ru_id,
                "execution_state_ref": format!("state:reasoning@rev{}", sequence - 1),
                "evidence_refs": [evidence_id],
                "execution_relation_refs": [relation_id],
                "status": status,
                "lifecycle": ["CREATED", "ACTIVE", "COMPLETED"],
            }));
        }
    }

    /// Materialize a non-spatial structure without inventing causal edges or a 3D layout.
    fn structures(&self) -> Vec<serde_json::Value> {
        if !matches!(
            self.mode,
            ReasonUnitMode::Rus | ReasonUnitMode::RusWithState
        ) || self.units.len() < 2
        {
            return Vec::new();
        }
        vec![serde_json::json!({
            "id":"rus:reasoning:structure",
            "unit_refs":self.units.iter().map(|unit| unit["id"].clone()).collect::<Vec<_>>(),
            "relation_refs":[],
        })]
    }

    pub fn structural_payload(
        &self,
    ) -> Result<reasonscript_native_reasonunit_runtime::rcp::RCPPayload, String> {
        reasonscript_native_reasonunit_runtime::rcp::RCPPayload::from_runtime_trace(&self.trace())
    }

    pub fn trace(&self) -> Json {
        serde_json::to_value(self.structure_view(false)).unwrap()
    }

    pub(crate) fn structure_view(&self, compact: bool) -> impl Serialize + '_ {
        #[derive(Serialize)]
        struct Trace<'a> {
            schema: &'static str,
            mode: &'a str,
            reason_units: &'a [Json],
            reason_structures: Vec<Json>,
            spatial_objects: [Json; 0],
            relations: [Json; 0],
            evidence: Vec<EvidenceView<'a>>,
            execution_states: &'a [Json],
            execution_bindings: &'a [Json],
            execution_relations: &'a [Json],
            hashes: Json,
        }
        let structures = self.structures();
        Trace {
            schema: reasonscript_native_reasonunit_runtime::structure::TRACE_SCHEMA,
            mode: self.mode.as_str(),
            reason_units: &self.units,
            spatial_objects: [],
            relations: [],
            evidence: self.evidence_views(&self.evidence, compact),
            execution_states: &self.execution_states,
            execution_bindings: &self.execution_bindings,
            execution_relations: &self.execution_relations,
            hashes: if let Some(j) = &self.journal {
                j.hashes(self.mode)
            } else {
                serde_json::json!({
                    "ru_sequence_hash": ru_hash(&self.units),
                    "reason_structure_hash": hash(&structures),
                    "spatial_object_hash": hash(&[]),
                    "execution_state_sequence_hash": state_hash(&self.execution_states),
                    "execution_binding_sequence_hash": hash(&self.execution_bindings),
                    "hypothesis_sequence_hash": hypothesis_hash(&self.units, &self.evidence, &self.pool),
                })
            },
            reason_structures: structures,
        }
    }

    pub(crate) fn managed_bytes(&self) -> u64 {
        use crate::vm::managed_memory::encoded;
        let c = &self.charges;
        let mut bytes = self.pool.bytes
            + self.journal.as_ref().map_or(0, |j| j.live_bytes)
            + c.evidence.bytes(&self.evidence)
            + c.executable_evidence.bytes(&self.executable_evidence);
        for (cost, rows) in c.rows.iter().zip([
            &self.units,
            &self.execution_states,
            &self.execution_bindings,
            &self.execution_relations,
            &self.executable_relations,
            &self.executable_sequence,
            &self.executable_lifecycle,
        ]) {
            bytes += cost.bytes(rows);
        }
        // Cache only the immutable prefix. An ACTIVE unit can still change
        // its output, status and evidence during a later VM callback.
        let (mut end, mut total) = c.completed.get();
        for (index, unit) in self.executable_units.iter().enumerate().skip(end) {
            let n = encoded(&unit_view(unit, &self.pool, true));
            if index == end && unit.status == "COMPLETED" {
                total += n;
                end += 1;
            } else {
                bytes += n;
            }
        }
        c.completed.set((end, total));
        bytes + total + self.state_causality.managed_bytes() + self.reasoning_state.managed_bytes()
    }
    pub(crate) fn scan_managed_bytes(&self) -> u64 {
        use crate::vm::managed_memory::encoded;
        let mut bytes = self
            .pool
            .bytes
            .saturating_add(self.journal.as_ref().map_or(0, |j| j.live_bytes));
        for rows in [&self.evidence, &self.executable_evidence] {
            if !rows.is_empty() {
                bytes = bytes.saturating_add(encoded(rows));
            }
        }
        for rows in [
            &self.units,
            &self.execution_states,
            &self.execution_bindings,
            &self.execution_relations,
            &self.executable_relations,
            &self.executable_sequence,
            &self.executable_lifecycle,
        ] {
            if !rows.is_empty() {
                bytes = bytes.saturating_add(encoded(rows));
            }
        }
        for unit in &self.executable_units {
            bytes = bytes.saturating_add(encoded(&unit_view(unit, &self.pool, true)));
        }
        bytes
            .saturating_add(self.state_causality.scan_managed_bytes())
            .saturating_add(self.reasoning_state.scan_managed_bytes())
    }

    pub fn metrics(&self, vm_instruction_count: u64) -> serde_json::Value {
        // Deterministic managed-allocation proxy: VM value slots plus retained
        // ReasonStructure payload. This is intentionally allocator-independent
        // so Model G/H runs remain comparable across platforms and allocators.
        let unit_bytes = serialized_len(&self.unit_views(false));
        let executable_bytes = unit_bytes
            + serialized_len(&self.evidence_views(&self.executable_evidence, false))
            + serialized_len(&self.executable_relations)
            + serialized_len(&self.executable_sequence)
            + serialized_len(&self.executable_lifecycle);
        let managed_base_bytes = vm_instruction_count.saturating_mul(16);
        let managed_allocation_count = vm_instruction_count
            + self.executable_units.len() as u64
            + self.executable_evidence.len() as u64
            + self.executable_relations.len() as u64
            + self.executable_sequence.len() as u64
            + self.executable_lifecycle.len() as u64;
        let verified = self
            .units
            .iter()
            .filter(|unit| {
                classify(unit["content"]["event_type"].as_str().unwrap_or("")).1 == "VERIFIED"
            })
            .count();
        let rejected = self
            .units
            .iter()
            .filter(|unit| {
                classify(unit["content"]["event_type"].as_str().unwrap_or("")).1 == "REJECTED"
            })
            .count();
        let completed = self
            .units
            .iter()
            .filter(|unit| {
                classify(unit["content"]["event_type"].as_str().unwrap_or("")).1 == "COMPLETED"
            })
            .count();
        let executed = self.units.len();
        let mut metrics = serde_json::json!({
            "ru_created_count": self.units.len(),
            "ru_executed_count": executed,
            "ru_verified_count": verified,
            "ru_rejected_count": rejected,
            "ru_completed_count": completed,
            "reason_structure_count": self.structures().len(),
            "spatial_object_count": 0,
            "execution_state_count": self.execution_states.len(),
            "execution_state_transition_count": self.execution_states.len().saturating_sub(1),
            "execution_binding_count": self.execution_bindings.len(),
            "execution_relation_count": self.execution_relations.len(),
            "structural_relation_count": 0,
            "ru_allocated_bytes": serialized_len(&self.units),
            "execution_state_bytes": serialized_len(&self.execution_states),
            "execution_binding_bytes": serialized_len(&self.execution_bindings),
            "execution_relation_bytes": serialized_len(&self.execution_relations),
            "ruvmr": if executed == 0 { serde_json::Value::Null } else { serde_json::json!(vm_instruction_count as f64 / executed as f64) },
            "ru_sequence_hash": ru_hash(&self.units),
            "execution_state_sequence_hash": state_hash(&self.execution_states),
            "execution_binding_sequence_hash": hash(&self.execution_bindings),
            "hypothesis_sequence_hash": hypothesis_hash(&self.units, &self.evidence, &self.pool),
            "allocation_count": managed_allocation_count,
            "allocated_bytes": managed_base_bytes + executable_bytes as u64,
            "peak_live_bytes": managed_base_bytes + executable_bytes as u64,
            "allocation_metric_kind": "deterministic_managed_proxy",
        });
        if self.executable_mode != ExecutableMode::Off {
            let sequence_hash = if self.executable_mode == ExecutableMode::Full {
                hash(&self.executable_sequence)
            } else {
                self.executable_sequence_hash.finish()
            };
            let lifecycle_hash = if self.executable_mode == ExecutableMode::Full {
                hash(&self.executable_lifecycle)
            } else {
                self.executable_lifecycle_hash.finish()
            };
            let extra = serde_json::json!({
                "ru_created_count": self.executable_metrics[0],
                "ru_activated_count": self.executable_metrics[1],
                "ru_executed_count": self.executable_metrics[2],
                "ru_verified_count": self.executable_metrics[3],
                "ru_rejected_count": self.executable_metrics[4],
                "ru_completed_count": self.executable_metrics[5],
                "ru_lifecycle_transition_count": self.executable_metrics[6],
                "ru_invalid_transition_count": self.executable_metrics[7],
                "ru_hypothesis_count": self.executable_metrics[8],
                "ru_verification_count": self.executable_metrics[9],
                "ru_constraint_derivation_count": self.executable_metrics[10],
                "ru_goal_evaluation_count": self.executable_metrics[11],
                "ru_termination_check_count": self.executable_metrics[12],
                "ru_evidence_created_count": self.executable_metrics[15],
                "ru_evidence_attached_count": self.executable_metrics[16],
                "ru_relation_created_count": self.executable_metrics[17],
                "ru_native_count": self.executable_metrics[13],
                "ru_legacy_adapter_count": self.executable_metrics[14],
                "ru_active_count": self.executable_active.len(),
                "ru_hash_update_count": self.executable_sequence_hash.updates + self.executable_lifecycle_hash.updates,
                "ru_hash_bytes": self.executable_sequence_hash.bytes + self.executable_lifecycle_hash.bytes + 2,
                "ru_canonicalization_count": self.executable_metrics[2].saturating_mul(2),
                "ru_canonical_value_visits": self.executable_metrics[18],
                "ru_canonical_cache_hits": self.executable_metrics[19],
                "ru_serializer_fallback_count": self.executable_metrics[20],
                "ru_serialized_bytes": if self.executable_mode == ExecutableMode::Full { unit_bytes } else { 0 },
                "ruvmr": if self.executable_metrics[2] == 0 { serde_json::Value::Null } else { serde_json::json!(vm_instruction_count as f64 / self.executable_metrics[2] as f64) },
                "ru_sequence_hash": sequence_hash,
                "ru_lifecycle_hash": lifecycle_hash,
            });
            metrics
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
        }
        if let Some(j) = &self.journal {
            j.metrics(
                &mut metrics,
                self.mode,
                self.executable_mode,
                vm_instruction_count,
            );
        }
        metrics
    }
}

impl RefResolver for ReasonStructure {
    fn ru_id(&self, ru: RuRef) -> &str {
        if let Some(j) = &self.journal {
            return &j.ru_ids[ru.0 as usize];
        }
        &self.executable_units[ru.0 as usize].id
    }

    fn evidence_id(&self, evidence: EvidenceRef) -> &str {
        if let Some(j) = &self.journal {
            return &j.evidence_ids[evidence.0 as usize];
        }
        &self.executable_evidence[evidence.0 as usize].id
    }
}

fn executable_kind(kind: ExecutableKind) -> &'static str {
    match kind {
        ExecutableKind::Hypothesis => "HYPOTHESIS",
        ExecutableKind::Verification => "VERIFICATION",
        ExecutableKind::ConstraintDerivation => "CONSTRAINT_DERIVATION",
        ExecutableKind::GoalEvaluation => "GOAL_EVALUATION",
        ExecutableKind::TerminationCheck => "TERMINATION_CHECK",
    }
}

fn executable_kind_id(kind: ExecutableKind) -> &'static str {
    match kind {
        ExecutableKind::Hypothesis => "hypothesis",
        ExecutableKind::Verification => "verification",
        ExecutableKind::ConstraintDerivation => "constraint-derivation",
        ExecutableKind::GoalEvaluation => "goal-evaluation",
        ExecutableKind::TerminationCheck => "termination-check",
    }
}

fn executable_kind_index(kind: ExecutableKind) -> usize {
    match kind {
        ExecutableKind::Hypothesis => 0,
        ExecutableKind::Verification => 1,
        ExecutableKind::ConstraintDerivation => 2,
        ExecutableKind::GoalEvaluation => 3,
        ExecutableKind::TerminationCheck => 4,
    }
}

fn executable_operation(operation: &str) -> Cow<'static, str> {
    match operation {
        "CANDIDATE_ADOPTED" => Cow::Borrowed("CANDIDATE_ADOPTED"),
        "CANDIDATE_PREDICATE" => Cow::Borrowed("CANDIDATE_PREDICATE"),
        "HYPOTHESIS_CREATED" => Cow::Borrowed("HYPOTHESIS_CREATED"),
        "HYPOTHESIS_VERIFIED" => Cow::Borrowed("HYPOTHESIS_VERIFIED"),
        "HYPOTHESIS_REJECTED" => Cow::Borrowed("HYPOTHESIS_REJECTED"),
        "CANDIDATE_PRUNED" => Cow::Borrowed("CANDIDATE_PRUNED"),
        "STATE_TRANSITION" => Cow::Borrowed("STATE_TRANSITION"),
        "GOAL_UPDATED" => Cow::Borrowed("GOAL_UPDATED"),
        "TERMINATION_INFERRED" => Cow::Borrowed("TERMINATION_INFERRED"),
        "EVIDENCE_ADDED" => Cow::Borrowed("EVIDENCE_ADDED"),
        other => Cow::Owned(other.to_owned()),
    }
}

fn terminal_status(status: TerminalStatus) -> &'static str {
    match status {
        TerminalStatus::Verified => "VERIFIED",
        TerminalStatus::Rejected => "REJECTED",
        TerminalStatus::Completed => "COMPLETED",
    }
}

fn executable_source(source: ReasonUnitSource) -> &'static str {
    match source {
        ReasonUnitSource::Runtime => "runtime",
        ReasonUnitSource::LegacyReasoningEvent => "legacy_reasoning_event",
    }
}

fn executable_event(event_type: &str) -> (ExecutableKind, TerminalStatus, Option<&'static str>) {
    match event_type {
        "HYPOTHESIS_VERIFIED" => (
            ExecutableKind::Verification,
            TerminalStatus::Verified,
            Some("FACTOR_CONFIRMED"),
        ),
        "HYPOTHESIS_REJECTED" | "CANDIDATE_PRUNED" => (
            ExecutableKind::Verification,
            TerminalStatus::Rejected,
            Some("NOT_DIVISIBLE"),
        ),
        "EVIDENCE_ADDED" => (
            ExecutableKind::ConstraintDerivation,
            TerminalStatus::Completed,
            Some("CONSTRAINT_DERIVED"),
        ),
        "GOAL_UPDATED" => (
            ExecutableKind::GoalEvaluation,
            TerminalStatus::Verified,
            Some("GOAL_CONFIRMED"),
        ),
        "TERMINATION_INFERRED" => (
            ExecutableKind::TerminationCheck,
            TerminalStatus::Verified,
            Some("GOAL_CONFIRMED"),
        ),
        _ => (ExecutableKind::Hypothesis, TerminalStatus::Completed, None),
    }
}

#[derive(Serialize)]
struct UnitView<'a> {
    id: &'a str,
    semantic_signature: &'a str,
    kind: &'static str,
    source: &'static str,
    subject: &'a Json,
    input: &'a Json,
    output: Option<Payload<'a>>,
    evidence_refs: &'a [String],
    status: &'static str,
    terminal_status: Option<&'static str>,
    lifecycle_revision: u64,
    lifecycle: &'a [&'static str],
}

fn unit_view<'a>(
    unit: &'a ExecutableReasonUnit,
    pool: &'a EvidencePool,
    compact: bool,
) -> UnitView<'a> {
    UnitView {
        id: &unit.id,
        semantic_signature: &unit.semantic_signature,
        kind: executable_kind(unit.kind),
        source: executable_source(unit.source),
        subject: &unit.subject,
        input: &unit.input,
        output: unit.output.map(|id| pool.view(id, compact)),
        evidence_refs: &unit.evidence_refs,
        status: unit.status,
        terminal_status: unit.terminal_status.map(terminal_status),
        lifecycle_revision: unit.lifecycle_revision,
        lifecycle: &unit.lifecycle,
    }
}

fn canonical(value: &serde_json::Value) -> String {
    serde_json::to_string(value).expect("JSON values are serializable")
}

fn classify(event_type: &str) -> (&'static str, &'static str) {
    match event_type {
        "HYPOTHESIS_VERIFIED" => ("VERIFICATION", "VERIFIED"),
        "HYPOTHESIS_REJECTED" | "CANDIDATE_PRUNED" => ("VERIFICATION", "REJECTED"),
        "STATE_TRANSITION" => ("STATE_TRANSITION", "COMPLETED"),
        "GOAL_UPDATED" => ("GOAL_EVALUATION", "COMPLETED"),
        "TERMINATION_INFERRED" => ("TERMINATION_CHECK", "COMPLETED"),
        "EVIDENCE_ADDED" => ("CONSTRAINT_DERIVATION", "COMPLETED"),
        _ => ("HYPOTHESIS", "CREATED"),
    }
}

fn evidence_kind(event_type: &str) -> &'static str {
    match event_type {
        "HYPOTHESIS_VERIFIED" => "FACTOR_CONFIRMED",
        "HYPOTHESIS_REJECTED" | "CANDIDATE_PRUNED" => "NOT_DIVISIBLE",
        "EVIDENCE_ADDED" => "CONSTRAINT_ADDED",
        "GOAL_UPDATED" | "TERMINATION_INFERRED" => "GOAL_REACHED",
        _ => "DIVISIBLE",
    }
}

fn relation_kind(event_type: &str) -> &'static str {
    match event_type {
        "HYPOTHESIS_VERIFIED" => "VERIFIES",
        "HYPOTHESIS_REJECTED" | "CANDIDATE_PRUNED" => "REJECTS",
        "STATE_TRANSITION" | "GOAL_UPDATED" => "UPDATES",
        "EVIDENCE_ADDED" => "DERIVES",
        "TERMINATION_INFERRED" => "CAUSES",
        _ => "REQUIRES",
    }
}

fn changed_fields(event_type: &str) -> Vec<&'static str> {
    match event_type {
        "CANDIDATE_GENERATED" | "CANDIDATE_PRUNED" => vec!["current_candidate"],
        "EVIDENCE_ADDED" => vec!["active_constraint_count"],
        "STATE_TRANSITION" => vec!["remaining", "current_candidate", "search_bound"],
        "GOAL_UPDATED" | "TERMINATION_INFERRED" => vec!["goal_status"],
        _ => Vec::new(),
    }
}

fn goal_status(event_type: &str) -> &'static str {
    if matches!(event_type, "GOAL_UPDATED" | "TERMINATION_INFERRED") {
        "REACHED"
    } else {
        "ACTIVE"
    }
}

fn hash(values: &[serde_json::Value]) -> String {
    let bytes = serde_json::to_vec(values).expect("JSON values are serializable");
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn serialized_len<T: Serialize>(values: &[T]) -> usize {
    crate::vm::managed_memory::encoded(values) as usize
}

fn ru_hash(units: &[serde_json::Value]) -> String {
    hash(units)
}

fn state_hash(states: &[serde_json::Value]) -> String {
    let tuples: Vec<_> = states
        .iter()
        .map(|state| {
            serde_json::json!([
                state["revision"],
                state["changed_fields"],
                state["goal_status"]
            ])
        })
        .collect();
    hash(&tuples)
}

fn hypothesis_hash(units: &[Json], evidence: &[Evidence], pool: &EvidencePool) -> String {
    let tuples: Vec<_> = units
        .iter()
        .zip(evidence)
        .filter(|(unit, _)| matches!(unit["kind"].as_str(), Some("HYPOTHESIS" | "VERIFICATION")))
        .map(|(unit, evidence)| {
            [
                &unit["content"]["event_type"],
                &unit["content"]["subject"],
                &pool.values[evidence.value],
            ]
        })
        .collect();
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, &tuples).unwrap();
    format!("sha256:{:x}", digest.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reasoning_state::{ReasonStateField, ReasonStateValue};

    #[test]
    fn pool_preserves_wire_identity_and_checks_digest_matches() {
        use serde_json::json;
        let mut pool = EvidencePool::default();
        for (id, value) in [json!(0), json!(0.0), json!(-0.0), json!("0"), json!(null)]
            .iter()
            .enumerate()
        {
            assert_eq!(pool.intern(value), id);
            assert_eq!(pool.intern(value), id);
        }
        let other = json!("distinct");
        pool.by_digest.insert(
            Sha256::digest(serde_json::to_vec(&other).unwrap()).into(),
            vec![0],
        );
        assert_eq!(pool.intern(&other), 5);
        assert_eq!(pool.intern(&other), 5);
    }

    #[test]
    fn structural_modes_separate_state_and_never_invent_spatial_objects() {
        for mode in [
            ReasonUnitMode::Ru,
            ReasonUnitMode::Rus,
            ReasonUnitMode::RusWithState,
        ] {
            let mut runtime = ReasonStructure::new(mode);
            runtime.record(
                "HYPOTHESIS_VERIFIED",
                &serde_json::json!(11),
                &serde_json::json!(true),
            );
            assert_eq!(runtime.trace()["reason_structures"], serde_json::json!([]));
            runtime.record(
                "TERMINATION_INFERRED",
                &serde_json::json!(7),
                &serde_json::json!(true),
            );
            let trace = runtime.trace();
            assert!(trace.get("reason_unit_states").is_none());
            assert!(trace.get("reason_unit_objects").is_none());
            assert_eq!(trace["spatial_objects"], serde_json::json!([]));
            assert_eq!(
                trace["execution_states"].as_array().unwrap().len(),
                if mode == ReasonUnitMode::RusWithState {
                    2
                } else {
                    0
                }
            );
            assert_eq!(
                trace["reason_structures"].as_array().unwrap().len(),
                if mode == ReasonUnitMode::Ru { 0 } else { 1 }
            );
            runtime.structural_payload().unwrap();
        }
        assert!(ReasonUnitMode::parse("ru_rus").is_none());
        assert!(ReasonUnitMode::parse("ru_rus_ruo").is_none());
    }

    #[test]
    fn off_mode_materializes_nothing() {
        let mut structure = ReasonStructure::default();
        structure.record(
            "HYPOTHESIS_CREATED",
            &serde_json::json!(3),
            &serde_json::json!({}),
        );
        assert_eq!(structure.metrics(4)["ru_created_count"], 0);
    }

    #[test]
    fn executable_lifecycle_is_validated_and_deterministic() {
        let run = || {
            let mut structure = ReasonStructure::default();
            structure.set_executable_mode(ExecutableMode::Full);
            let handle = structure.begin_executable(
                ExecutableKind::Verification,
                ReasonUnitSource::Runtime,
                "DIVISIBLE",
                serde_json::json!(11),
                serde_json::json!({"remaining": 77}),
            );
            structure
                .finish_executable(
                    handle.clone(),
                    TerminalStatus::Verified,
                    serde_json::json!({"divisible": true}),
                    Some("FACTOR_CONFIRMED"),
                    serde_json::json!(11),
                )
                .unwrap();
            assert!(structure
                .finish_executable(
                    handle,
                    TerminalStatus::Completed,
                    serde_json::Value::Null,
                    None,
                    serde_json::Value::Null
                )
                .is_err());
            structure
        };
        let first = run();
        let second = run();
        assert_eq!(
            first.executable_trace()["ru_sequence_hash"],
            second.executable_trace()["ru_sequence_hash"]
        );
        assert_eq!(
            first.executable_trace()["ru_lifecycle_hash"],
            second.executable_trace()["ru_lifecycle_hash"]
        );
        assert_eq!(
            first.executable_trace()["reason_units"][0]["lifecycle"],
            serde_json::json!(["CREATED", "ACTIVE", "VERIFIED", "COMPLETED"])
        );
        assert_eq!(first.executable_trace()["relations"][0]["kind"], "PRODUCES");
        assert_eq!(first.metrics(4)["ru_invalid_transition_count"], 1);
    }

    #[test]
    fn executable_count_mode_omits_payloads() {
        let mut structure = ReasonStructure::default();
        structure.set_executable_mode(ExecutableMode::Count);
        structure
            .record_legacy_executable(
                "HYPOTHESIS_CREATED",
                serde_json::json!(5),
                serde_json::Value::Null,
            )
            .unwrap();
        assert_eq!(
            structure.executable_trace()["reason_units"],
            serde_json::json!([])
        );
        assert_eq!(structure.metrics(1)["ru_legacy_adapter_count"], 1);
    }

    #[test]
    fn executable_count_fast_path_matches_full_hashes_and_metrics() {
        let run = |mode| {
            let mut structure = ReasonStructure::default();
            structure.set_executable_mode(mode);
            for (event, subject, evidence) in [
                (
                    "HYPOTHESIS_VERIFIED",
                    serde_json::json!(11),
                    serde_json::json!(true),
                ),
                (
                    "HYPOTHESIS_REJECTED",
                    serde_json::json!(13),
                    serde_json::json!(false),
                ),
                (
                    "TERMINATION_INFERRED",
                    serde_json::json!(77),
                    serde_json::json!(true),
                ),
            ] {
                structure
                    .record_legacy_executable(event, subject, evidence)
                    .unwrap();
            }
            structure
        };
        let count = run(ExecutableMode::Count);
        let full = run(ExecutableMode::Full);
        let count_trace = count.executable_trace();
        let full_trace = full.executable_trace();
        assert_eq!(
            count_trace["ru_sequence_hash"],
            full_trace["ru_sequence_hash"]
        );
        assert_eq!(
            count_trace["ru_lifecycle_hash"],
            full_trace["ru_lifecycle_hash"]
        );
        assert_eq!(count_trace["reason_units"], serde_json::json!([]));
        assert!(count.executable_units.is_empty());
        assert!(count.executable_evidence.is_empty());
        assert!(count.executable_relations.is_empty());
        assert!(count.executable_sequence.is_empty());
        assert!(count.executable_lifecycle.is_empty());
        let count_metrics = count.metrics(10);
        let full_metrics = full.metrics(10);
        for name in [
            "ru_created_count",
            "ru_activated_count",
            "ru_executed_count",
            "ru_verified_count",
            "ru_rejected_count",
            "ru_completed_count",
            "ru_lifecycle_transition_count",
            "ru_invalid_transition_count",
            "ru_hypothesis_count",
            "ru_verification_count",
            "ru_constraint_derivation_count",
            "ru_goal_evaluation_count",
            "ru_termination_check_count",
            "ru_native_count",
            "ru_legacy_adapter_count",
            "ru_evidence_created_count",
            "ru_evidence_attached_count",
        ] {
            assert_eq!(count_metrics[name], full_metrics[name], "{name}");
        }
        assert_eq!(count_metrics["ru_active_count"], 0);
    }

    #[test]
    fn executable_streaming_hash_matches_full_for_json_edge_values() {
        let subjects = [
            serde_json::Value::Null,
            serde_json::json!(true),
            serde_json::json!(i64::MIN),
            serde_json::json!(u64::MAX),
            serde_json::json!(0.0),
            serde_json::json!(-0.0),
            serde_json::json!(1.5),
            serde_json::json!(1.0e-12),
            serde_json::json!(1.0e100),
            serde_json::json!(-12.5),
            serde_json::json!("quote \" slash \\ line\n雪"),
            serde_json::json!([]),
            serde_json::json!({}),
            serde_json::json!([null, false, 7, "é"]),
            serde_json::json!({"nested": {"items": [1, 2]}, "empty": []}),
        ];
        for subject in subjects {
            let run = |mode| {
                let mut structure = ReasonStructure::default();
                structure.set_executable_mode(mode);
                let handle = structure.begin_executable(
                    ExecutableKind::Verification,
                    ReasonUnitSource::Runtime,
                    "CANDIDATE_PREDICATE",
                    subject.clone(),
                    serde_json::json!({"index": 0, "label": "a\tb"}),
                );
                structure
                    .finish_executable(
                        handle,
                        TerminalStatus::Verified,
                        serde_json::Value::Null,
                        Some("FACTOR_CONFIRMED"),
                        serde_json::Value::Null,
                    )
                    .unwrap();
                structure.executable_trace()
            };
            let count = run(ExecutableMode::Count);
            let full = run(ExecutableMode::Full);
            assert_eq!(
                count["ru_sequence_hash"], full["ru_sequence_hash"],
                "{subject:?}"
            );
            assert_eq!(count["ru_lifecycle_hash"], full["ru_lifecycle_hash"]);
        }
    }

    fn reasoning_structure(state_causality: StateCausalityMode) -> ReasonStructure {
        let mut structure = ReasonStructure::default();
        structure.set_executable_mode(ExecutableMode::Full);
        structure.set_reasoning_state_mode(ReasoningStateMode::Off);
        structure.set_state_causality_mode(state_causality);
        structure
    }

    #[test]
    fn ru_completion_mutates_reasoning_state_through_the_single_gateway() {
        let run = || {
            let mut structure = reasoning_structure(StateCausalityMode::Full);
            for (event, subject) in [
                ("REASON_STATE_CREATED", 77),
                ("HYPOTHESIS_CREATED", 5),
                ("HYPOTHESIS_REJECTED", 5),
                ("HYPOTHESIS_CREATED", 7),
                ("HYPOTHESIS_VERIFIED", 7),
                ("GOAL_UPDATED", 77),
                ("TERMINATION_INFERRED", 77),
            ] {
                structure
                    .record_legacy_executable(
                        event,
                        serde_json::json!(subject),
                        serde_json::json!(true),
                    )
                    .unwrap();
            }
            structure
        };
        let structure = run();
        let state = structure.reasoning_state_trace();
        assert_eq!(state.revision, 4);
        assert_eq!(state.fields["remaining"], 11);
        assert_eq!(state.fields["search_bound"], 3);
        assert_eq!(state.fields["current_candidate"], 7);
        assert_eq!(state.fields["goal_status"], "REACHED");
        assert!(state.diagnostics.is_empty());
        assert_eq!(state.metrics.reasoning_state_noop_update_count, 1);
        let causality = structure.state_causality_trace();
        let sequence: Vec<_> = causality
            .transitions
            .iter()
            .map(|t| t.changed_fields.clone())
            .collect();
        assert_eq!(
            sequence,
            [
                vec!["current_candidate"],
                vec!["current_candidate"],
                vec!["remaining", "search_bound"],
                vec!["goal_status"],
            ]
        );
        assert_eq!(
            causality.transitions[2].source_ru,
            "ru:verification:00000005"
        );
        assert_eq!(
            causality.transitions[2].evidence_refs,
            ["evidence:ru:00000002"]
        );
        let kinds: Vec<_> = causality
            .relations
            .iter()
            .map(|r| r.relation_kind)
            .collect();
        assert!(kinds.contains(&"TERMINATES") && kinds.contains(&"ENABLES"));
        assert_eq!(state.hash, run().reasoning_state_trace().hash);
        assert_eq!(causality.hashes, run().state_causality_trace().hashes);
    }

    #[test]
    fn inconsistent_verification_and_late_initialization_are_diagnosed_not_applied() {
        let mut structure = reasoning_structure(StateCausalityMode::Trace);
        let mut event = |name: &str, subject: i64| {
            structure
                .record_legacy_executable(name, serde_json::json!(subject), serde_json::json!(true))
                .unwrap()
        };
        event("REASON_STATE_CREATED", 77);
        event("HYPOTHESIS_VERIFIED", 5); // 5 does not divide 77
        event("HYPOTHESIS_CREATED", 7);
        event("REASON_STATE_CREATED", 12); // revision is no longer 0
        let state = structure.reasoning_state_trace();
        assert_eq!(
            (state.revision, &state.fields["remaining"]),
            (1, &serde_json::json!(77))
        );
        assert_eq!(state.diagnostics, ["RUS-003", "RUS-004"]);
    }

    #[test]
    fn reasoning_state_off_ignores_effects_and_rejects_direct_updates() {
        let mut structure = ReasonStructure::default();
        structure.set_executable_mode(ExecutableMode::Full);
        structure
            .record_legacy_executable(
                "HYPOTHESIS_CREATED",
                serde_json::json!(7),
                serde_json::json!(null),
            )
            .unwrap();
        assert_eq!(structure.reasoning_state_trace().revision, 0);
        assert!(structure.reasoning_state_trace().diagnostics.is_empty());
        let update = [(ReasonStateField::CurrentCandidate, ReasonStateValue::Int(7))];
        assert!(!structure.apply_reasoning_state_update(Some(RuRef(0)), &update, &[]));
        assert_eq!(structure.reasoning_state_trace().diagnostics, ["RUS-005"]);
    }

    #[test]
    fn executable_hash_v1_golden_is_stable() {
        let mut structure = ReasonStructure::default();
        structure.set_executable_mode(ExecutableMode::Count);
        structure
            .record_legacy_executable(
                "HYPOTHESIS_VERIFIED",
                serde_json::json!(11),
                serde_json::json!(true),
            )
            .unwrap();
        let trace = structure.executable_trace();
        assert_eq!(
            trace["ru_sequence_hash"],
            "sha256:eb90b531efe93b19c86007c1a4d2a78be05b2fb202450f076ba0b96c4686ee95"
        );
        assert_eq!(
            trace["ru_lifecycle_hash"],
            "sha256:8fc292f6f4d053b76e6777bd473c9e24db4b883ab8a2d8e480737ca2e6275b55"
        );
    }

    #[test]
    fn executable_hash_v1_preserves_serde_json_object_order_contract() {
        let mut first = serde_json::Map::new();
        first.insert("a".into(), serde_json::json!(1));
        first.insert("b".into(), serde_json::json!(2));
        let mut second = serde_json::Map::new();
        second.insert("b".into(), serde_json::json!(2));
        second.insert("a".into(), serde_json::json!(1));
        for value in [
            serde_json::Value::Object(first),
            serde_json::Value::Object(second),
        ] {
            assert_eq!(canonical(&value), serde_json::to_string(&value).unwrap());
        }
    }
}
