use super::*;
use crate::gpu::Session;

struct Run {
    session: Session,
    store: RefCell<TensorStore>,
}
fn array(values: Vec<Value>) -> Value {
    Value::Array(Rc::new(RefCell::new(values)))
}
fn pair(a: i64, b: i64) -> Value {
    array(vec![Value::Int(a), Value::Int(b)])
}

impl Run {
    fn new() -> Self {
        Self {
            session: Session::new(false).unwrap(),
            store: RefCell::new(TensorStore::with_numeric_mode(NumericMode::NativeFast)),
        }
    }
    fn op(&self, name: &str, args: Vec<Value>) -> Value {
        dispatch(name, args, &self.store, Some(&self.session)).unwrap()
    }
    fn parameter(&self, shape: Vec<usize>) -> Value {
        let data = (0..shape.iter().product::<usize>())
            .map(|i| (i % 11) as f64 / 8. - 0.625)
            .collect();
        let mut tensors = self.store.borrow_mut();
        let id = tensors.insert(shape, Dtype::F32, data).unwrap();
        tensors.autograd.mark_parameter(&id);
        Value::Tensor(Rc::from(id))
    }
    fn compare(&self, loss: Value, targets: Vec<Value>) {
        let args = vec![loss, array(targets)];
        let Value::Array(result) = self.op("grad", args.clone()) else {
            panic!()
        };
        assert_eq!(self.session.metrics()["backward_passes"], 1);
        assert_eq!(self.session.metrics()["readbacks"], 0);
        let Value::Array(cpu) = call("grad", args, &self.store).unwrap() else {
            panic!()
        };
        let read = |v: &Value| {
            fetch(&self.store, &tensor_id(std::slice::from_ref(v), 0).unwrap()).unwrap()
        };
        assert_eq!(result.borrow().len(), cpu.borrow().len());
        for (a, b) in result.borrow().iter().zip(cpu.borrow().iter()) {
            let (a, b) = (read(a), read(b));
            assert_eq!(a.shape, b.shape);
            for (x, y) in a.data.iter().zip(&b.data) {
                assert!((x - y).abs() < 1e-5, "{x} vs {y}");
            }
        }
    }
}

#[test]
#[ignore = "requires hardware GPU"]
fn grouped_conv_overlapping_pool_and_transpose() {
    for include in [true, false] {
        let run = Run::new();
        let x = run.parameter(vec![2, 4, 7, 9]);
        let w = run.parameter(vec![6, 2, 2, 3]);
        let b = run.parameter(vec![6]);
        let z = run.op(
            "conv2d",
            vec![
                x.clone(),
                w.clone(),
                b.clone(),
                pair(1, 2),
                pair(1, 2),
                pair(2, 1),
                Value::Int(2),
            ],
        );
        let h = run.op("relu", vec![z]);
        let p = run.op("max_pool2d", vec![h, pair(2, 3), pair(1, 1), pair(1, 1)]);
        let q = run.op(
            "avg_pool2d",
            vec![p, pair(3, 2), pair(1, 2), pair(1, 1), Value::Bool(include)],
        );
        let t = run.op("transpose", vec![q, Value::Int(1), Value::Int(-1)]);
        let squared = run.op("multiply", vec![t.clone(), t]);
        let loss = run.op("mean", vec![squared]);
        run.compare(loss, vec![x, w, b]);
    }
}

#[test]
#[ignore = "requires hardware GPU"]
fn dense_softmax_repeated_targets_and_partial_reduction() {
    let run = Run::new();
    let x = run.parameter(vec![5, 7]);
    let w = run.parameter(vec![7, 3]);
    let b = run.parameter(vec![3]);
    let z = run.op("linear", vec![x.clone(), w.clone(), b.clone()]);
    let reshape = run.op("reshape", vec![z, pair(-1, 3)]);
    let prob = run.op("softmax", vec![reshape, Value::Int(0)]);
    let sq = run.op("multiply", vec![prob.clone(), prob]);
    let rows = run.op("sum", vec![sq, Value::Int(1), Value::Bool(true)]);
    let loss = run.op("sum", vec![rows]);
    run.compare(loss, vec![x, w.clone(), b, w]);
}

