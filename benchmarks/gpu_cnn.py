"""Compare a resident convolutional AdamW graph to the explicit Phase 12 loop."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

from gpu_batch import ROOT, compare, tensor


def program(steps, fused, activation):
    text = Path(__file__).with_suffix(".rsn").read_text()
    line = next(l for l in text.splitlines() if "train_conv_adamw" in l)
    if fused:
        text = text.replace(",64,", f",{steps},")
    else:
        text = text.replace(line, f'''    let trained = tensor.parameter(weights)
    let m = tensor.zeros([32,32,3,3],"f32")
    let v = tensor.zeros([32,32,3,3],"f32")
    let step = 1
    while step <= {steps} {{
      let a = tensor.conv2d(samples,trained,null,[1,1],[1,1],[1,1],1)
      let e = tensor.subtract(tensor.relu(a),targets)
      let loss = tensor.mean(tensor.multiply(e,e))
      let g = tensor.grad(loss,[trained])
      let next = optimizer.adamw(trained,g[0],m,v,step,0.001,0.9,0.999,0.00001,0.01)
      m = optimizer.adam_moment1(g[0],m,0.9)
      v = optimizer.adam_moment2(g[0],v,0.999)
      trained = tensor.parameter(tensor.cast(next,"f32"))
      step = step + 1
    }}''')
    if activation:
        text = text.replace("let samples =", "let raw =").replace(
            "    let targets", "    let samples = tensor.relu(raw)\n    let targets")
    return text.replace("    let z =", '    tensor.save(trained,"weights.rstensor",true)\n    let z =')


def run(args, folder, activation):
    path = folder / "train.rsn"
    cache = folder / "tiles"

    def measure(mode):
        cpu = mode.startswith("cpu")
        old = mode.startswith("phase12")
        path.write_text(program(args.steps, not old and mode != "cpu", activation))
        env = dict(os.environ, REASONSCRIPT_RUNTIME_HOST=str((args.baseline if old else args.host).resolve()),
                   REASONSCRIPT_NUMERIC_MODE="native-fast", REASONSCRIPT_GPU_MIXED=str(int("mixed" in mode)),
                   REASONSCRIPT_GPU_ACTIVATIONS_F16=str(int(activation)),
                   REASONSCRIPT_GPU_AUTOTUNE=str(int("tune" in mode)), REASONSCRIPT_GPU_TUNE_DIR=str(cache))
        start = time.perf_counter()
        proc = subprocess.run([ROOT / "reason", "run", path, "--allow-write", "--device",
                               "cpu" if cpu else "gpu", "--json"], capture_output=True, env=env)
        elapsed = 1000 * (time.perf_counter() - start)
        doc = json.loads(proc.stdout)
        if proc.returncode:
            raise RuntimeError(doc.get("diagnostics", proc.stderr))
        result = doc["runtime_result"]
        metrics = result["runtime_metrics"].get("gpu", {})
        return elapsed, result["result"], tensor(folder / "weights.rstensor"), metrics

    _, loss, weights, _ = measure("cpu")
    modes = ["phase12", "phase13", "phase12_mixed", "phase13_mixed",
             "phase12_mixed_tune", "phase13_mixed_tune"]
    if activation:
        modes = [m for m in modes if "mixed" in m]
    for i in range(args.rounds):
        for mode in (["cpu_graph"] if not i else []) + modes[i:] + modes[:i]:
            elapsed, actual, data, metrics = measure(mode)
            error = compare(weights, data)
            if mode.startswith("phase13"):
                assert metrics["cnn_submissions"] == 1 and metrics["cnn_steps"] == args.steps
                if activation:
                    assert metrics["conv_half_gradients"] == args.steps
                if "tune" in mode and i:
                    assert metrics["autotune_disk_hits"] == 2
            print(json.dumps(dict(activation=activation, mode=mode, round=i, ms=elapsed,
                                  loss=actual, cpu_loss=loss, error=error, metrics=metrics)), flush=True)
            assert error["max_abs"] < (0.005 if "mixed" in mode else 0.0001), error


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--steps", type=int, default=64)
    parser.add_argument("--rounds", type=int, default=6)
    args = parser.parse_args()
    for activation in (False, True):
        with tempfile.TemporaryDirectory() as directory:
            run(args, Path(directory), activation)
