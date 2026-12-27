"""Compare repeated NCHW convolutions against a saved Phase 12 host and CPU."""
import argparse
import json
import os
from pathlib import Path
import statistics
import tempfile
from unittest.mock import patch

from gpu_batch import ROOT, compare, execute, tensor
from gpu_nn import program


def run(args, folder, size):
    path = folder / "conv.rsn"
    shapes = {"x": [2, 32, 32, 32], "w": [64, 32, size, size], "b": [64]}
    path.write_text(program([
        f'let {key} = tensor.random_normal({shape}, 0.0, 0.05, 42, {i}, "f32")'
        for i, (key, shape) in enumerate(shapes.items())
    ] + [f'tensor.save({key}, "{key}.rstensor", true)' for key in shapes]))
    execute(path, args.host, "cpu")
    pad = size // 2
    conv = f"tensor.conv2d(x,w,b,[1,1],[{pad},{pad}],[1,1],1)"

    def workload(count):
        path.write_text(program([f'let {key} = tensor.load("{key}.rstensor")' for key in shapes] + [
            f"let y = {conv}", "let i = 1", f"while i < {count} {{", f"y = {conv}",
            "i = i + 1", "}", 'tensor.save(y, "out.rstensor", true)']))

    workload(1)
    execute(path, args.host, "cpu")
    output = folder / "out.rstensor"
    cpu = tensor(output)
    workload(16)
    hosts = [("phase12", args.baseline), ("phase13", args.host)]
    for i in range(args.rounds):
        for name, host in hosts[::1 if i % 2 == 0 else -1]:
            with patch.dict(os.environ, REASONSCRIPT_GPU_TIMING="1", REASONSCRIPT_GPU_MIXED="1"):
                _, metrics = execute(path, host, "gpu")
            error = compare(cpu, tensor(output))
            kernels = metrics["kernel_ns"]
            assert kernels and error["max_abs"] < 0.002, error
            if name == "phase13":
                assert metrics["simd_convolutions"] == 16
            # Sum per-pass medians to include column preparation. One-time
            # weight packing is reported separately in the raw counters.
            us = {k: statistics.median(v[1:] or v) / 1000 for k, v in kernels.items() if v}
            print(json.dumps(dict(size=size, name=name, cpu=error, kernel_us=us,
                                  steady_us=sum(v for k, v in us.items() if k != "pack_half"),
                                  metrics=metrics)), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--rounds", type=int, default=4)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        for size in (1, 3):
            run(args, Path(directory), size)