#[test]
#[ignore = "requires hardware GPU"]
fn resident_update_does_not_mutate_parameters_or_retain_dead_graphs() {
    let run = Run::new();
    let mut w = run.parameter(vec![4, 5]);
    for _ in 0..128 {
        let sq = run.op("multiply", vec![w.clone(), w.clone()]);
        let loss = run.op("mean", vec![sq]);
        let Value::Array(g) = run.op("grad", vec![loss, array(vec![w.clone()])]) else {
            panic!()
        };
        let next = crate::optimizer_dispatch::dispatch(
            "sgd",
            vec![w.clone(), g.borrow()[0].clone(), Value::Float(0.1)],
            &run.store,
            Some(&run.session),
        )
        .unwrap();
        let Value::Tensor(ref handle) = next else {
            panic!()
        };
        assert_eq!(run.store.borrow().entry(handle).unwrap().dtype, Dtype::F64);
        assert!(!run.store.borrow().autograd.is_tracked(handle));
        let narrowed = run.op("cast", vec![next, Value::String(Rc::from("f32"))]);
        w = run.op("parameter", vec![narrowed]);
        let roots = [tensor_id(std::slice::from_ref(&w), 0).unwrap().to_string()]
            .into_iter()
            .collect();
        let mut store = run.store.borrow_mut();
        store.autograd.retain_reachable(&roots);
        store.collect(&roots);
        assert_eq!(store.autograd.node_count(), 0);
    }
    assert_eq!(run.session.metrics()["readbacks"], 0);
    assert_eq!(run.session.metrics()["uploads"], 2);
    assert_eq!(run.session.metrics()["optimizer_steps"], 128);
    assert_eq!(run.session.metrics()["resident_bytes"], 84);
    let final_w = fetch(&run.store, &tensor_id(&[w], 0).unwrap()).unwrap();
    assert!((final_w.data[0] + 0.625 * 0.99_f64.powi(128)).abs() < 1e-6);
}

impl Run {
    fn record(&self, name: &str, args: Vec<Value>) -> Value {
        self.session
            .begin(&crate::ir::Instruction::Assign {
                target: "out".into(),
                target_slot: std::cell::Cell::new(0),
                expr: crate::ir::Expr::CallTensor {
                    function_id: name.into(),
                    arguments: vec![],
                    source_span: None,
                },
            })
            .unwrap();
        self.op(name, args)
    }
    fn read(&self, v: &Value) -> Vec<f64> {
        fetch(&self.store, &tensor_id(std::slice::from_ref(v), 0).unwrap())
            .unwrap()
            .data
    }
    fn tensor(&self, shape: Vec<usize>, data: Vec<f64>) -> Value {
        Value::Tensor(Rc::from(
            self.store
                .borrow_mut()
                .insert(shape, Dtype::F32, data)
                .unwrap(),
        ))
    }
}

#[test]
#[ignore = "requires hardware GPU"]
fn fused_cross_entropy_handles_underflow_and_combines_update() {
    let run = Run::new();
    let logits = run.tensor(vec![1, 3], vec![1000., 0., -1000.]);
    let x = run.op("parameter", vec![logits]);
    let labels = run.tensor(vec![1, 3], vec![0., 0., 1.]);
    let probs = run.record("softmax", vec![x.clone(), Value::Int(1)]);
    let logs = run.record("log", vec![probs.clone()]);
    let terms = run.record("multiply", vec![logs.clone(), labels]);
    let rows = run.record("sum", vec![terms.clone(), Value::Int(1)]);
    let nll = run.record("negate", vec![rows]);
    let loss = run.record("mean", vec![nll]);
    let Value::Array(g) = run.record("grad", vec![loss.clone(), array(vec![x.clone()])]) else {
        panic!()
    };
    let grad = g.borrow()[0].clone();
    let next = crate::optimizer_dispatch::dispatch(
        "momentum",
        vec![
            x,
            grad.clone(),
            run.tensor(vec![1, 3], vec![0.; 3]),
            Value::Float(0.5),
            Value::Float(0.9),
        ],
        &run.store,
        Some(&run.session),
    )
    .unwrap();
    run.session.flush().unwrap();
    assert_eq!(run.session.metrics()["cross_entropy_fusions"], 1);
    assert_eq!(run.session.metrics()["backward_update_batches"], 1);
    assert_eq!(run.session.metrics()["batches"], 2);
    assert_eq!(run.session.metrics()["readbacks"], 0);
    assert_eq!(run.read(&probs), [1., 0., 0.]);
    assert_eq!(run.read(&logs), [0., -1000., -2000.]);
    assert_eq!(run.read(&terms), [0., 0., -2000.]);
    assert_eq!(run.read(&loss), [2000.]);
    assert_eq!(run.read(&grad), [1., 0., -1.]);
    assert_eq!(run.read(&next), [999.5, 0., -999.5]);
}

