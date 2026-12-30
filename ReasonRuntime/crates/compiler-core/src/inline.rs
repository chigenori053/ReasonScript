//! Construct scalar expression templates bottom-up. Cycles and their callers
//! never become ready. Substitution is simultaneous, so caller names cannot
//! be captured by a callee's parameters or local bindings.
use crate::parser::{Declaration, Expr, Statement};
use crate::{Diagnostic, Token};
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Default)]
pub(crate) struct Templates<'a>(HashMap<&'a str, (Vec<&'a str>, Expr<'a>)>);

fn callees<'a>(expr: &Expr<'a>, names: &mut HashSet<&'a str>) {
    match expr {
        Expr::Collection(_, args) => {
            for arg in args {
                callees(arg, names);
            }
        }
        Expr::Call(_, name, args, _) => {
            names.insert(name.value);
            for arg in args {
                callees(arg, names);
            }
        }
        Expr::BuiltinCall(..) => {
            names.insert("array.builtin");
        }
        Expr::Struct(_, fields) => {
            for (_, item) in fields {
                callees(item, names);
            }
        }
        Expr::Member(inner, _) | Expr::Unary(_, inner) => callees(inner, names),
        Expr::Binary(_, l, r) => {
            callees(l, names);
            callees(r, names);
        }
        _ => (),
    }
}

impl<'a> Templates<'a> {
    pub fn build(functions: &[Declaration<'a>]) -> Result<Self, Diagnostic> {
        let mut templates = Self::default();
        let mut waiting = HashMap::<_, Vec<usize>>::new();
        let mut pending = vec![0; functions.len()];
        let mut ready = VecDeque::new();
        for (i, f) in functions.iter().enumerate() {
            let [assignments @ .., Statement::Exit(_, result)] = f.body.as_slice() else {
                continue;
            };
            if assignments.len() > 32
                || !assignments
                    .iter()
                    .all(|s| matches!(s, Statement::Assign { .. }))
            {
                continue;
            }
            let mut refs = HashSet::new();
            for statement in assignments {
                if let Statement::Assign { value, .. } = statement {
                    callees(value, &mut refs);
                }
            }
            callees(result, &mut refs);
            pending[i] = refs.len();
            if refs.is_empty() {
                ready.push_back(i);
            }
            for name in refs {
                waiting.entry(name).or_default().push(i);
            }
        }
        while let Some(i) = ready.pop_front() {
            let f = &functions[i];
            let mut locals = HashMap::new();
            let mut budget = 8192;
            let [assignments @ .., Statement::Exit(_, result)] = f.body.as_slice() else {
                unreachable!()
            };
            for statement in assignments {
                let Statement::Assign { name, value, .. } = statement else {
                    unreachable!()
                };
                let expr = templates.expand(value, &locals, f.name, &mut budget, 0)?;
                locals.insert(name.value, expr);
            }
            let result = templates.expand(result, &locals, f.name, &mut budget, 0)?;
            templates.0.insert(
                f.name.value,
                (f.parameters.iter().map(|(p, _)| p.value).collect(), result),
            );
            for user in waiting.remove(f.name.value).unwrap_or_default() {
                pending[user] -= 1;
                if pending[user] == 0 {
                    ready.push_back(user);
                }
            }
        }
        Ok(templates)
    }

    pub fn apply(&self, expr: &Expr<'a>, at: Token) -> Result<Expr<'a>, Diagnostic> {
        self.expand(expr, &HashMap::new(), at, &mut 8192, 0)
    }

    fn expand(
        &self,
        expr: &Expr<'a>,
        locals: &HashMap<&str, Expr<'a>>,
        at: Token,
        budget: &mut usize,
        depth: usize,
    ) -> Result<Expr<'a>, Diagnostic> {
        if *budget == 0 || depth > 96 {
            return Err(at.error(
                "NATIVE-LIMIT",
                "inline expansion exceeds native compiler limit",
            ));
        }
        *budget -= 1;
        let mut child = |e| self.expand(e, locals, at, budget, depth + 1);
        Ok(match expr {
            Expr::Qualified(path, t) => Expr::Qualified(path.clone(), *t),
            Expr::Atom(t) => {
                if let Some(actual) = locals.get(t.value) {
                    self.expand(actual, &HashMap::new(), at, budget, depth + 1)?
                } else {
                    Expr::Atom(*t)
                }
            }
            Expr::Collection(t, items) => {
                Expr::Collection(*t, items.iter().map(child).collect::<Result<_, _>>()?)
            }
            Expr::Member(base, member) => Expr::Member(Box::new(child(base)?), *member),
            Expr::Struct(t, fields) => Expr::Struct(
                *t,
                fields
                    .iter()
                    .map(|(name, value)| Ok((*name, child(value)?)))
                    .collect::<Result<_, Diagnostic>>()?,
            ),
            Expr::BuiltinCall(ns, t, args, span) => Expr::BuiltinCall(
                *ns,
                *t,
                args.iter().map(child).collect::<Result<_, _>>()?,
                *span,
            ),
            Expr::Float(v) => Expr::Float(*v),
            Expr::String(v) => Expr::String(v),
            Expr::Unary(op, e) => Expr::Unary(*op, Box::new(child(e)?)),
            Expr::Binary(op, l, r) => Expr::Binary(*op, Box::new(child(l)?), Box::new(child(r)?)),
            Expr::Call(module, name, args, span) => {
                let args = args.iter().map(child).collect::<Result<Vec<_>, _>>()?;
                if let Some((params, body)) = self.0.get(name.value) {
                    let mut calls = HashSet::new();
                    for arg in &args {
                        callees(arg, &mut calls);
                    }
                    if calls.is_empty() && args.iter().all(safe_argument) {
                        let bindings = params.iter().copied().zip(args).collect();
                        return self.expand(body, &bindings, at, budget, depth + 1);
                    }
                }
                Expr::Call(module.clone(), *name, args, *span)
            }
        })
    }
}

fn safe_argument(expr: &Expr) -> bool {
    match expr {
        Expr::Qualified(..) => true,
        Expr::Atom(t) => t.value != "none",
        Expr::Float(_) | Expr::String(_) => true,
        Expr::Unary(op, x) => op.value != "some" && safe_argument(x),
        Expr::Binary(op, x, y) => op.value != "[" && safe_argument(x) && safe_argument(y),
        _ => false,
    }
}
