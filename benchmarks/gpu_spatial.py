"""Compare Phase 4 and current spatial Tensor operations on identical inputs."""

import argparse
import json
from pathlib import Path
import statistics
import tempfile

from gpu_batch import ROOT, compare, execute, tensor
from gpu_nn import program

CONV = "let z = tensor.conv2d(x, w, b, [1, 1], [1, 1], [1, 1], 1)"
FUSED = [CONV, "let h = tensor.relu(z)"]
CASES = {
    "conv": ("xwb", [CONV], "z", 1),
    "max_pool": ("a", ["let y = tensor.max_pool2d(a, [2, 2], [2, 2])"], "y", 1),
    "avg_pool": ("a", ["let y = tensor.avg_pool2d(a, [3, 3], [2, 2], [1, 1], false)"], "y", 1),
    "transpose": ("a", ["let y = tensor.transpose(a, 1, 3)"], "y", 1),
    "conv_relu": ("xwb", FUSED, "h", 1),
    "combined": ("xwb", FUSED + [
        "let p = tensor.max_pool2d(h, [2, 2], [2, 2])",
        "let q = tensor.avg_pool2d(p, [3, 3], [1, 1], [1, 1], false)",
        "let y = tensor.transpose(q, 1, 3)",
    ], "y", 4),
    # Both builds support GPU ReLU. Rebinding across loop iterations frees
    # the old activation before the next iteration requests its buffer.
    "reuse": ("a", ["let i = 0", "while i < 32 {", "  a = tensor.relu(a)",
                    "  i = i + 1", "}"], "a", 32),
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--repeats", type=int, default=7)
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("repeats must be positive")
    shapes = {"x": [1, 4, 128, 128], "w": [8, 4, 3, 3], "b": [8], "a": [1, 8, 256, 256]}
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        path = root / "work.rsn"
        init = []
        for stream, (key, shape) in enumerate(shapes.items()):
            std = 0.1 if key in "wb" else 1.0
            init += [f'let {key} = tensor.random_normal({shape}, 0.0, {std}, 42, {stream}, "f32")',
                     f'tensor.save({key}, "{key}.rstensor")']
        path.write_text(program(init))
        execute(path, args.host, "cpu")
        hosts = [("phase4", args.baseline), ("phase5", args.host)]
        for case, (inputs, ops, result, dispatches) in CASES.items():
            lines = [f'let {key} = tensor.load("{key}.rstensor")' for key in inputs]
            path.write_text(program(lines + ops + [f'tensor.save({result}, "output.rstensor", true)']))
            execute(path, args.host, "cpu")
            reference = tensor(root / "output.rstensor")
            outputs, metrics = {}, {}
            times = {label: [] for label, _ in hosts}
            for iteration in range(args.repeats + 1):
                for label, host in (hosts if iteration % 2 == 0 else reversed(hosts)):
                    ms, metrics[label] = execute(path, host, "gpu")
                    if iteration:
                        times[label].append(ms)
                    value = tensor(root / "output.rstensor")
                    if label in outputs and value != outputs[label]:
                        raise ValueError("non-repeatable output")
                    outputs[label] = value
            gpu = metrics["phase5"]
            assert gpu["dispatches"] == dispatches, (case, gpu)
            assert gpu["conv_relu_fusions"] == int(case in ("conv_relu", "combined"))
            if case == "reuse":
                assert gpu["buffer_pool_hits"] > 0
            error = compare(outputs["phase4"], outputs["phase5"])
            cpu_error = compare(reference, outputs["phase5"])
            # Absolute tolerance for these fixed, unit-scale random inputs.
            assert max(error["max_abs"], cpu_error["max_abs"]) <= 1e-5
            if case in ("transpose", "max_pool", "reuse"):
                assert error["bit_equal"] and cpu_error["bit_equal"]
            print(json.dumps(dict(case=case, shape=outputs["phase5"][0], ms=times,
                                  medians={k: statistics.median(v) for k, v in times.items()},
                                  metrics=metrics, error=error, cpu_error=cpu_error)), flush=True)


if __name__ == "__main__":
    main()
