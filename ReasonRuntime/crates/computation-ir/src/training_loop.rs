//! Prove a single-block training recurrence before recording it once.
use super::*;
use std::collections::HashSet;

pub(super) struct Loop<'a> {
    pub step: &'a str,
    pub counter: &'a str,
    pub condition: usize,
    pub first: i64,
    pub count: usize,
    pub parameters: usize,
    pub samplers: Vec<bool>,
    pub offsets: Vec<Vec<usize>>,
    pub gradient: &'a str,
    pub release: Vec<&'a str>,
}
fn local(e: &Expr) -> Option<&str> {
    if let Expr::Local { name, .. } = e {
        Some(name)
    } else {
        None
    }
}
fn int(e: &Expr) -> Option<i64> {
    if let Expr::Const { kind, value, .. } = e {
        if kind == "int" {
            return value.as_i64();
        }
    }
    None
}
fn grad(e: &Expr, variable: &str) -> Option<usize> {
    let Expr::Index {
        collection, index, ..
    } = e
    else {
        return None;
    };
    if local(collection)? != variable {
        return None;
    }
    usize::try_from(int(index)?).ok()
}
// Evaluate only pure integer arithmetic over the induction variable and
// invariant scalars. Use VM overflow and modulo rules. Any failure leaves
// diagnostics to normal execution at the original instruction.
fn offset(
    e: &Expr,
    step: &str,
    iteration: i64,
    frame: &Frame,
    targets: &HashSet<&str>,
) -> Option<i64> {
    match e {
        Expr::Local { name, .. } if name == step => Some(iteration),
        Expr::Local { name, .. } if !targets.contains(name.as_str()) => match frame.get(name)? {
            Value::Int(v) => Some(*v),
            _ => None,
        },
        Expr::Binary {
            operator,
            left,
            right,
            ..
        } if matches!(
            operator.as_str(),
            "Add" | "Subtract" | "Multiply" | "Modulo"
        ) =>
        {
            let a = offset(left, step, iteration, frame, targets)?;
            let b = offset(right, step, iteration, frame, targets)?;
            match eval_binary(operator, Value::Int(a), Value::Int(b)).ok()? {
                Value::Int(v) => Some(v),
                _ => None,
            }
        }
        Expr::CallFoundation {
            function_id,
            arguments,
            ..
        } if function_id == "math.min" => {
            let [left, right] = arguments.as_slice() else {
                return None;
            };
            Some(
                offset(left, step, iteration, frame, targets)?
                    .min(offset(right, step, iteration, frame, targets)?),
            )
        }
        _ => int(e),
    }
}
fn forward(e: &Expr, available: &HashSet<&str>, targets: &HashSet<&str>, counter: &str) -> bool {
    match e {
        Expr::Const { .. } => true,
        Expr::Local { name, .. } => {
            name != counter
                && (available.contains(name.as_str()) || !targets.contains(name.as_str()))
        }
        Expr::Array { elements, .. } => elements
            .iter()
            .all(|v| forward(v, available, targets, counter)),
        Expr::CallTensor {
            function_id,
            arguments,
            ..
        } => {
            matches!(
                function_id.as_str(),
                "tensor.gather"
                    | "tensor.conv2d"
                    | "tensor.relu"
                    | "tensor.softmax"
                    | "tensor.log"
                    | "tensor.negate"
                    | "tensor.add"
                    | "tensor.multiply"
                    | "tensor.subtract"
                    | "tensor.mean"
                    | "tensor.sum"
                    | "tensor.max_pool2d"
                    | "tensor.avg_pool2d"
            ) && arguments
                .iter()
                .all(|v| forward(v, available, targets, counter))
        }
        _ => false,
    }
}

