"""Compare GPU-resident SGD and convolution derivatives with Phase 12 and CPU."""
import argparse
import json
import os
from pathlib import Path
import tempfile
from unittest.mock import patch

from gpu_batch import ROOT, compare, execute, tensor
from gpu_nn import program


def dense(fused):
    lines = ['let x = tensor.random_normal([130,16],0.0,0.5,42,0,"f32")',
             'let y = tensor.random_normal([130,8],0.0,0.5,42,1,"f32")',
             'let w = tensor.parameter(tensor.zeros([16,8],"f32"))']
    if fused:
        lines += ["w = optimizer.train_mse_sgd(x,y,w,256,0.05)"]
    else:
        lines += ["let i = 0", "while i < 256 {",
                  "let error = tensor.subtract(tensor.matmul(x,w),y)",
                  "let loss = tensor.mean(tensor.multiply(error,error))",
                  "let g = tensor.grad(loss,[w])",
                  "let next = optimizer.sgd(w,g[0],0.05)",
                  'w = tensor.parameter(tensor.cast(next,"f32"))', "i = i + 1", "}"]
    return program(lines + ['tensor.save(w,"w.rstensor",true)'])


def gradients():
    return program([
        'let x = tensor.parameter(tensor.random_normal([2,32,16,16],0.0,0.25,42,0,"f32"))',
        'let w = tensor.parameter(tensor.random_normal([32,32,3,3],0.0,0.05,42,1,"f32"))',
        "let i = 0", "let grad = [x,w]", "while i < 8 {",
        'let y = tensor.conv2d(x,w,null,[1,1],[1,1],[1,1],1)',
        'let loss = tensor.mean(tensor.multiply(y,y))',
        'grad = tensor.grad(loss,[x,w])',
        "i = i + 1", "}",
        'tensor.save(grad[0],"x.rstensor",true)', 'tensor.save(grad[1],"w.rstensor",true)'])


def run(args, folder, conv):
    path = folder / "train.rsn"
    names = ["x", "w"] if conv else ["w"]

    def measure(mode):
        path.write_text(gradients() if conv else dense(mode in ("phase13", "cpu_loop")))
        with patch.dict(os.environ, REASONSCRIPT_GPU_MIXED=str(int(conv)),
                        REASONSCRIPT_GPU_AUTOTUNE=str(int(mode == "tuned")),
                        REASONSCRIPT_GPU_TIMING=str(int(conv))):
            ms, metrics = execute(path, args.baseline if mode == "phase12" else args.host,
                                  "cpu" if mode.startswith("cpu") else "gpu")
        return ms, metrics, {k: tensor(folder / f"{k}.rstensor") for k in names}

    _, _, ref = measure("cpu")
    modes = ["phase12", "phase13", "tuned" if conv else "explicit"]
    if not conv:
        assert compare(ref["w"], measure("cpu_loop")[2]["w"])["max_abs"] < 1e-5
    for r in range(args.rounds):
        for mode in modes[::1 if r % 2 == 0 else -1]:
            ms, metrics, values = measure(mode)
            error = {k: compare(ref[k], values[k]) for k in names}
            assert all(v["max_abs"] < (1e-4 if conv else 1e-5) for v in error.values()), error
            if mode == "phase13":
                assert metrics["simd_conv_gradients" if conv else "training_loop_steps"] == (16 if conv else 256)
            if mode == "tuned":
                assert metrics["autotune_shapes"] == 3
            print(json.dumps(dict(conv=conv, mode=mode, ms=ms, cpu=error, metrics=metrics)), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--rounds", type=int, default=5)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        for conv in (True, False):
            run(args, Path(directory), conv)
