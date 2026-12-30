//! Reduce an expression whose operands are ready. Scheduling and short
//! circuit decisions belong to the driver, never to the individual kernels.
use super::*;
impl Vm<'_> {
    pub(super) fn apply_expression(
        &self,
        expr: &Expr,
        env: &Env,
        mut args: std::vec::Drain<'_, Value>,
    ) -> Result<Value, RuntimeError> {
        match expr {
            Expr::Const { kind, value, .. } => const_value(kind, value),
            Expr::Local { name, slot, .. } => env
                .borrow()
                .get_slot(slot.get(), name)
                .cloned()
                .ok_or_else(|| {
                    RuntimeError::new("RT-NAME-001", format!("unknown runtime name: {name}"))
                }),

            Expr::Array { .. } => Ok(Value::Array(Rc::new(RefCell::new(args.collect())))),
            Expr::Struct {
                type_name, fields, ..
            } => Ok(Value::Struct(Rc::new(StructValue {
                type_name: type_name.clone(),
                fields: RefCell::new(fields.keys().cloned().zip(args).collect()),
            }))),
            Expr::Unary { operator, .. } => {
                let value = args.next().unwrap();
                match (operator.as_str(), value) {
                    ("Negate", Value::Int(v)) => v.checked_neg().map(Value::Int).ok_or_else(|| {
                        RuntimeError::new(
                            crate::numeric::OVERFLOW,
                            "integer negation overflows the 64-bit Int range",
                        )
                    }),
                    ("Negate", Value::Float(v)) => Ok(Value::Float(-v)),
                    ("Not", Value::Bool(v)) => Ok(Value::Bool(!v)),
                    (op, other) => Err(RuntimeError::new(
                        "RT-TYPE-001",
                        format!("unary {op} is not defined for {}", other.type_name()),
                    )),
                }
            }

            Expr::Binary { operator, .. } => {
                eval_binary(operator, args.next().unwrap(), args.next().unwrap())
            }
            Expr::Comparison { operator, .. } => {
                eval_comparison(operator, args.next().unwrap(), args.next().unwrap())
            }
            Expr::Logical { .. } => Ok(Value::Bool(as_bool(args.next_back().unwrap())?)),
            Expr::Index { .. } => index_value_lookup(args.next().unwrap(), args.next().unwrap()),
            Expr::Member { member, .. } => member_lookup(args.next().unwrap(), member),
            Expr::CallFunction { .. } | Expr::RelationFilter { .. } => {
                unreachable!("handled by expression driver")
            }
            Expr::CallTensor {
                function_id,
                source_span,
                ..
            } => {
                let values: Vec<Value> = args.collect();
                #[cfg(feature = "gpu")]
                if let Some(gpu) = &self.gpu {
                    gpu.set_span(source_span.as_ref());
                }
                self.prepare_tensor_budget();
                let result = crate::tensor_dispatch::dispatch(
                    function_id,
                    values.clone(),
                    &self.tensors,
                    #[cfg(feature = "gpu")]
                    self.gpu.as_ref(),
                )
                .map_err(|error| error.with_source_location(source_span.as_ref()))?;
                self.check_memory(Some(&result))?;
                if self.trace_enabled && !self.trace_suppressed.get() {
                    let ordinal = self.next_tensor();
                    let inputs: Vec<_> = values
                        .iter()
                        .map(|value| tensor_trace_value(value, &self.tensors.borrow()))
                        .collect();
                    let event = serde_json::json!({
                        "step_id": format!("step_{ordinal:04}"),
                        "operation_type": "standard_function_call",
                        "function_id": function_id,
                        "inputs": inputs,
                        "output": tensor_trace_value(&result, &self.tensors.borrow()),
                        "status": "success",
                        "diagnostics": [],
                        "operation_id": format!("op_tensor_call_{ordinal:03}"),
                        "semantic_operation": function_id,
                        "lowered_operations": [function_id],
                        "source_ref": source_span,
                    });
                    if self.retain_inline("tensor_trace", &event)? {
                        self.tensor_trace.borrow_mut().push(event);
                    }
                }
                Ok(result)
            }
            Expr::CallVision { function_id, .. } => {
                let values: Vec<Value> = args.collect();
                let (result, trace) = crate::vision_dispatch::call(
                    function_id,
                    &values,
                    &self.resource_root,
                    self.filesystem_read,
                    self.filesystem_write,
                )?;
                if self.retain_inline("vision_trace", &trace)? {
                    self.vision_trace.borrow_mut().push(trace);
                }
                Ok(result)
            }
            Expr::CallRuo { function_id, .. } => {
                let values: Vec<Value> = args.collect();
                let before = self
                    .budget
                    .ledger
                    .as_ref()
                    .map(|_| managed_memory::transaction_bytes(&values));
                let result = crate::ruo_dispatch::call(function_id, values.clone())?;
                if let (Some(l), Some(before)) = (&self.budget.ledger, before) {
                    let mut l = l.borrow_mut();
                    l.adjust(before, false);
                    l.adjust(managed_memory::transaction_bytes(&values), true);
                }
                for value in &values {
                    if matches!(value, Value::ReasonObject(_) | Value::ReasonTransaction(_)) {
                        self.trace_mutation(value, &[], None, value);
                    }
                    if let Value::ReasonTransaction(transaction) = value {
                        let owner =
                            Value::ReasonObject(transaction.borrow().snapshot.owner.clone());
                        self.trace_mutation(&owner, &[], None, &owner);
                    }
                }
                Ok(result)
            }
            Expr::CallOptimizer {
                function_id,
                source_span,
                ..
            } => {
                let values: Vec<Value> = args.collect();
                self.prepare_tensor_budget();
                let result = crate::optimizer_dispatch::dispatch(
                    function_id,
                    values,
                    &self.tensors,
                    #[cfg(feature = "gpu")]
                    self.gpu.as_ref(),
                )
                // Optimizer dispatch previously discarded the expression
                // span, making TSF-001 impossible to locate in source.
                .map_err(|error| {
                    RuntimeError::new(
                        &error.code,
                        format!("{} (while executing {function_id})", error.message),
                    )
                    .with_source_location(source_span.as_ref())
                })?;
                self.check_memory(Some(&result))?;
                Ok(result)
            }
            Expr::CallReasoning { function_id, .. } => {
                let argument = args.next().unwrap();
                let outcome = reasonscript_reasoning_core::execute(
                    function_id,
                    &to_json(&argument),
                    &self.backend,
                )
                .map_err(|error| RuntimeError::new(&error.code, error.message))?;
                if self.retain_inline("reasoning_trace", &outcome.trace)? {
                    self.reasoning_trace.borrow_mut().push(outcome.trace);
                }
                Ok(Value::Json(Rc::new(outcome.value)))
            }
            Expr::CallRelation { function_id, .. } => {
                let values: Vec<Value> = args.collect();
                crate::relation_dispatch::call(function_id, values)
            }
            Expr::ArrayBuilder { .. } => Ok(Value::ArrayBuilder(Rc::new(RefCell::new(
                crate::value::ArrayBuilder {
                    items: Some(Vec::new()),
                },
            )))),

            Expr::CallArrayBuilder {
                method,
                arguments: params,
                ..
            } => {
                let owner = args.next().unwrap();
                let Value::ArrayBuilder(builder) = &owner else {
                    unreachable!("validated builder")
                };
                match (method.as_str(), params.as_slice()) {
                    ("append", [_]) => {
                        let value = args.next().unwrap().deep_clone();
                        // Evaluating the item can finish an alias of this builder.
                        let length = builder
                            .borrow()
                            .items
                            .as_ref()
                            .ok_or_else(|| {
                                RuntimeError::new(
                                    "COLL-005",
                                    "ArrayBuilder has already been finished",
                                )
                            })?
                            .len()
                            + 1;
                        self.trace_mutation(
                            &owner,
                            &["array_builder".to_owned(), "length".to_owned()],
                            None,
                            &Value::Int(length as i64),
                        );
                        if let Some(l) = &self.budget.ledger {
                            l.borrow_mut().slot(&value, true);
                        }
                        builder.borrow_mut().items.as_mut().unwrap().push(value);
                        self.builder_appends.set(self.builder_appends.get() + 1);
                        Ok(Value::Null)
                    }
                    ("finish", []) => {
                        self.trace_mutation(
                            &owner,
                            &["array_builder".to_owned(), "length".to_owned()],
                            None,
                            &Value::Int(0),
                        );
                        self.trace_mutation(
                            &owner,
                            &["array_builder".to_owned(), "finished".to_owned()],
                            None,
                            &Value::Bool(true),
                        );
                        let items = builder.borrow_mut().items.take().unwrap();
                        if let Some(l) = &self.budget.ledger {
                            let mut l = l.borrow_mut();
                            for item in &items {
                                l.slot(item, false);
                            }
                        }
                        Ok(Value::Array(Rc::new(RefCell::new(items))))
                    }
                    _ => Err(RuntimeError::new(
                        "COLL-001",
                        "invalid builder method or argument count",
                    )),
                }
            }

            Expr::CallSemanticEvent { .. } => {
                let values: Vec<Value> = args.collect();
                let Value::String(event_type) = &values[0] else {
                    return Err(RuntimeError::new(
                        "REASON-EVENT-001",
                        "event type must be a string",
                    ));
                };
                self.semantic_event(
                    event_type,
                    to_json(&values[1]),
                    to_json(&values[2]),
                    serde_json::json!([]),
                    serde_json::json!({}),
                    ReasonUnitSource::LegacyReasoningEvent,
                )
            }
            Expr::CallArrayAppend { .. } => {
                let collection_value = args.next().unwrap();

                let item_value = args.next().unwrap();
                match collection_value {
                    Value::Array(items) => {
                        let mut new_items = items.borrow().clone();
                        new_items.push(item_value.deep_clone());
                        Ok(Value::Array(Rc::new(RefCell::new(new_items))))
                    }
                    other => Err(RuntimeError::new(
                        "RT-CALL-002",
                        format!(
                            "array.append first argument must be an array, got {}",
                            other.type_name()
                        ),
                    )),
                }
            }
            Expr::CallArrayPrepend { .. } => {
                let collection_value = args.next().unwrap();

                let item_value = args.next().unwrap();
                match collection_value {
                    Value::Array(items) => {
                        let mut new_items = items.borrow().clone();
                        new_items.insert(0, item_value.deep_clone());
                        Ok(Value::Array(Rc::new(RefCell::new(new_items))))
                    }
                    other => Err(RuntimeError::new(
                        "RT-CALL-002",
                        format!(
                            "array.prepend first argument must be an array, got {}",
                            other.type_name()
                        ),
                    )),
                }
            }
            Expr::CallArrayConcat { .. } => {
                let left_value = args.next().unwrap();

                let right_value = args.next().unwrap();
                match (left_value, right_value) {
                    (Value::Array(left_items), Value::Array(right_items)) => {
                        let mut new_items = left_items.borrow().clone();
                        new_items.extend(right_items.borrow().iter().cloned());
                        Ok(Value::Array(Rc::new(RefCell::new(new_items))))
                    }
                    (left, right) => Err(RuntimeError::new(
                        "RT-CALL-006",
                        format!(
                            "array.concat arguments must be arrays, got {} and {}",
                            left.type_name(),
                            right.type_name()
                        ),
                    )),
                }
            }
            Expr::CallString { function_id, .. } => {
                let values: Vec<Value> = args.collect();
                crate::string_dispatch::call(function_id, values)
            }
            Expr::CallFoundation { function_id, .. } => {
                let values: Vec<Value> = args.collect();
                let context = crate::foundation_dispatch::FoundationContext {
                    resource_root: &self.resource_root,
                    filesystem_write: self.filesystem_write,
                    max_sequence_elements: self.sequence_limit(),
                    max_artifact_bytes: self.max_artifact_text_bytes,
                };
                let result = crate::foundation_dispatch::call_controlled(
                    function_id,
                    values,
                    &context,
                    &self.budget.control,
                )
                .map_err(|error| match self.budget.memory_limit {
                    Some(limit)
                        if error.code == "SEQ-005"
                            && context.max_sequence_elements < self.max_sequence_elements =>
                    {
                        managed_memory::exceeded(limit)
                    }
                    _ => error,
                })?;
                if function_id == "sequence.range" {
                    self.check_memory(Some(&result))?;
                }
                if self.trace_enabled
                    && !self.trace_suppressed.get()
                    && function_id.starts_with("complex.")
                {
                    let sequence = self.next_complex();
                    let event = serde_json::json!({"sequence": sequence, "operation": function_id,
                        "result": crate::foundation_dispatch::serialize_json(&result)?});
                    if self.retain_inline("complex_trace", &event)? {
                        self.complex_trace.borrow_mut().push(event);
                    }
                }
                Ok(result)
            }
            Expr::CallConsole { function_id, .. } => {
                let values: Vec<Value> = args.collect();
                crate::console_dispatch::dispatch(function_id, &values, &self.console_events)
            }
            Expr::CallCast { name, .. } => crate::numeric::cast(name, args.next().unwrap()),
            Expr::EnumValue {
                enum_name,
                variant_name,
                ..
            } => Ok(Value::Enum {
                enum_name: Rc::from(enum_name.as_str()),
                variant_name: Rc::from(variant_name.as_str()),
            }),

            Expr::OptionalSome { .. } => Ok(Value::Optional(Some(Box::new(args.next().unwrap())))),
            Expr::OptionalNone { .. } => Ok(Value::Optional(None)),
            Expr::Assert { .. } => match args.next().unwrap() {
                Value::Bool(true) => Ok(Value::Null),
                Value::Bool(false) => Err(RuntimeError::new("TEST-ASSERT-001", "assertion failed")),
                other => Err(RuntimeError::new(
                    "RT-TYPE-001",
                    format!("assert() argument must be Bool, got {}", other.type_name()),
                )),
            },
            Expr::AssertEq { .. } => {
                let actual_value = args.next().unwrap();
                let expected_value = args.next().unwrap();
                if actual_value == expected_value {
                    Ok(Value::Null)
                } else {
                    Err(RuntimeError::new(
                        "TEST-ASSERT-001",
                        format!("assertion failed: expected {expected_value}, got {actual_value}"),
                    ))
                }
            }
        }
    }
}
