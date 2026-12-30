//! Iterative evaluation of one IR expression. Callers suspend only when a
//! user function yields to the VM scheduler. No expression polls a child.
use super::*;
use crate::ir::Children;
#[path = "filter_eval.rs"]
mod filter;
use filter::Filter;

#[derive(Clone, Copy, Default)]
enum ArrayTarget {
    #[default]
    Array,
    Collection(bool),
    Pair,
}

struct EvalFrame<'a> {
    target: ArrayTarget,
    expr: &'a Expr,
    children: Children<'a>,
    base: usize,
    roots: usize,
    entered: bool,
    mark: Option<usize>,
}

impl<'a> EvalFrame<'a> {
    fn new(expr: &'a Expr, base: usize, roots: usize) -> Self {
        Self {
            target: ArrayTarget::Array,
            expr,
            children: expr.children(),
            base,
            roots,
            entered: false,
            mark: None,
        }
    }

    // Match the logical lifetime of operands used by the memory ledger and
    // tensor collector. The last operand of a binary op is consumed directly.
    fn retain(&self, index: usize) -> bool {
        match self.expr {
            Expr::Array { .. }
            | Expr::Struct { .. }
            | Expr::CallTensor { .. }
            | Expr::CallVision { .. }
            | Expr::CallRuo { .. }
            | Expr::CallOptimizer { .. }
            | Expr::CallRelation { .. }
            | Expr::CallSemanticEvent { .. }
            | Expr::CallString { .. }
            | Expr::CallFoundation { .. }
            | Expr::CallConsole { .. }
            | Expr::CallFunction { .. } => true,
            Expr::Binary { .. }
            | Expr::Comparison { .. }
            | Expr::Index { .. }
            | Expr::RelationFilter { .. }
            | Expr::CallArrayBuilder { .. }
            | Expr::CallArrayAppend { .. }
            | Expr::CallArrayPrepend { .. }
            | Expr::CallArrayConcat { .. }
            | Expr::AssertEq { .. } => index == 0,
            _ => false,
        }
    }

    fn next(&mut self, args: &[Value]) -> Result<Option<&'a Expr>, RuntimeError> {
        if args.len() == 1 {
            match self.expr {
                Expr::Logical { operator, .. } => {
                    let left = as_bool(args[0].clone())?;
                    let skip_right = if operator == "And" { !left } else { left };
                    if skip_right {
                        return Ok(None);
                    }
                }
                Expr::CallReasoning { .. } => return Ok(None),
                Expr::CallArrayBuilder {
                    method, arguments, ..
                } => {
                    let Value::ArrayBuilder(builder) = &args[0] else {
                        return Err(RuntimeError::new(
                            "COLL-004",
                            "builder method requires an ArrayBuilder",
                        ));
                    };
                    if builder.borrow().items.is_none() {
                        return Err(RuntimeError::new(
                            "COLL-005",
                            "ArrayBuilder has already been finished",
                        ));
                    }
                    if !matches!(
                        (method.as_str(), arguments.len()),
                        ("append", 1) | ("finish", 0)
                    ) {
                        return Err(RuntimeError::new(
                            "COLL-001",
                            "invalid builder method or argument count",
                        ));
                    }
                }
                _ => {}
            }
        }
        Ok(self.children.next())
    }
}

