"""Compare 512-square matrix products on two timestamp-capable GPU hosts."""
import argparse
import json
import os
from pathlib import Path
import statistics
import tempfile
from unittest.mock import patch

from gpu_batch import ROOT, compare, execute, tensor
from gpu_nn import program


def benchmark(path, baseline, host):
    inputs = [f'let {key} = tensor.random_normal([512,512], 0.0, 0.1, 42, {i}, "f32")'
              for i, key in enumerate("ab")]
    path.write_text(program(inputs + [f'tensor.save({key}, "{key}.rstensor")' for key in "ab"]))
    execute(path, host, "cpu")

    def workload(count):
        path.write_text(program([
            'let a = tensor.load("a.rstensor")', 'let b = tensor.load("b.rstensor")',
            'let product = tensor.matmul(a, b)', 'let i = 1', f'while i < {count} {{',
            'product = tensor.matmul(a, b)', 'i = i + 1', '}',
            'tensor.save(product, "output.rstensor", true)']))

    output = path.parent / "output.rstensor"
    workload(1)
    execute(path, host, "cpu")
    cpu = tensor(output)
    workload(32)
    modes = ["phase12", "phase13", "phase12_mixed", "phase13_mixed"]
    samples = {key: [] for key in modes}
    results = {}
    for i in range(len(modes)):
        for mode in modes[i:] + modes[:i]:
            mixed = mode.endswith("_mixed")
            with patch.dict(os.environ, REASONSCRIPT_GPU_TIMING="1",
                            REASONSCRIPT_GPU_MIXED=str(int(mixed))):
                _, metrics = execute(path, baseline if mode.startswith("phase12") else host, "gpu")
            assert metrics["native_fp16"] == mixed
            kernels = metrics["kernel_ns"]
            if not kernels:
                raise RuntimeError("GPU timestamp queries unavailable")
            times = kernels.get("simd_matmul", kernels.get("matmul4", []))[1:]
            if not times:
                raise RuntimeError("no valid samples after warmup")
            current = tensor(output)
            if mode in results:
                assert compare(results[mode], current)["bit_equal"]
            results[mode] = current
            samples[mode].append(dict(ns=times, packs=metrics["fp16_packs"], cache_hits=metrics.get("pack_cache_hits", 0), packing_ns=kernels.get("pack_half", []), kernel="simd_matmul" if "simd_matmul" in kernels else "matmul4", dropped=metrics["timing_dropped"]))
    for mode, rows in samples.items():
        reference = results[mode.replace("phase13", "phase12")]
        errors = compare(cpu, results[mode])
        print(json.dumps(dict(mode=mode, adapter=metrics["adapter"], samples=rows,
                              median_ms=statistics.median(t for row in rows for t in row["ns"]) / 1e6,
                              cpu=errors, phase12=compare(reference, results[mode]))))
        assert errors["max_abs"] < (0.002 if mode.endswith("_mixed") else 1e-5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "ReasonRuntime/target/release/reason-runtime-host")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as folder:
        benchmark(Path(folder) / "matmul.rsn", args.baseline, args.host)
