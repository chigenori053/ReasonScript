"""Measure native-fast inference with a saved Phase 3 host and the current GPU host."""

import argparse
import json
import math
from pathlib import Path
import statistics
import tempfile

from gpu_batch import ROOT, compare, execute, tensor

CASES = {
    "relu": ("x", ["tensor.relu(x)"]),
    "linear": ("xwb", ["tensor.linear(x, w, b)"]),
    "softmax": ("x", ["tensor.softmax(x, 1)"]),
    "explicit": ("xwb", ["tensor.matmul(x, w)", "tensor.add(t0, b)", "tensor.relu(t1)"]),
    "linear_relu": ("xwb", ["tensor.linear(x, w, b)", "tensor.relu(t0)"]),
    "inference": ("xwb", ["tensor.linear(x, w, b)", "tensor.relu(t0)", "tensor.softmax(t1, 1)"]),
}


def program(lines):
    return "module Neural {\n  calculation Run -> int {\n    " + "\n    ".join(
        lines + ["result = 1"]) + "\n  }\n}\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--repeats", type=int, default=7)
    parser.add_argument("--size", type=int, default=1024)
    args = parser.parse_args()
    n = args.size
    if args.repeats < 1 or n < 1:
        parser.error("size and repeats must be positive")
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        path = root / "work.rsn"
        init = []
        for stream, (name, std) in enumerate(zip("xwb", [1.0, n ** -0.5, 0.1])):
            shape = [n] if name == "b" else [n, n]
            init += [f'let {name} = tensor.random_normal({shape}, 0.0, {std:.16f}, 42, {stream}, "f32")',
                     f'tensor.save({name}, "{name}.rstensor")']
        path.write_text(program(init))
        execute(path, args.host, "cpu")
        hosts = [("phase3", args.baseline), ("phase4", args.host)]
        for case, (inputs, ops) in CASES.items():
            lines = [f'let {key} = tensor.load("{key}.rstensor")' for key in inputs]
            lines += [f"let t{i} = {op}" for i, op in enumerate(ops)]
            lines += [f'tensor.save(t{len(ops)-1}, "output.rstensor", true)']
            path.write_text(program(lines))
            results, metrics = {}, {}
            times = {label: [] for label, _ in hosts}
            for iteration in range(args.repeats + 1):
                for label, host in (hosts if iteration % 2 == 0 else reversed(hosts)):
                    ms, metrics[label] = execute(path, host, "gpu")
                    if iteration:
                        times[label].append(ms)
                    current = tensor(root / "output.rstensor")
                    if label in results and current != results[label]:
                        raise ValueError("non-repeatable result")
                    results[label] = current
            gpu = metrics["phase4"]
            assert gpu["operations"] == len(ops)
            assert gpu["linear_relu_fusions"] == int(len(ops) > 1)
            assert gpu["dispatches"] == (2 if case == "inference" else 1)
            error = compare(results["phase3"], results["phase4"])
            if case in ("softmax", "inference"):
                values = results["phase4"][1]
                assert min(values) >= 0 and max(values) <= 1
                error["max_row_sum_error"] = max(
                    abs(math.fsum(values[i:i+n]) - 1) for i in range(0, len(values), n))
            print(json.dumps(dict(case=case, size=n, ms=times,
                                  medians={k: statistics.median(v) for k, v in times.items()},
                                  metrics=metrics, error=error)), flush=True)


if __name__ == "__main__":
    main()
