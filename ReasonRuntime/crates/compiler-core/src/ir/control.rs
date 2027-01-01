//! Build blocks in declaration order, reserving merge and loop targets before
//! descending into a body. Optimizations run only after all paths type-check.
mod optimize;
mod pattern;
use super::{Context, Typed};
use crate::parser::{Declaration, Expr, Loop, Statement, Type};
use crate::{Diagnostic, Token};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

#[derive(Serialize)]
struct Block {
    id: String,
    instructions: Vec<Value>,
    terminator: Value,
}

#[derive(Default, Clone)]
pub(super) struct Scope<'a> {
    pub(super) bindings: HashMap<&'a str, Type>,
    pub(super) immutable: HashSet<&'a str>,
}

struct Targets {
    start: usize,
    after: usize,
    trace: String,
}

struct Builder<'b, 'm, 'a> {
    ctx: &'b Context<'m, 'a>,
    declaration: &'b Declaration<'a>,
    calculations: &'b HashMap<&'b str, Type>,
    function: bool,
    result: Option<Type>,
    id: String,
    blocks: Vec<Block>,
    current: usize,
}

impl<'a> Context<'_, 'a> {
    pub(super) fn body(
        &self,
        decl: &Declaration<'a>,
        function: bool,
        names: &HashMap<&str, Type>,
    ) -> Result<(Value, Type), Diagnostic> {
        let name = decl.name.value;
        let id = if function {
            format!("fn.{name}")
        } else {
            name.to_owned()
        };
        let trace = if function {
            format!("fn.{}", name.rsplit("::").next().unwrap())
        } else {
            id.clone()
        };
        let mut builder = Builder {
            ctx: self,
            declaration: decl,
            calculations: names,
            function,
            result: None,
            id,
            blocks: vec![],
            current: 0,
        };
        let mut scope = Scope::default();
        let mut parameters = Vec::new();
        for (param, ty) in &decl.parameters {
            parameters.push(param.value);
            scope.bindings.insert(param.value, ty.clone());
            scope.immutable.insert(param.value);
        }
        builder.block("entry");
        if decl.public {
            for (param, ty) in &decl.parameters {
                if let Some(check) = ty.unique() {
                    let value = json!({"op":"local","name":param.value});
                    builder.assign(param.value, self.helpers.call(check, vec![value]));
                }
            }
        }
        if !builder.statements(&decl.body, scope, None, &trace, true)? {
            let message = if function {
                "FN-010 FCF-001 Not all execution paths return"
            } else {
                "CAL-010 calculation requires a terminal ResultStatementNode"
            };
            return Err(decl.name.error("TYP-0001", message));
        }
        if builder.open() {
            builder.terminate(json!({"kind":"trap","code":"IR-NO-VALUE","message":format!("{} completed without result/return",builder.id)}));
        }
        if self.templates.is_some() {
            optimize::run(&mut builder.blocks);
        }
        let ty = builder.result.expect("all paths return a value");
        Ok((
            json!({"id":builder.id,"parameters":parameters,"entry_block":builder.blocks[0].id,"blocks":builder.blocks}),
            ty,
        ))
    }
}

