//! Warm per-operation medians, including GPU packing, transfers and readback.
use reasonscript_tensor_core::{ops, Dtype, TensorData};
use reasonscript_tensor_gpu::{Gpu, Op};
use std::time::Instant;

fn measure(mut run: impl FnMut() -> Vec<f64>) -> (f64, Vec<f64>) {
    let output = run();
    let mut times = [0.; 7];
    for time in &mut times {
        let start = Instant::now();
        let result = run();
        *time = start.elapsed().as_secs_f64() * 1000.;
        assert_eq!(result, output);
    }
    times.sort_by(f64::total_cmp);
    (times[3], output)
}

fn main() -> Result<(), String> {
    let start = Instant::now();
    let gpu = Gpu::new()?;
    println!(
        "{} init_ms={:.3}",
        gpu.adapter,
        start.elapsed().as_secs_f64() * 1000.
    );
    let mut seed = 42u32;
    let mut input = |shape: Vec<usize>| TensorData {
        data: (0..shape.iter().product::<usize>())
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                ((seed as i32 as f32) / 2147483648.) as f64
            })
            .collect(),
        shape,
        dtype: Dtype::F32,
    };
    for (op, shape) in [(Op::Add, vec![262144]), (Op::Multiply, vec![262144])]
        .into_iter()
        .chain([64, 128, 256, 512, 1024, 2048].map(|n| (Op::Matmul { m: n, k: n, n }, vec![n, n])))
    {
        let a = input(shape.clone());
        let b = input(shape.clone());
        let cpu = |parallel| {
            let f = |x, y| if matches!(op, Op::Add) { x + y } else { x * y };
            match (op, parallel) {
                (Op::Matmul { .. }, false) => ops::matmul(&a, &b),
                (Op::Matmul { .. }, true) => ops::matmul_parallel(&a, &b),
                (_, false) => ops::broadcast_binary(&a, &b, f, None),
                (_, true) => ops::broadcast_binary_parallel(&a, &b, f, None),
            }
            .unwrap()
            .2
        };
        let (seq, reference) = measure(|| cpu(false));
        let (rayon, parallel) = measure(|| cpu(true));
        assert_eq!(reference, parallel);
        let (ms, actual) = measure(|| gpu.run(op, &a.data, &b.data).unwrap());
        assert_eq!(reference.len(), actual.len());
        let mut max = 0f64;
        let mut sum = 0.;
        let mut exact = 0;
        for (&r, &v) in reference.iter().zip(&actual) {
            assert!(v.is_finite());
            let diff = (v - r).abs();
            max = max.max(diff);
            sum += diff * diff;
            exact += usize::from(v == r as f32 as f64);
        }
        println!("{op:?} {shape:?} seq_ms={seq:.4} rayon_ms={rayon:.4} gpu_ms={ms:.4} speedup={:.2} max_abs={max:.6e} rmse={:.6e} f32_match={exact}/{}",rayon/ms,(sum/actual.len() as f64).sqrt(),actual.len());
    }
    Ok(())
}