#[test]
#[ignore = "requires hardware GPU"]
fn fused_mse_preserves_outputs_and_checks_square() {
    for n in [3, 257, 65537] {
        let run = Run::new();
        let a = run.tensor(vec![n], vec![3.; n]);
        let b = run.tensor(vec![n], vec![1.; n]);
        let e = run.record("subtract", vec![a, b]);
        let sq = run.record("multiply", vec![e.clone(), e.clone()]);
        let loss = run.record("mean", vec![sq.clone()]);
        run.session.flush().unwrap();
        assert_eq!(run.session.metrics()["mse_fusions"], 1);
        assert_eq!(run.read(&e), vec![2.; n]);
        assert_eq!(run.read(&sq), vec![4.; n]);
        assert!((run.read(&loss)[0] - 4.).abs() < 1e-6);
    }
    let run = Run::new();
    let a = run.tensor(vec![2], vec![1., 1e30]);
    let b = run.tensor(vec![2], vec![1.; 2]);
    let e = run.record("subtract", vec![a, b]);
    let sq = run.record("multiply", vec![e.clone(), e]);
    run.record("mean", vec![sq]);
    let err = run.session.flush().unwrap_err();
    assert_eq!(err.code, "TSF-010");
    assert!(err.message.ends_with("index 1"));
}

#[test]
#[ignore = "requires hardware GPU"]
fn optimizers_match_reference_and_keep_state_untracked() {
    let run = Run::new();
    let param = run.parameter(vec![7]);
    let grad = run.tensor(vec![7], vec![0.01, -0.05, 0., 0.25, 0.5, -0.75, 1.]);
    let m = run.tensor(vec![7], vec![0.03125; 7]);
    let v = run.tensor(vec![7], vec![0.015625; 7]);
    let f = Value::Float;
    let mut args = vec![
        param.clone(),
        grad.clone(),
        m.clone(),
        v,
        Value::Int(7),
        f(0.01),
        f(0.9),
        f(0.999),
        f(1e-8),
    ];
    let mut cases = vec![("adam", args.clone())];
    args.push(f(0.1));
    cases.extend([
        ("adamw", args),
        (
            "momentum",
            vec![param, grad.clone(), m.clone(), f(0.01), f(0.9)],
        ),
    ]);
    for name in ["momentum_velocity", "adam_moment1", "adam_moment2"] {
        cases.push((name, vec![grad.clone(), m.clone(), f(0.9)]));
    }
    for (name, args) in cases {
        let expected = crate::optimizer_dispatch::call(name, args.clone(), &run.store).unwrap();
        let actual =
            crate::optimizer_dispatch::dispatch(name, args, &run.store, Some(&run.session))
                .unwrap();
        let Value::Tensor(ref id) = actual else {
            panic!()
        };
        assert!(!run.store.borrow().autograd.is_tracked(id));
        assert_eq!(run.store.borrow().entry(id).unwrap().device_name(), "gpu");
        for (a, b) in run.read(&expected).iter().zip(run.read(&actual)) {
            assert!((a - b).abs() < 1e-6, "{name}: {a} vs {b}");
        }
    }
}