impl<'a> Builder<'_, '_, 'a> {
    fn block(&mut self, hint: &str) -> usize {
        let index = self.blocks.len();
        self.blocks.push(Block {
            id: format!("{}.{hint}_{}", self.id, index + 1),
            instructions: vec![],
            terminator: Value::Null,
        });
        index
    }
    fn open(&self) -> bool {
        self.blocks[self.current].terminator.is_null()
    }
    fn emit(&mut self, value: Value) {
        if self.open() {
            self.blocks[self.current].instructions.push(value);
        }
    }
    fn terminate(&mut self, value: Value) {
        if self.open() {
            self.blocks[self.current].terminator = value;
        }
    }
    fn jump(&mut self, target: usize) {
        self.terminate(json!({"kind":"jump","target":self.blocks[target].id}));
    }
    fn branch(&mut self, test: Value, yes: usize, no: usize) {
        self.terminate(json!({"kind":"branch","condition":test,"then":self.blocks[yes].id,"else":self.blocks[no].id}));
    }
    fn assign(&mut self, name: &str, value: Value) {
        self.emit(json!({"op":"assign","target":name,"expr":value}));
    }
    fn evaluate(&self, expr: &Expr<'a>, scope: &Scope) -> Result<Typed, Diagnostic> {
        let expanded;
        let expr = if let Some(templates) = &self.ctx.templates {
            expanded = templates.apply(expr, self.declaration.name)?;
            &expanded
        } else {
            expr
        };
        self.ctx.expression(expr, self.calculations, scope)
    }
    fn condition(&self, at: Token, test: &Expr<'a>, scope: &Scope) -> Result<Value, Diagnostic> {
        let value = self.evaluate(test, scope)?;
        if !matches!(value.ty, Type::Bool | Type::Scalar) {
            let msg = if self.function {
                "CV-1 FCF-004 condition must be Bool"
            } else {
                "CV-1 ConditionMustBeBoolean"
            };
            return Err(at.error("TYP-0001", msg));
        }
        Ok(value.ir)
    }
    fn binding(
        &mut self,
        scope: &mut Scope<'a>,
        name: Token<'a>,
        declare: bool,
        annotation: Option<Type>,
        expr: &Expr<'a>,
    ) -> Result<(), Diagnostic> {
        let target = name.value;
        let expected = if declare {
            if scope.bindings.contains_key(target) {
                let code = if self.function { "FN-021" } else { "CAL-021" };
                return Err(name.error("TYP-0001", format!("{code} duplicate binding: {target}")));
            }
            annotation
        } else {
            if scope.immutable.contains(target) {
                return Err(name.error(
                    "TYP-0001",
                    format!("CONST-001 cannot assign to constant: {target}"),
                ));
            }
            let code = if self.function { "FN-020" } else { "CAL-020" };
            Some(scope.bindings.get(target).cloned().ok_or_else(|| {
                name.error(
                    "TYP-0001",
                    format!("{code} undefined assignment target: {target}"),
                )
            })?)
        };
        if expected.is_none() {
            check_none(expr)?;
        }
        let value = self.evaluate(expr, scope)?;
        if let Some(expected) = &expected {
            self.ctx.check_type(expected, name)?;
            expected.require(&value.ty, name, "TYP-0001", "TYPE-V003 assignment mismatch")?;
        }
        scope.bindings.insert(target, expected.unwrap_or(value.ty));
        self.assign(target, value.ir);
        Ok(())
    }

