//! Predicate evaluation borrows the same VM operand stack as its source.
use super::*;
use crate::reason_structure::ExecutableHandle;
pub(super) struct Filter {
    pub scoped: Env,
    rows: Rc<RefCell<Vec<Value>>>,
    kept: Vec<Value>,
    removed: Vec<usize>,
    next: usize,
    verification: Option<ExecutableHandle>,
}
impl Filter {
    pub fn new(source: &Value, env: &Env) -> Result<Self, RuntimeError> {
        let Value::Array(rows) = source else {
            return Err(RuntimeError::new(
                "REL-004",
                "Relation function requires Array<Struct>",
            ));
        };
        let scoped = Rc::new(RefCell::new(env.borrow().clone()));
        let row_count = rows.borrow().len();

        Ok(Self {
            scoped,
            rows: rows.clone(),
            kept: Vec::with_capacity(row_count),
            removed: Vec::new(),
            next: 0,
            verification: None,
        })
    }
    pub fn advance(&mut self, vm: &Vm, expr: &Expr) -> Result<bool, RuntimeError> {
        let Expr::RelationFilter {
            binding,
            binding_slot,
            ..
        } = expr
        else {
            unreachable!()
        };
        let index = self.next;
        if index == self.rows.borrow().len() {
            return Ok(false);
        }
        self.next += 1;
        let rows = &self.rows;
        let scoped = &self.scoped;
        let current = rows.borrow()[index].clone();
        let row = &current;
        if !matches!(row, Value::Struct(_)) {
            return Err(RuntimeError::new(
                "REL-004",
                "Relation function requires Array<Struct>",
            ));
        }
        let subject = to_json(row);
        let hypothesis = vm.reason_structure.borrow_mut().begin_executable(
            ExecutableKind::Hypothesis,
            ReasonUnitSource::Runtime,
            "CANDIDATE_ADOPTED",
            subject.clone(),
            serde_json::json!({"candidate_index": index}),
        );
        let hypothesis_ref = vm.reason_structure.borrow().executable_ref(&hypothesis);
        vm.reason_structure
            .borrow_mut()
            .finish_executable(
                hypothesis,
                TerminalStatus::Completed,
                serde_json::json!({"adopted": true}),
                Some("CANDIDATE_ADOPTED"),
                subject.clone(),
            )
            .map_err(|code| RuntimeError::new(code, "invalid Reason Unit lifecycle transition"))?;
        let verification = vm.reason_structure.borrow_mut().begin_executable(
            ExecutableKind::Verification,
            ReasonUnitSource::Runtime,
            "CANDIDATE_PREDICATE",
            subject,
            serde_json::json!({"candidate_index": index}),
        );
        let verification_ref = vm.reason_structure.borrow().executable_ref(&verification);
        if let (Some(hypothesis_ref), Some(verification_ref)) = (hypothesis_ref, verification_ref) {
            let evidence_ref = vm
                .reason_structure
                .borrow()
                .evidence_ref_for_ru(&hypothesis_ref)
                .ok_or_else(|| {
                    RuntimeError::new("CAUSAL-BRIDGE-001", "candidate Evidence was not recorded")
                })?;
            vm.reason_structure
                .borrow_mut()
                .record_reason_relation("REQUIRES", &verification_ref, &evidence_ref)
                .map_err(|code| RuntimeError::new(code, "invalid native causal relation"))?;
        } else {
            vm.reason_structure
                .borrow_mut()
                .record_reason_relation("REQUIRES", "", "")
                .map_err(|code| RuntimeError::new(code, "invalid native causal relation"))?;
        }
        scoped
            .borrow_mut()
            .set_slot(binding_slot.get(), binding, row.clone());
        vm.relation_rows_scanned
            .set(vm.relation_rows_scanned.get() + 1);

        self.verification = verification;
        Ok(true)
    }
    pub fn accept(&mut self, vm: &Vm, accepted: Value) -> Result<(), RuntimeError> {
        let index = self.next - 1;
        let current = self.rows.borrow()[index].clone();
        let row = &current;
        let verification = self.verification.take();
        match accepted {
            Value::Bool(true) => {
                self.kept.push(row.clone());
                vm.reason_structure
                    .borrow_mut()
                    .finish_executable(
                        verification,
                        TerminalStatus::Verified,
                        serde_json::json!({"accepted": true}),
                        Some("FACTOR_CONFIRMED"),
                        to_json(row),
                    )
                    .map_err(|code| {
                        RuntimeError::new(code, "invalid Reason Unit lifecycle transition")
                    })?;
            }
            Value::Bool(false) => {
                self.removed.push(index);
                vm.reason_structure
                    .borrow_mut()
                    .finish_executable(
                        verification,
                        TerminalStatus::Rejected,
                        serde_json::json!({"accepted": false}),
                        Some("NOT_DIVISIBLE"),
                        to_json(row),
                    )
                    .map_err(|code| {
                        RuntimeError::new(code, "invalid Reason Unit lifecycle transition")
                    })?;
            }
            _ => {
                return Err(RuntimeError::new(
                    "REL-PRED-003",
                    "relation predicate must return Bool",
                ))
            }
        }
        vm.flush_reasoning()?;

        Ok(())
    }
    pub fn finish(self, vm: &Vm, binding: &str) -> Result<Value, RuntimeError> {
        let Self {
            kept,
            removed,
            next: row_count,
            ..
        } = self;
        let accepted_count = kept.len() as u64;
        if accepted_count > 0 && vm.reason_structure.borrow().reasoning_state_enabled() {
            let goal = vm.reason_structure.borrow_mut().begin_executable(
                ExecutableKind::GoalEvaluation,
                ReasonUnitSource::Runtime,
                "FILTER_GOAL",
                serde_json::json!({"accepted_count": accepted_count}),
                serde_json::json!({"source": binding}),
            );
            vm.reason_structure
                .borrow_mut()
                .finish_executable(
                    goal,
                    TerminalStatus::Verified,
                    serde_json::json!({"goal_status": "REACHED"}),
                    Some("GOAL_CONFIRMED"),
                    serde_json::json!({"accepted_count": accepted_count}),
                )
                .map_err(|code| {
                    RuntimeError::new(code, "invalid Reason Unit lifecycle transition")
                })?;
            let termination = vm.reason_structure.borrow_mut().begin_executable(
                ExecutableKind::TerminationCheck,
                ReasonUnitSource::Runtime,
                "FILTER_TERMINATION",
                serde_json::json!({"accepted_count": accepted_count}),
                serde_json::json!({"source": binding}),
            );
            vm.reason_structure
                .borrow_mut()
                .finish_executable(
                    termination,
                    TerminalStatus::Completed,
                    serde_json::json!({"goal_status": "REACHED"}),
                    None,
                    serde_json::Value::Null,
                )
                .map_err(|code| {
                    RuntimeError::new(code, "invalid Reason Unit lifecycle transition")
                })?;
            vm.flush_reasoning()?;
        }
        if !removed.is_empty() {
            vm.semantic_event("CANDIDATE_PRUNED", serde_json::json!(binding), serde_json::Value::Null,
                        serde_json::json!(removed), serde_json::json!({"before_count": row_count, "after_count": kept.len(), "removed_count": removed.len()}), ReasonUnitSource::Runtime)?;
        }
        Ok(Value::Array(Rc::new(RefCell::new(kept))))
    }
}