impl Vm<'_> {
    pub(super) async fn eval_expr(
        &self,
        expr: &Expr,
        env: &Env,
        call_depth: u32,
    ) -> Result<Value, RuntimeError> {
        let guard = TempRootGuard::new(self);
        let mut stack = vec![EvalFrame::new(expr, 0, guard.initial_len)];
        let result = self.drive_expression(&mut stack, env, call_depth).await;
        result.map_err(|error| {
            let span = stack.iter().rev().find_map(|f| f.expr.source_span());
            error.with_source_location(span)
        })
    }

    async fn drive_expression(
        &self,
        stack: &mut Vec<EvalFrame<'_>>,
        env: &Env,
        call_depth: u32,
    ) -> Result<Value, RuntimeError> {
        let mut operands = Vec::<Value>::new();
        // Predicates are validated to exclude calls and further filters.
        // A filter in the source completes before the outer filter starts.
        let mut filter: Option<Filter> = None;
        loop {
            self.budget.control.check()?;
            let depth = stack.len();
            let frame = stack.last_mut().unwrap();
            let mut cached = None;
            if !frame.entered {
                frame.entered = true;
                let mut replay = false;
                if self.budget.checkpointing && filter.is_none() {
                    (frame.mark, cached, replay) = self.enter_expression(call_depth);
                }
                if !replay {
                    self.budget.expression.enter(depth as u64)?;
                }
                if cached.is_none() {
                    self.validate_expression(frame.expr, call_depth)?;
                }
            }

            let base = frame.base;
            let value = if let Some(value) = cached {
                value
            } else {
                let next = match frame.expr {
                    Expr::RelationFilter { predicate, .. } if operands.len() > base => {
                        if filter.is_none() {
                            filter = Some(Filter::new(&operands[base], env)?);
                        }
                        let state = filter.as_mut().unwrap();
                        if operands.len() > base + 1 {
                            state.accept(self, operands.pop().unwrap())?;
                        }
                        if state.advance(self, frame.expr)? {
                            Some(predicate.as_ref())
                        } else {
                            None
                        }
                    }
                    _ => frame.next(&operands[base..])?,
                };
                if let Some(child) = next {
                    let mut next =
                        EvalFrame::new(child, operands.len(), self.temporary_roots.borrow().len());
                    // Fuse only literal arrays, never a local or a function result:
                    // externally shared pairs must still be detached on import.
                    if matches!(child, Expr::Array { .. }) {
                        next.target = match frame.expr {
                            Expr::CallFunction {
                                native_collection: true,
                                name,
                                ..
                            } => match name.as_str() {
                                "__native.collections::keys" => ArrayTarget::Collection(true),
                                "__native.collections::items" => ArrayTarget::Collection(false),
                                _ => ArrayTarget::Array,
                            },
                            _ if matches!(frame.target, ArrayTarget::Collection(true)) => {
                                ArrayTarget::Pair
                            }
                            _ => ArrayTarget::Array,
                        };
                    }
                    stack.push(next);
                    continue;
                }
                let result = match frame.target {
                    ArrayTarget::Pair => {
                        Value::MapEntry(Rc::new(RefCell::new(operands.drain(base..).collect())))
                    }
                    ArrayTarget::Collection(map) => {
                        use crate::collection::Collection;
                        // The temporary roots already pay for the incoming slots
                        // and pair payloads. Only the index and headers are new.
                        let n = operands.len() - base;
                        self.reserve_edit(
                            2 * managed_memory::HEADER
                                + managed_memory::SLOT
                                + Collection::index_bytes(n),
                        )?;
                        let c =
                            Collection::from_values(map, operands.drain(base..).map(Ok), || {
                                self.budget.charge()
                            })?;
                        Value::Collection(Rc::new(RefCell::new(c)))
                    }
                    ArrayTarget::Array => match frame.expr {
                        Expr::CallFunction {
                            name,
                            native_collection,
                            ..
                        } => {
                            let args = operands.split_off(base);
                            if *native_collection {
                                self.collection_call(name, &args)?
                            } else {
                                self.call_function(name, args).await?
                            }
                        }
                        Expr::RelationFilter { binding, .. } => {
                            operands.truncate(base);
                            filter.take().unwrap().finish(self, binding)?
                        }
                        _ => {
                            let scope = filter.as_ref().map_or(env, |f| &f.scoped);
                            self.apply_expression(frame.expr, scope, operands.drain(base..))?
                        }
                    },
                };
                #[cfg(feature = "gpu")]
                self.budget.check_gpu()?;
                self.release_roots(frame.roots);
                self.budget.control.check()?;
                self.check_memory(Some(&result))?;
                if let Some(mark) = frame.mark {
                    self.complete_expression(call_depth, mark, &result);
                }
                result
            };
            stack.pop();
            let Some(parent) = stack.last() else {
                return Ok(value);
            };
            if parent.retain(operands.len() - parent.base) {
                self.push_temporary_root(&value);
            }
            operands.push(value);
        }
    }

    fn validate_expression(&self, expr: &Expr, call_depth: u32) -> Result<(), RuntimeError> {
        match expr {
            Expr::CallFunction {
                name,
                arguments,
                native_collection: true,
                ..
            } => {
                let arity = match name.strip_prefix("__native.collections::") {
                    Some("rows" | "keys" | "items") => 1,
                    Some(
                        "pair" | "same" | "map.remove" | "map.contains" | "set.add" | "set.remove"
                        | "set.contains",
                    ) => 2,
                    Some("map.insert") => 3,
                    _ => {
                        return Err(RuntimeError::new(
                            "RT-COLLECTION-002",
                            "invalid native collection operation",
                        ))
                    }
                };
                if arguments.len() != arity {
                    return Err(RuntimeError::new(
                        "RT-CALL-002",
                        "collection argument count mismatch",
                    ));
                }
                Ok(())
            }
            Expr::CallFunction {
                name, arguments, ..
            } => self.validate_call(name, arguments, call_depth),
            Expr::RelationFilter { predicate, .. } => {
                let mut pending = vec![predicate.as_ref()];
                while let Some(node) = pending.pop() {
                    self.budget.control.check()?;
                    match node {
                        Expr::Const { .. }
                        | Expr::Local { .. }
                        | Expr::Unary { .. }
                        | Expr::Binary { .. }
                        | Expr::Comparison { .. }
                        | Expr::Logical { .. }
                        | Expr::Member { .. }
                        | Expr::Index { .. } => pending.extend(node.children()),
                        _ => {
                            return Err(RuntimeError::new(
                                "REL-PRED-002",
                                "calls and side effects are not allowed in a relation predicate",
                            ))
                        }
                    }
                }
                Ok(())
            }
            Expr::CallSemanticEvent {
                function_id,
                arguments,
                ..
            } if function_id != "reasoning.event" || arguments.len() != 3 => {
                Err(RuntimeError::new(
                    "REASON-EVENT-001",
                    "reasoning.event expects type, subject, evidence",
                ))
            }
            Expr::CallReasoning { arguments, .. } if arguments.is_empty() => Err(
                RuntimeError::new("RV-5", "RuntimeCallArgumentCountMismatch"),
            ),
            _ => Ok(()),
        }
    }
}

