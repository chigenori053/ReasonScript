//! Resolve calculation references without recursing through the dependency graph.
use crate::{
    namespace::Program,
    parser::{Expr, Loop, Statement},
    Diagnostic, Kind,
};
use std::collections::{BTreeSet, HashMap, HashSet};

struct Names<'a> {
    visible: &'a HashMap<String, &'a str>,
    global: &'a HashMap<&'a str, usize>,
}
pub(crate) struct Order {
    pub indices: Vec<usize>,
    pub forward_import: bool,
}
pub(crate) fn dependency_order(program: &Program) -> Result<Order, Diagnostic> {
    let calculations = &program.calculations;
    let names: HashMap<_, _> = calculations
        .iter()
        .enumerate()
        .map(|(i, c)| (c.name.value, i))
        .collect();
    let mut forward_import = false;
    let mut users = vec![Vec::new(); calculations.len()];
    let mut counts = Vec::new();
    let mut ready = BTreeSet::new();
    for (index, calc) in calculations.iter().enumerate() {
        let mut locals = HashSet::new();
        let mut refs = HashSet::new();
        statements(
            &calc.body,
            &mut locals,
            &Names {
                visible: &program.visible[program.calculation_groups[index]],
                global: &names,
            },
            &mut refs,
        )?;
        if refs.contains(&index) {
            return Err(calc
                .name
                .error("NATIVE-UNSUPPORTED", "self references are not supported"));
        }
        if refs.is_empty() {
            ready.insert(index);
        }
        counts.push(refs.len());
        for required in refs {
            forward_import |= required > index
                && program.calculation_groups[required] != program.calculation_groups[index];
            users[required].push(index);
        }
    }
    let mut order = Vec::new();
    while let Some(next) = ready.pop_first() {
        order.push(next);
        for &user in &users[next] {
            counts[user] -= 1;
            if counts[user] == 0 {
                ready.insert(user);
            }
        }
    }
    if order.len() != calculations.len() {
        let mut blocked: Vec<_> = calculations
            .iter()
            .zip(counts)
            .filter_map(|(c, n)| (n > 0).then_some(c.name.value))
            .collect();
        blocked.sort_unstable();
        return Err(calculations[0].name.error(
            "TYP-0001",
            format!("CAL-030 Dependency Cycle Detected: {}", blocked.join(", ")),
        ));
    }
    Ok(Order {
        indices: order,
        forward_import,
    })
}

fn statements<'a>(
    body: &[Statement<'a>],
    locals: &mut HashSet<&'a str>,
    names: &Names,
    refs: &mut HashSet<usize>,
) -> Result<(), Diagnostic> {
    for stmt in body {
        match stmt {
            Statement::Assign {
                name,
                value,
                declare,
                ..
            } => {
                references(value, locals, names, refs)?;
                if *declare && !locals.insert(name.value) {
                    return Err(name.error(
                        "TYP-0001",
                        format!("CAL-021 duplicate binding: {}", name.value),
                    ));
                }
            }
            Statement::Update(_, target, value) => {
                references(target, locals, names, refs)?;
                references(value, locals, names, refs)?;
            }
            Statement::Eval(value) | Statement::Exit(_, value) => {
                references(value, locals, names, refs)?
            }
            Statement::If(_, branches, otherwise) => {
                for (condition, arm) in branches {
                    references(condition, locals, names, refs)?;
                    statements(arm, &mut locals.clone(), names, refs)?;
                }
                if let Some(arm) = otherwise {
                    statements(arm, &mut locals.clone(), names, refs)?;
                }
            }
            Statement::Match(_, subject, arms) => {
                references(subject, locals, names, refs)?;
                for arm in arms {
                    let mut inner = locals.clone();
                    arm.pattern.bindings(&mut inner);
                    if let Some(test) = &arm.guard {
                        references(test, &inner, names, refs)?;
                    }
                    statements(&arm.body, &mut inner, names, refs)?;
                }
            }
            Statement::Repeat(_, kind, body) => {
                let mut inner = locals.clone();
                match kind {
                    Loop::While(test) => references(test, locals, names, refs)?,
                    Loop::For(iterator, expr) => {
                        references(expr, locals, names, refs)?;
                        inner.insert(iterator.value);
                    }
                    Loop::Forever => (),
                }
                statements(body, &mut inner, names, refs)?;
            }
            Statement::Transfer(_) => (),
        }
    }
    Ok(())
}

fn references(
    expr: &Expr,
    locals: &HashSet<&str>,
    names: &Names,
    refs: &mut HashSet<usize>,
) -> Result<(), Diagnostic> {
    match expr {
        Expr::Atom(t) if t.token_type == Kind::Identifier && !locals.contains(t.value) => {
            if let Some(index) = names
                .visible
                .get(t.value)
                .and_then(|id| names.global.get(id))
            {
                refs.insert(*index);
            }
            // Unknown names are diagnosed during typed lowering, which also
            // knows enum namespaces and the lexical scope of each guard.
        }
        Expr::Qualified(_, t) => {
            if let Some(index) = names.global.get(t.value) {
                refs.insert(*index);
            }
        }
        Expr::Atom(_) | Expr::Float(_) | Expr::String(_) => (),
        Expr::Call(_, _, args, _)
        | Expr::Collection(_, args)
        | Expr::BuiltinCall(_, _, args, _) => {
            for arg in args {
                references(arg, locals, names, refs)?;
            }
        }
        Expr::Struct(_, fields) => {
            for (_, e) in fields {
                references(e, locals, names, refs)?;
            }
        }
        Expr::Member(operand, _) | Expr::Unary(_, operand) => {
            references(operand, locals, names, refs)?
        }
        Expr::Binary(_, left, right) => {
            references(left, locals, names, refs)?;
            references(right, locals, names, refs)?;
        }
    }
    Ok(())
}