pub(super) fn recognize<'a>(
    f: &'a PreparedFunction<'_>,
    body: usize,
    env: &Env,
    visits: &[u64],
    limit: u64,
) -> Option<Loop<'a>> {
    let block = &f.function.blocks[body];
    let [Instruction::TraceLoopStart { counter, .. }, ops @ .., Instruction::Assign {
        target: step,
        expr:
            Expr::Binary {
                operator,
                left,
                right,
                ..
            },
        ..
    }, Instruction::TraceLoopEnd {
        break_triggered: false,
        continue_triggered: false,
        ..
    }] = block.instructions.as_slice()
    else {
        return None;
    };
    if operator != "Add"
        || local(left)? != step
        || int(right)? != 1
        || counter == step
        || !matches!(block.terminator, Terminator::Jump { .. })
    {
        return None;
    }
    let cond = f.successors[body][0]?;
    let header = &f.function.blocks[cond];
    let Terminator::Branch {
        condition:
            Expr::Comparison {
                operator,
                left,
                right,
                ..
            },
        ..
    } = &header.terminator
    else {
        return None;
    };
    if !header.instructions.is_empty()
        || f.successors[cond][0] != Some(body)
        || local(left)? != step
    {
        return None;
    }
    // A resident worker starts each shard at the committed AdamW step.
    // A local upper bound is safe only if the loop never assigns it.
    let end = if let Some(name) = local(right) {
        if name == step
            || name == counter
            || ops
                .iter()
                .any(|i| matches!(i, Instruction::Assign{target,..} if target==name))
        {
            return None;
        }
        let Value::Int(v) = *env.borrow().get(name)? else {
            return None;
        };
        v
    } else {
        int(right)?
    };
    let end = end.checked_sub(match operator.as_str() {
        "LessThan" => 1,
        "LessThanOrEqual" => 0,
        _ => return None,
    })?;
    let values = env.borrow();
    let Value::Int(start) = *values.get(step)? else {
        return None;
    };
    let Value::Int(tick) = *values.get(counter)? else {
        return None;
    };
    if start < 1 || end > i32::MAX as i64 || end < start {
        return None;
    }
    // Compile a maximal constant-shape prefix. Re-enter at the next
    // shape or epoch boundary with the actual Adam step and loss scale.
    let segmented = end > start + 255;
    let end = end.min(start + 255);
    let mut count = (end - start + 1) as usize;
    if tick.checked_add(count as i64 + 2).is_none()
        || visits[cond] + count as u64 > limit
        || visits[body] + count as u64 - 1 > limit
    {
        return None;
    }
    let mut targets = HashSet::from([step.as_str(), counter.as_str()]);
    let mut assigns = Vec::new();
    for op in ops {
        let Instruction::Assign { target, expr, .. } = op else {
            return None;
        };
        if !targets.insert(target.as_str()) {
            return None;
        }
        assigns.push((target.as_str(), expr));
    }
    let idx = assigns.iter().position(
        |(_, e)| matches!(e,Expr::CallTensor{function_id,..} if function_id=="tensor.grad"),
    )?;
    let (g, Expr::CallTensor { arguments, .. }) = assigns[idx] else {
        return None;
    };
    let [loss, Expr::Array { elements, .. }] = arguments.as_slice() else {
        return None;
    };
    let n = elements.len();
    if n == 0 || assigns.len() != idx + 1 + 4 * n {
        return None;
    }
    let updates = &assigns[idx + 1..];
    let mut available = HashSet::new();
    for (j, param) in elements.iter().enumerate() {
        let weight = local(param)?;
        if !available.insert(weight) {
            return None;
        }
        let (
            next,
            Expr::CallOptimizer {
                function_id,
                arguments,
                ..
            },
        ) = updates[j]
        else {
            return None;
        };
        if function_id != "optimizer.adamw"
            || arguments.len() != 10
            || local(&arguments[0])? != weight
            || grad(&arguments[1], g)? != j
            || local(&arguments[4])? != step
            || !(matches!(arguments[5], Expr::Const { .. })
                || local(&arguments[5]).is_some_and(|v| !targets.contains(v)))
            || !arguments[6..]
                .iter()
                .all(|e| matches!(e, Expr::Const { .. }))
        {
            return None;
        }
        for k in 0..2 {
            let (
                name,
                Expr::CallOptimizer {
                    function_id,
                    arguments: args,
                    ..
                },
            ) = updates[n + 2 * j + k]
            else {
                return None;
            };
            if function_id != ["optimizer.adam_moment1", "optimizer.adam_moment2"][k]
                || args.len() != 3
                || local(&arguments[2 + k])? != name
                || grad(&args[0], g)? != j
                || local(&args[1])? != name
                || !matches!(args[2], Expr::Const { .. })
            {
                return None;
            }
        }
        let (
            dst,
            Expr::CallTensor {
                function_id,
                arguments,
                ..
            },
        ) = updates[3 * n + j]
        else {
            return None;
        };
        let [Expr::CallTensor {
            function_id: cast,
            arguments: args,
            ..
        }] = arguments.as_slice()
        else {
            return None;
        };
        if dst != weight
            || function_id != "tensor.parameter"
            || cast != "tensor.cast"
            || args.len() != 2
            || local(&args[0])? != next
            || !matches!(&args[1],Expr::Const{value,..} if value=="f32")
        {
            return None;
        }
    }
    let mut samplers = Vec::new();
    let prefix = |e: &Expr| -> Option<usize> {
        let first = offset(e, step, start, &values, &targets)?;
        Some(
            (start..=end)
                .take_while(|&t| offset(e, step, t, &values, &targets) == Some(first))
                .count(),
        )
    };
    let mut offsets = Vec::new();
    for &(target, e) in &assigns[..idx] {
        if let Expr::CallTensor {
            function_id,
            arguments,
            ..
        } = e
        {
            if function_id == "tensor.narrow" {
                let [source, axis, begin, len] = arguments.as_slice() else {
                    return None;
                };
                count = count.min(prefix(len)?);
                if ![source, axis].into_iter().all(|a| {
                    matches!(a, Expr::Const { .. } | Expr::Local { .. })
                        && forward(a, &available, &targets, counter)
                }) {
                    return None;
                }
                let starts = (start..start + count as i64)
                    .map(|t| usize::try_from(offset(begin, step, t, &values, &targets)?).ok())
                    .collect::<Option<Vec<_>>>()?;
                // Reuse the same schedule for each full sweep over the rows.
                if segmented && count == 256 && starts[0] == 0 && starts[1] > 0 {
                    if let Some(period) = starts[1..].iter().position(|&s| s == 0).map(|i| i + 1) {
                        count -= count % period;
                    }
                }
                offsets.push(starts);
                available.insert(target);
                continue;
            }
        }
        if let Expr::CallOptimizer {
            function_id,
            arguments,
            ..
        } = e
        {
            if function_id == "optimizer.training_batch_norm"
                && arguments.iter().all(|a| {
                    matches!(a, Expr::Const { .. } | Expr::Local { .. })
                        && forward(a, &available, &targets, counter)
                })
            {
                available.insert(target);
                continue;
            }
            if !matches!(
                function_id.as_str(),
                "optimizer.training_dropout"
                    | "optimizer.training_shuffle"
                    | "optimizer.training_uniform"
                    | "optimizer.training_image"
                    | "optimizer.training_augment"
            ) || !arguments.iter().enumerate().all(|(i, a)| {
                i == 2
                    || (matches!(a, Expr::Const { .. } | Expr::Local { .. })
                        && forward(a, &available, &targets, counter))
            }) {
                return None;
            }
            let stream = arguments.get(2)?;
            let per_step = local(stream) == Some(step);
            if !per_step {
                if !matches!(stream, Expr::Binary { .. }) {
                    return None;
                }
                count = count.min(prefix(stream)?);
            }
            samplers.push(per_step);
            available.insert(target);
            continue;
        }
        if !matches!(e, Expr::CallTensor { .. }) || !forward(e, &available, &targets, counter) {
            return None;
        }
        available.insert(target);
    }
    if !available.contains(local(loss)?) {
        return None;
    }
    // Only parameters, optimizer state and counters may escape. Gradient
    // temporaries can be elided by fusion, so reject any observable use.
    let exit = &f.function.blocks[f.successors[cond][1]?];
    let mut private = HashSet::new();
    for &(name, _) in &assigns[..idx + 1 + n] {
        private.insert(name);
    }
    fn safe(e: &Expr, private: &HashSet<&str>) -> bool {
        match e {
            Expr::Local { name, .. } => !private.contains(name.as_str()),
            Expr::Const { .. } => true,
            Expr::Array { elements, .. }
            | Expr::CallTensor {
                arguments: elements,
                ..
            }
            | Expr::CallOptimizer {
                arguments: elements,
                ..
            } => elements.iter().all(|e| safe(e, private)),
            Expr::Binary { left, right, .. } => safe(left, private) && safe(right, private),
            _ => false,
        }
    }
    if !exit.instructions.iter().all(|i| match i {
        Instruction::Assign { expr, .. } | Instruction::Expr { expr } => safe(expr, &private),
        _ => false,
    }) || !matches!(&exit.terminator,Terminator::Result{value}|Terminator::Return{value} if safe(value,&private))
    {
        return None;
    }
    for window in &mut offsets {
        window.truncate(count);
    }
    Some(Loop {
        step,
        counter,
        condition: cond,
        first: start,
        count,
        parameters: n,
        samplers,
        offsets,
        gradient: g,
        release: assigns[..idx].iter().map(|x| x.0).collect(),
    })
}
