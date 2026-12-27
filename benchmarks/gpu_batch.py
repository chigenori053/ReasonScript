"""Compare two GPU hosts using identical inputs, including CLI startup and I/O."""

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


def execute(path, host, device):
    start = time.perf_counter()
    raw = subprocess.run(
        [ROOT / "reason", "run", path, "--allow-read", "--allow-write",
         "--device", device, "--json"],
        env=dict(os.environ, REASONSCRIPT_RUNTIME_HOST=str(host.resolve()),
                 REASONSCRIPT_NUMERIC_MODE="native-fast"),
        capture_output=True, text=True,
    )
    elapsed = (time.perf_counter() - start) * 1000
    doc = json.loads(raw.stdout)
    if raw.returncode:
        raise RuntimeError(doc.get("diagnostics", raw.stderr))
    result = doc["runtime_result"]
    metrics = result["runtime_metrics"].get("gpu", {})
    if device == "gpu" and not metrics.get("adapter"):
        raise ValueError("GPU was not used")
    return elapsed, metrics


def tensor(path):
    data = path.read_bytes()
    end = 12 + int.from_bytes(data[8:12], "little")
    header = json.loads(data[12:end])
    values = array.array({"f32": "f", "f64": "d"}[header["dtype"]], data[end:])
    return header["shape"], values


def compare(reference, candidate):
    shape, left = reference
    other_shape, right = candidate
    assert shape == other_shape and left.typecode == right.typecode
    assert len(left) == len(right) == math.prod(shape)
    maximum = square = 0.0
    for a, b in zip(left, right):
        if not math.isfinite(a) or not math.isfinite(b):
            raise ValueError("non-finite result")
        maximum = max(maximum, abs(a - b))
        square += (a - b) ** 2
    return {"count": len(left), "max_abs": maximum, "rmse": math.sqrt(square / len(left)),
            "bit_equal": left.tobytes() == right.tobytes()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--repeats", type=int, default=5)
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("--repeats must be positive")
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        path = root / "work.rsn"
        path.write_text("""module Inputs {
  calculation Generate -> int {
    let a = tensor.random_normal([1024,1024], 0.0, 0.03, 42, 0, "f32")
    let b = tensor.random_normal([1024,1024], 0.0, 0.03, 42, 1, "f32")
    tensor.save(a, "a.rstensor")
    tensor.save(b, "b.rstensor")
    result = 1
  }
}
""")
        execute(path, args.host, "cpu")
        for case in ("chain", "reduce", "combined"):
            lines = ['let a = tensor.load("a.rstensor")']
            if case != "reduce":
                lines += ['let b = tensor.load("b.rstensor")', "let x0 = tensor.matmul(a,b)"]
                for i in range(6):
                    lines += [f"let y{i} = tensor.add(x{i},a)",
                              f"let x{i+1} = tensor.multiply(y{i},y{i})"]
            source = "a" if case == "reduce" else "x6"
            if case == "chain":
                names = ["x6"]
            else:
                names = ["total", "average", "rows", "columns"]
                lines += [f"let total = tensor.sum({source})",
                          f"let average = tensor.mean({source})",
                          f"let rows = tensor.sum({source}, 1, true)",
                          f"let columns = tensor.mean({source}, 0)"]
            lines += [f'tensor.save({name}, "{name}.rstensor", true)' for name in names]
            path.write_text("module Batch {\n  calculation Run -> int {\n    "
                            + "\n    ".join(lines) + "\n    result = 1\n  }\n}\n")
            results = {}
            hosts = [("phase2", args.baseline), ("phase3", args.host)]
            times = {label: [] for label, _ in hosts}
            metrics = {}
            for iteration in range(1 + args.repeats):
                # Reverse the order on alternate runs to reduce thermal bias.
                for label, host in (hosts if iteration % 2 == 0 else reversed(hosts)):
                    ms, metrics[label] = execute(path, host, "gpu")
                    times[label].append(ms)
                    current = {key: tensor(root / f"{key}.rstensor") for key in names}
                    if label in results and current != results[label]:
                        raise ValueError("non-repeatable output")
                    results[label] = current
            for label, _ in hosts:
                print(case, label, round(statistics.median(times[label][1:]), 2),
                      metrics[label], flush=True)
            gpu = metrics["phase3"]
            assert gpu["batches"] == 1
            assert gpu["fused_pairs"] == (0 if case == "reduce" else 6)
            assert gpu["reductions"] == (0 if case == "chain" else 4)
            for key in names:
                error = compare(results["phase2"][key], results["phase3"][key])
                print(key, error, flush=True)
                if case == "chain" and not error["bit_equal"]:
                    raise ValueError("fused chain differs from baseline")


if __name__ == "__main__":
    main()