    // A transfer ends this block, but does not guarantee a function return.
    fn statements(
        &mut self,
        body: &[Statement<'a>],
        mut scope: Scope<'a>,
        targets: Option<&Targets>,
        trace: &str,
        allow_result: bool,
    ) -> Result<bool, Diagnostic> {
        let mut returns = false;
        let mut dead_tail = None;
        if !self.function
            && body
                .iter()
                .filter(|s| matches!(s, Statement::Exit(..)))
                .count()
                > 1
        {
            return Err(self.declaration.name.error(
                "TYP-0001",
                "CAL-011 calculation path contains multiple ResultStatementNode values",
            ));
        }
        for (index, stmt) in body.iter().enumerate() {
            if returns && self.function {
                return Err(self
                    .declaration
                    .name
                    .error("TYP-0001", "FCF-002 unreachable statement"));
            }
            // Statements after a transfer are still type-checked, but do not
            // contribute blocks, values or numbering to the emitted graph.
            if !self.open() && dead_tail.is_none() {
                dead_tail = Some((self.current, self.blocks.len(), self.result.clone()));
            }
            returns = false;
            match stmt {
                Statement::Assign {
                    name,
                    declare,
                    annotation,
                    value,
                } => self.binding(&mut scope, *name, *declare, annotation.clone(), value)?,
                Statement::Eval(expr) => {
                    let eval = self.evaluate(expr, &scope)?;
                    self.emit(json!({"op":"expr","expr":eval.ir}));
                }
                Statement::Update(name, target, value) => {
                    let field = matches!(target, Expr::Member(..));
                    let (code, kind) = if field {
                        ("TV-10", "field")
                    } else {
                        ("CV5-9", "collection")
                    };
                    if scope.immutable.contains(name.value) {
                        return Err(name.error(
                            "TYP-0001",
                            format!("{code} CannotModifyConstant: {}", name.value),
                        ));
                    }
                    if !scope.bindings.contains_key(name.value) {
                        return Err(name.error(
                            "TYP-0001",
                            format!("{code} unknown {kind} assignment target: {}", name.value),
                        ));
                    }
                    let mut place = match target {
                        Expr::Binary(op, base, key) if op.value == "[" => {
                            let collection = self.evaluate(base, &scope)?;
                            if matches!(collection.ty, Type::Tuple(_)) {
                                return Err(
                                    name.error("TYP-0001", "CV5-9 tuple slots are read-only")
                                );
                            }
                            self.ctx
                                .index(*op, collection, self.evaluate(key, &scope)?)?
                        }
                        _ => self.evaluate(target, &scope)?,
                    };
                    let rhs = self.evaluate(value, &scope)?;
                    place.ty.require(
                        &rhs.ty,
                        *name,
                        "TYP-0001",
                        &format!("TYPE-V003 {kind} assignment mismatch"),
                    )?;
                    if field && place.ir["op"] != "member" {
                        return Err(
                            name.error("NATIVE-UNSUPPORTED", "tuple fields cannot be assigned")
                        );
                    }
                    place.ir["op"] = json!(if field {
                        "field_assign"
                    } else {
                        "index_assign"
                    });
                    place.ir["expr"] = rhs.ir;
                    self.emit(place.ir);
                }
                Statement::Exit(at, expr) => {
                    if !self.function && (!allow_result || index + 1 != body.len()) {
                        return Err(at.error(
                            "TYP-0001",
                            "CAL-012 ResultStatementNode must be the final statement",
                        ));
                    }
                    if self.declaration.returns.is_none() {
                        check_none(expr)?;
                    }
                    let result = self.evaluate(expr, &scope)?;
                    if let Some(expected) = &self.declaration.returns {
                        let (code, msg) = if self.function {
                            ("TYP-0002", "FN-005 function")
                        } else {
                            ("TYP-0001", "TYPE-V003 calculation")
                        };
                        expected.require(
                            &result.ty,
                            *at,
                            code,
                            &format!("{msg} return mismatch"),
                        )?;
                    }
                    if self
                        .result
                        .as_ref()
                        .is_some_and(|ty| !ty.accepts(&result.ty))
                    {
                        return Err(
                            at.error("NATIVE-UNSUPPORTED", "mixed calculation result types")
                        );
                    }
                    self.result = Some(result.ty);
                    self.terminate(json!({"kind":at.value,"value":result.ir}));
                    returns = true;
                }
                Statement::Match(at, subject, arms) => {
                    let value = self.ctx.expression(subject, self.calculations, &scope)?;
                    let checked = self.ctx.checked_arms(*at, &value.ty, arms, &scope)?;
                    let entry = self.current;
                    let merge = self.block("match_merge");
                    let mut dispatch = Vec::new();
                    returns = true;
                    for (arm, (pattern, inner)) in arms.iter().zip(checked) {
                        let guard = if let Some(test) = &arm.guard {
                            let g = self
                                .ctx
                                .expression(test, self.calculations, &inner)
                                .map_err(|mut e| {
                                    e.message = e.message.replace("CAL-020", "PG-003");
                                    e
                                })?;
                            if g.ty != Type::Bool {
                                return Err(arm
                                    .at
                                    .error("TYP-0001", "PG-001 guard expression must be Bool"));
                            }
                            g.ir
                        } else {
                            Value::Null
                        };
                        let target = self.block("match_arm");
                        dispatch.push(json!({"pattern":pattern,"guard":guard,"target":self.blocks[target].id}));
                        self.current = target;
                        returns &= self.statements(
                            &arm.body,
                            inner,
                            targets,
                            trace,
                            index + 1 == body.len(),
                        )?;
                        self.jump(merge);
                    }
                    self.current = entry;
                    self.terminate(json!({"kind":"match","subject":value.ir,"arms":dispatch}));
                    self.current = merge;
                }
                Statement::If(at, branches, otherwise) => {
                    let merge = self.block("if_merge");
                    returns = otherwise.is_some();
                    for (i, (test, arm)) in branches.iter().enumerate() {
                        let condition = self.condition(*at, test, &scope)?;
                        let yes = self.block("then");
                        let no = if i + 1 < branches.len() || otherwise.is_some() {
                            self.block("elif_check")
                        } else {
                            merge
                        };
                        self.branch(condition, yes, no);
                        self.current = yes;
                        returns &= self.statements(
                            arm,
                            scope.clone(),
                            targets,
                            trace,
                            index + 1 == body.len(),
                        )?;
                        self.jump(merge);
                        self.current = no;
                    }
                    if let Some(arm) = otherwise {
                        returns &= self.statements(
                            arm,
                            scope.clone(),
                            targets,
                            trace,
                            index + 1 == body.len(),
                        )?;
                        self.jump(merge);
                    }
                    self.current = merge;
                }
                Statement::Repeat(at, kind, inner) => {
                    self.repeat(*at, kind, inner, scope.clone(), trace)?
                }
                Statement::Transfer(at) => {
                    let stop = at.value == "break";
                    let target = targets.ok_or_else(|| {
                        at.error(
                            "TYP-0001",
                            if stop {
                                "IV-4 BreakOutsideLoop"
                            } else {
                                "IV-5 ContinueOutsideLoop"
                            },
                        )
                    })?;
                    self.end_iteration(target, Some(stop));
                }
            }
        }
        if let Some((current, len, result)) = dead_tail {
            self.blocks.truncate(len);
            self.current = current;
            self.result = result;
            return Ok(false);
        }
        Ok(returns)
    }

    fn end_iteration(&mut self, targets: &Targets, transfer: Option<bool>) {
        self.emit(json!({"op":"trace_loop_end","loop_id":targets.trace,"break_triggered":transfer==Some(true),"continue_triggered":transfer==Some(false)}));
        self.jump(if transfer == Some(true) {
            targets.after
        } else {
            targets.start
        });
    }

    fn repeat(
        &mut self,
        at: Token,
        kind: &Loop<'a>,
        body: &[Statement<'a>],
        mut scope: Scope<'a>,
        trace: &str,
    ) -> Result<(), Diagnostic> {
        let mut iterator = None;
        let mut loop_id = format!("{trace}.{}", at.value);
        let test = match kind {
            Loop::While(expr) => Some(self.condition(at, expr, &scope)?),
            Loop::Forever => None,
            Loop::For(name, expr) => {
                let item = name.value;
                if scope.bindings.contains_key(item) {
                    return Err(name.error(
                        "TYP-0001",
                        format!("IV-1 duplicate iteration variable: {item}"),
                    ));
                }
                let array = self.evaluate(expr, &scope)?;
                let iterable = if array.ty.unique().is_some() {
                    self.ctx
                        .helpers
                        .call(super::helpers::Helper::Rows, vec![array.ir])
                } else {
                    array.ir
                };
                let element = match array.ty {
                    Type::Array(t) | Type::Set(t) => (*t).clone(),
                    Type::Map(k, v) => Type::Tuple(vec![(*k).clone(), (*v).clone()].into()),
                    _ => return Err(at.error("TYP-0001", "IV-8 iteration source must be iterable")),
                };
                scope.bindings.insert(item, element);
                scope.immutable.insert(item);
                loop_id.push_str(&format!(".{item}"));
                let suffix = self.blocks.len() + 1;
                let values = format!("__for_values_{suffix}__");
                let index = format!("__for_index_{suffix}__");
                self.assign(&values, iterable);
                self.assign(&index, Typed::int(0).ir);
                let collection = json!({"op":"local","name":values});
                let pos = json!({"op":"local","name":index});
                iterator = Some((
                    item,
                    index,
                    json!({"op":"index","collection":collection,"index":pos}),
                ));
                Some(
                    json!({"op":"comparison","operator":"LessThan","left":pos,"right":{"op":"member","object":collection,"member":"length"}}),
                )
            }
        };
        let header = test
            .as_ref()
            .map(|_| self.block(&format!("{}_cond", at.value)));
        let inner = self.block(&format!("{}_body", at.value));
        let increment = iterator.as_ref().map(|_| self.block("for_increment"));
        let after = self.block(&format!("{}_after", at.value));
        let counter = format!("__trace_iteration_{}__", self.blocks.len());
        self.assign(&counter, Typed::int(0).ir);
        self.jump(header.unwrap_or(inner));
        if let (Some(header), Some(test)) = (header, test) {
            self.current = header;
            self.branch(test, inner, after);
        }
        self.current = inner;
        if let Some((item, _, expr)) = &iterator {
            self.assign(item, expr.clone());
        }
        let targets = Targets {
            start: increment.or(header).unwrap_or(inner),
            after,
            trace: loop_id,
        };
        self.emit(json!({"op":"trace_loop_start","loop_id":targets.trace,"counter":counter}));
        // The reference trace keeps the enclosing scope inside while bodies.
        let nested = if matches!(kind, Loop::While(_)) {
            trace
        } else {
            &targets.trace
        };
        self.statements(body, scope, Some(&targets), nested, true)?;
        self.end_iteration(&targets, None);
        if let (Some(next), Some((_, index, _))) = (increment, iterator) {
            self.current = next;
            self.assign(&index,json!({"op":"binary","operator":"Add","left":{"op":"local","name":index},"right":Typed::int(1).ir}));
            self.jump(header.unwrap());
        }
        self.current = after;
        Ok(())
    }
}

fn check_none(expr: &Expr) -> Result<(), Diagnostic> {
    match expr {
        Expr::Atom(t) if t.value == "none" => Err(t.error("TYP-0001", "OV-1 OptionalTypeRequired")),
        Expr::Binary(_, a, b) => {
            check_none(a)?;
            check_none(b)
        }
        Expr::Unary(_, a) | Expr::Member(a, _) => check_none(a),
        Expr::Collection(_, items) => items.iter().try_for_each(check_none),
        _ => Ok(()),
    }
}
