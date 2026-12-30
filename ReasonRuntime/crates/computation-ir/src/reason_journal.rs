//! Completed reasoning batches leave the VM once their local links resolve.
//! Keep global ordinals and incremental hashes independent of the batch size.
use super::*;
use crate::causal::CausalMode;
use crate::causal_bridge::{self, CausalBridgeProjection, CausalObservationSource};
use crate::vm::{trace_file::TraceFile, RuntimeError};
use serde_json::json;

// Serialize directly into the digest even for a single very large subject.
struct HashWriter<'a>(&'a mut RollingJsonArrayHash);
impl Write for HashWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl RollingJsonArrayHash {
    fn push(&mut self, row: &impl Serialize) {
        self.begin_item();
        serde_json::to_writer(HashWriter(self), row).expect("trace row is serializable");
    }
    fn len_bytes(&self) -> u64 {
        self.bytes + 1
    }
}

#[derive(Default)]
pub(super) struct Journal {
    pub(super) units: RollingJsonArrayHash,
    states: RollingJsonArrayHash,
    revisions: RollingJsonArrayHash,
    bindings: RollingJsonArrayHash,
    relations: RollingJsonArrayHash,
    hypotheses: RollingJsonArrayHash,
    pub(super) sequence: RollingJsonArrayHash,
    pub(super) lifecycle: RollingJsonArrayHash,
    executable: RollingJsonArrayHash,
    evidence: RollingJsonArrayHash,
    links: RollingJsonArrayHash,
    verified: u64,
    rejected: u64,
    completed: u64,
    pub(super) ru_ids: Vec<String>,
    pub(super) evidence_ids: Vec<String>,
    bridge: Option<CausalBridgeProjection>,
    observations: RollingJsonArrayHash,
    defer_observations: bool,
    pub(super) live_bytes: u64,
}

impl Journal {
    fn has_structure(&self, mode: ReasonUnitMode) -> bool {
        self.units.items >= 2 && matches!(mode, ReasonUnitMode::Rus | ReasonUnitMode::RusWithState)
    }

    // Unit IDs are consecutive. Hash the RUS without assembling a second
    // vector of references. The reader derives this same list from the rows.
    pub(super) fn hashes(&self, mode: ReasonUnitMode) -> Json {
        let structure_hash = if self.has_structure(mode) {
            let skeleton =
                json!([{"id":"rus:reasoning:structure","unit_refs":[],"relation_refs":[]}])
                    .to_string();
            let pos = skeleton.find("\"unit_refs\":[").unwrap() + "\"unit_refs\":[".len();
            let mut digest = Sha256::new();
            digest.update(&skeleton.as_bytes()[..pos]);
            for i in 1..=self.units.items {
                if i > 1 {
                    digest.update(b",");
                }
                digest.update(format!("\"ru:reasoning-event:{i:08}\""));
            }
            digest.update(&skeleton.as_bytes()[pos..]);
            format!("sha256:{:x}", digest.finalize())
        } else {
            hash(&[])
        };
        json!({
            "ru_sequence_hash":self.units.finish(),
            "reason_structure_hash":structure_hash,
            "spatial_object_hash":hash(&[]),
            "execution_state_sequence_hash":self.revisions.finish(),
            "execution_binding_sequence_hash":self.bindings.finish(),
            "hypothesis_sequence_hash":self.hypotheses.finish(),
        })
    }

    pub(super) fn metrics(
        &self,
        metrics: &mut Json,
        mode: ReasonUnitMode,
        executable: ExecutableMode,
        instructions: u64,
    ) {
        let arrays = [
            &self.executable,
            &self.evidence,
            &self.links,
            &self.sequence,
            &self.lifecycle,
        ];
        let bytes =
            instructions.saturating_mul(16) + arrays.iter().map(|a| a.len_bytes()).sum::<u64>();
        let entries = instructions + arrays.iter().map(|a| a.items).sum::<u64>();
        let updates = json!({
            "reason_structure_count":u64::from(self.has_structure(mode)),
            "execution_state_count":self.states.items,
            "execution_state_transition_count":self.states.items.saturating_sub(1),
            "execution_binding_count":self.bindings.items,
            "execution_relation_count":self.relations.items,
            "ru_allocated_bytes":self.units.len_bytes(),
            "execution_state_bytes":self.states.len_bytes(),
            "execution_binding_bytes":self.bindings.len_bytes(),
            "execution_relation_bytes":self.relations.len_bytes(),
            "execution_state_sequence_hash":self.revisions.finish(),
            "execution_binding_sequence_hash":self.bindings.finish(),
            "hypothesis_sequence_hash":self.hypotheses.finish(),
            "allocation_count":entries,"allocated_bytes":bytes,"peak_live_bytes":bytes,
        });
        metrics
            .as_object_mut()
            .unwrap()
            .extend(updates.as_object().unwrap().clone());
        if executable == ExecutableMode::Off {
            metrics["ru_created_count"] = self.units.items.into();
            metrics["ru_executed_count"] = self.units.items.into();
            metrics["ru_verified_count"] = self.verified.into();
            metrics["ru_rejected_count"] = self.rejected.into();
            metrics["ru_completed_count"] = self.completed.into();
            metrics["ru_sequence_hash"] = self.units.finish().into();
            if self.units.items > 0 {
                metrics["ruvmr"] = json!(instructions as f64 / self.units.items as f64);
            }
        } else if executable == ExecutableMode::Full {
            metrics["ru_sequence_hash"] = self.sequence.finish().into();
            metrics["ru_lifecycle_hash"] = self.lifecycle.finish().into();
            metrics["ru_serialized_bytes"] = self.executable.len_bytes().into();
        }
    }

