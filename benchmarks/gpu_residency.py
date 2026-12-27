"""Compare two release hosts on identical seeded .rsn calculations."""

import argparse
import array
import json
import math
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]


def source(n, pairs, constant):
    lines = [
        "module GpuChain {",
        "  calculation Chain -> float {",
        f'    let a = tensor.random_normal([{n},{n}], 0.0, 0.03, 42, 0, "f32")',
        f'    let b = tensor.random_normal([{n},{n}], 0.0, 0.03, 42, 1, "f32")',
        "    let x0 = tensor.matmul(a,b)",
    ]
    if constant:
        lines[2:4] = [
            f'    let a = tensor.full([{n},{n}], 0.003, "f32")',
            f'    let b = tensor.full([{n},{n}], 0.007, "f32")',
        ]
    for i in range(pairs):
        lines += [
            f"    let y{i} = tensor.add(x{i},a)",
            f"    let x{i+1} = tensor.multiply(y{i},y{i})",
        ]
    lines += [
        f'    tensor.save(x{pairs}, "result.rstensor")',
        f"    result = tensor.scalar(tensor.mean(x{pairs}))",
        "  }",
        "}",
    ]
    return "\n".join(lines)


def measure(path, host, device, repeats):
    times = []
    output = path.with_name("result.rstensor")
    previous = None
    for _ in range(repeats + 1):
        output.unlink(missing_ok=True)
        start = time.perf_counter()
        raw = subprocess.check_output(
            [ROOT / "reason", "run", path, "--allow-write", "--device", device, "--json"],
            env=dict(os.environ, REASONSCRIPT_RUNTIME_HOST=str(host.resolve()),
                     REASONSCRIPT_NUMERIC_MODE="native-fast"),
        )
        times.append((time.perf_counter() - start) * 1000)
        result = json.loads(raw)["runtime_result"]
        payload = output.read_bytes()
        body = payload[12 + int.from_bytes(payload[8:12], "little"):]
        if previous is not None and previous != body:
            raise ValueError("non-repeatable tensor output")
        previous = body
    metrics = result["runtime_metrics"].get("gpu", {})
    if device == "gpu" and not metrics.get("dispatches"):
        raise ValueError("GPU was not used")
    return statistics.median(times[1:]), metrics, body


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--repeats", type=int, default=5)
    parser.add_argument("--constant", action="store_true", help="avoid random input generation")
    args = parser.parse_args()
    cases = [(1024, 6)] if args.constant else [(128, 1), (1024, 1), (1024, 6), (2048, 1)]
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "chain.rsn"
        for n, pairs in cases:
            path.write_text(source(n, pairs, args.constant))
            print(f"n={n} operations={2*pairs+1}", flush=True)
            _, _, cpu = measure(path, args.host, "cpu", 1)
            baseline = None
            for label, host, device in [
                ("phase1", args.baseline, "gpu"),
                ("phase2", args.host, "gpu"),
                ("auto", args.host, "auto"),
            ]:
                ms, metrics, body = measure(path, host, device, args.repeats)
                if len(body) != len(cpu) or len(body) != n*n*4:
                    raise ValueError("unexpected tensor size")
                if baseline is None:
                    baseline = body
                if metrics.get("operations", metrics.get("dispatches", 0)) >= 2*pairs+1 and body != baseline:
                    raise ValueError("GPU result differs from baseline")
                if not metrics.get("dispatches") and body != cpu:
                    raise ValueError("CPU result differs from reference")
                maximum = square = 0.0
                for a,b in zip(array.array("f", body), array.array("f", cpu)):
                    if not math.isfinite(a) or not math.isfinite(b):
                        raise ValueError("non-finite value")
                    maximum = max(maximum, abs(a-b))
                    square += (a-b)**2
                print(label, round(ms,2), "ms", metrics,
                      "max_abs", maximum, "rmse", math.sqrt(square)/n, flush=True)


if __name__ == "__main__":
    main()