#[test]
#[ignore = "requires hardware GPU"]
fn resident_loader_rebinds_windows_and_indices() {
    let run = Run::new();
    let dataset = run.tensor(vec![5, 2], (0..10).map(|i| i as f64).collect());
    let ids = |data| {
        Value::Tensor(Rc::from(
            run.store
                .borrow_mut()
                .insert(vec![3], Dtype::I64, data)
                .unwrap(),
        ))
    };
    let order = ids(vec![3., -1., 0.]);
    let mut batches = vec![];
    for start in [0, 2, 1] {
        let chunk = run.op(
            "narrow",
            vec![
                dataset.clone(),
                Value::Int(0),
                Value::Int(start),
                Value::Int(2),
            ],
        );
        let shuffled = run.op(
            "gather",
            vec![dataset.clone(), order.clone(), Value::Int(0)],
        );
        batches.push((chunk, shuffled, start));
    }
    assert_eq!(run.session.metrics()["uploads"], 2);
    assert_eq!(run.session.metrics()["readbacks"], 0);
    assert_eq!(run.session.metrics()["loader_batches"], 6);
    assert_eq!(run.session.metrics()["graph_replays"], 4);
    for (chunk, shuffled, start) in batches {
        assert_eq!(
            run.read(&chunk),
            (start * 2..start * 2 + 4)
                .map(|x| x as f64)
                .collect::<Vec<_>>()
        );
        assert_eq!(run.read(&shuffled), [6., 7., 8., 9., 0., 1.]);
    }
    let err = dispatch(
        "gather",
        vec![dataset, ids(vec![1., -6., 0.])],
        &run.store,
        Some(&run.session),
    )
    .unwrap_err();
    assert_eq!(err.code, "TSF-022");
}

#[test]
#[ignore = "requires hardware GPU"]
fn async_forward_error_precedes_reverse_and_reaches_host() {
    let run = Run::new();
    let x = run.parameter(vec![2]);
    let big = run.tensor(vec![2], vec![1., 1e30]);
    let sq = run.record("multiply", vec![big.clone(), big]);
    let y = run.record("multiply", vec![sq, x.clone()]);
    let loss = run.record("sum", vec![y]);
    run.record("grad", vec![loss, array(vec![x])]);
    let err = run.session.flush().unwrap_err();
    assert_eq!(err.code, "TSF-010");
    assert!(err.message.ends_with("index 1"));
    assert_eq!(run.session.metrics()["async_submissions"], 1);
    assert_eq!(run.session.metrics()["synchronizations"], 1);
}

#[test]
#[ignore = "requires hardware GPU"]
fn rectangular_register_tiles_and_reverse_scratch_preserve_requested_gradients() {
    let run = Run::new();
    let a = run.parameter(vec![36, 40]);
    let b = run.parameter(vec![40, 44]);
    let y = run.op("matmul", vec![a.clone(), b.clone()]);
    let mut v = y.clone();
    for _ in 0..7 {
        v = run.op("negate", vec![v]);
    }
    let loss = run.op("mean", vec![v]);
    run.compare(loss, vec![a, b, y.clone(), y]);
    assert!(run.session.metrics()["reverse_reuses"].as_u64().unwrap() > 0);
}

#[test]
#[ignore = "requires hardware GPU"]
fn pipeline_reports_first_invalid_step_before_host_access() {
    let run = Run::new();
    let mut w = run.parameter(vec![2]);
    for index in [1, 0] {
        let mut data = vec![1.; 2];
        data[index] = 1e30;
        let big = run.tensor(vec![2], data);
        let sq = run.record("multiply", vec![big.clone(), big]);
        let pred = run.record("multiply", vec![sq, w.clone()]);
        let loss = run.record("sum", vec![pred]);
        let Value::Array(g) = run.record("grad", vec![loss, array(vec![w.clone()])]) else {
            panic!()
        };
        let next = crate::optimizer_dispatch::dispatch(
            "sgd",
            vec![w, g.borrow()[0].clone(), Value::Float(0.1)],
            &run.store,
            Some(&run.session),
        )
        .unwrap();
        let cast = run.op("cast", vec![next, Value::String(Rc::from("f32"))]);
        w = run.op("parameter", vec![cast]);
    }
    assert_eq!(run.session.metrics()["pipelined_steps"], 2);
    let error = run.session.flush().unwrap_err();
    assert_eq!(error.code, "TSF-010");
    assert!(error.message.ends_with("index 1"));
}