    fn project(
        &mut self,
        structure: &ReasonStructure,
        file: &mut TraceFile,
    ) -> Result<(), RuntimeError> {
        let Some(bridge) = self.bridge.as_mut() else {
            return Ok(());
        };
        if structure.executable_units.is_empty() {
            return Ok(());
        }
        let part = causal_bridge::project(structure, CausalObservationSource::Native);
        // All native links are resolved before releasing a batch, including
        // the hypothesis and verification of each relation.filter row.
        if !part.diagnostics.is_empty() {
            return Err(RuntimeError::new(
                &part.diagnostics[0],
                "unresolved native causal link",
            ));
        }
        let m = &mut bridge.metrics;
        m.causal_bridge_ru_count += part.metrics.causal_bridge_ru_count;
        m.causal_bridge_evidence_count += part.metrics.causal_bridge_evidence_count;
        m.causal_bridge_relation_count += part.metrics.causal_bridge_relation_count;
        m.causal_bridge_observation_count += part.metrics.causal_bridge_observation_count;
        m.causal_bridge_runtime_ns += part.metrics.causal_bridge_runtime_ns;
        bridge.observation_count += part.observation_count;
        for row in part.observations {
            if let Some(graph) = &mut file.graph {
                graph.observe(&row, false)?;
                file.append("causal_bridge.observations", &row, 0)?;
                continue;
            }
            self.observations.push(&row);
            if self.defer_observations {
                self.live_bytes += crate::vm::managed_memory::encoded(&row);
                bridge.observations.push(row);
            } else {
                file.append("causal_bridge.observations", &row, 0)?;
            }
        }
        Ok(())
    }
}

impl ReasonStructure {
    pub(crate) fn enable_journal(&mut self, source: CausalObservationSource, mode: CausalMode) {
        // Twelve live rolling digests with block buffers and counters.
        let mut journal = Journal {
            live_bytes: 12 * 128,
            ..Journal::default()
        };
        if source != CausalObservationSource::External {
            journal.bridge = Some(causal_bridge::project(
                self,
                CausalObservationSource::Native,
            ));
            journal.defer_observations =
                source == CausalObservationSource::Merge || mode != CausalMode::Off;
        }
        self.journal = Some(Box::new(journal));
    }

    pub(crate) fn take_projection(&mut self) -> Option<CausalBridgeProjection> {
        let journal = self.journal.as_mut()?;
        let mut projection = journal.bridge.take()?;
        projection.observation_hash = journal.observations.finish();
        Some(projection)
    }

    pub(crate) fn flush_journal(&mut self, file: &mut TraceFile) -> Result<(), RuntimeError> {
        // An enclosing predicate can call other functions. Its handles must
        // remain valid until the outermost verification completes.
        if self.executable_metrics[0] != self.executable_metrics[2] {
            return Ok(());
        }
        let Some(mut j) = self.journal.take() else {
            return Ok(());
        };
        j.project(self, file)?;
        for (unit, e) in self.units.iter().zip(&self.evidence) {
            j.units.push(unit);
            match classify(unit["content"]["event_type"].as_str().unwrap()).1 {
                "VERIFIED" => j.verified += 1,
                "REJECTED" => j.rejected += 1,
                "COMPLETED" => j.completed += 1,
                _ => {}
            }
            if matches!(unit["kind"].as_str(), Some("HYPOTHESIS" | "VERIFICATION")) {
                j.hypotheses.push(&[
                    &unit["content"]["event_type"],
                    &unit["content"]["subject"],
                    &self.pool.values[e.value],
                ]);
            }
            file.append("reason_structure_trace.reason_units", unit, 0)?;
        }
        for row in self.evidence_views(&self.evidence, false) {
            file.append("reason_structure_trace.evidence", &row, 0)?;
        }
        for row in &self.execution_states {
            j.states.push(row);
            j.revisions.push(&[
                &row["revision"],
                &row["changed_fields"],
                &row["goal_status"],
            ]);
            file.append("reason_structure_trace.execution_states", row, 0)?;
        }
        for row in &self.execution_bindings {
            j.bindings.push(row);
            file.append("reason_structure_trace.execution_bindings", row, 0)?;
        }
        for row in &self.execution_relations {
            j.relations.push(row);
            file.append("reason_structure_trace.execution_relations", row, 0)?;
        }
        for row in self.unit_views(false) {
            j.executable.push(&row);
            file.append("reason_unit_trace.reason_units", &row, 0)?;
        }
        for row in self.evidence_views(&self.executable_evidence, false) {
            j.evidence.push(&row);
            file.append("reason_unit_trace.evidence", &row, 0)?;
        }
        for row in &self.executable_relations {
            j.links.push(row);
            file.append("reason_unit_trace.relations", row, 0)?;
        }
        for row in &self.executable_sequence {
            j.sequence.push(row);
        }
        for row in &self.executable_lifecycle {
            j.lifecycle.push(row);
        }
        if self.state_causality.enabled() {
            for unit in self.executable_units.drain(..) {
                j.live_bytes += unit.id.len() as u64 + 24;
                j.ru_ids.push(unit.id);
            }
            for evidence in self.executable_evidence.drain(..) {
                j.live_bytes += evidence.id.len() as u64 + 24;
                j.evidence_ids.push(evidence.id);
            }
        }
        self.charges = Default::default();
        self.units.clear();
        self.evidence.clear();
        self.execution_states.clear();
        self.execution_bindings.clear();
        self.execution_relations.clear();
        self.executable_units.clear();
        self.executable_evidence.clear();
        self.executable_relations.clear();
        self.executable_sequence.clear();
        self.executable_lifecycle.clear();
        self.pool = EvidencePool::default();
        self.journal = Some(j);
        Ok(())
    }
}