#[derive(Default)]
pub(super) struct ExpressionBudget {
    depth: Option<u64>,
    limit: Option<u64>,
    pub(super) used: Cell<u64>,
    pub(super) peak: Cell<u64>,
}

impl ExpressionBudget {
    pub(super) fn reset(&self) {
        self.used.set(0);
        self.peak.set(0);
    }
    pub(super) fn enabled(&self) -> bool {
        self.depth.is_some() || self.limit.is_some()
    }
    fn enter(&self, depth: u64) -> Result<(), RuntimeError> {
        if !self.enabled() {
            return Ok(());
        }
        if self.depth.is_some_and(|limit| depth > limit) {
            return Err(RuntimeError::new(
                "RT-BUDGET-004",
                format!("max_expression_depth exceeded at depth {depth}"),
            ));
        }
        let used = self.used.get();
        if self.limit.is_some_and(|limit| used >= limit) {
            return Err(RuntimeError::new(
                "RT-BUDGET-005",
                format!("max_expression_steps exhausted after {used} expressions"),
            ));
        }
        self.used.set(used.saturating_add(1));
        self.peak.set(self.peak.get().max(depth));
        Ok(())
    }
    pub(super) fn metrics(&self, metrics: &mut serde_json::Value) {
        if self.enabled() {
            metrics["expression_steps"] = self.used.get().into();
            metrics["peak_expression_depth"] = self.peak.get().into();
        }
    }
}

impl Vm<'_> {
    /// Depth is per expression tree. Steps are shared across the invocation.
    pub fn configure_expression_budget(&mut self, depth: Option<u64>, steps: Option<u64>) {
        self.budget.expression.depth = depth;
        self.budget.expression.limit = steps;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_right_operands_on_small_native_stack() {
        std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(check_deep_expression)
            .unwrap()
            .join()
            .unwrap();
    }

    fn check_deep_expression() {
        // Construct IR directly to isolate layout and evaluation from
        // transport JSON's independent nesting limit.
        const N: u64 = 50_000;
        let one = || Expr::Const {
            kind: "int".into(),
            value: 1.into(),
            source_span: None,
        };
        let mut tree = one();
        for _ in 0..N {
            tree = Expr::Binary {
                operator: "Add".into(),
                left: Box::new(one()),
                right: Box::new(tree),
                source_span: None,
            };
        }
        let mut program = crate::decode(
            r#"{
                "schema":"reason-computation-ir/0.2","calculations":["A"],
                "functions":[{"id":"A","parameters":[],"entry_block":"a","blocks":[
                  {"id":"a","instructions":[],"terminator":{"kind":"result","value":{"op":"const","kind":"int","value":0}}}
                ]}]
            }"#,
        ).unwrap();
        program.functions[0].blocks[0].terminator = Terminator::Result { value: tree };
        let mut vm = Vm::new(&program);
        vm.configure_expression_budget(Some(N + 1), Some(2 * N + 1));
        let answer = vm.run_calculations(&program);
        let depth = vm.budget.expression.peak.get();
        let steps = vm.budget.expression.used.get();
        vm.configure_expression_budget(Some(N), None);
        let too_deep = vm.run_calculations(&program);
        let roots = vm.temporary_roots.borrow().len();
        drop(vm);
        // The synthetic tree's Box destructor is independent of the VM.
        let Terminator::Result { mut value } = program
            .functions
            .pop()
            .unwrap()
            .blocks
            .pop()
            .unwrap()
            .terminator
        else {
            unreachable!()
        };
        while let Expr::Binary { right, .. } = value {
            value = *right;
        }
        assert_eq!(answer.unwrap()[0].1, Value::Int((N + 1) as i64));
        assert_eq!((depth, steps), (N + 1, 2 * N + 1));
        assert_eq!(too_deep.unwrap_err().code, "RT-BUDGET-004");
        assert_eq!(roots, 0);
    }
}
