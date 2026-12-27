"""End-to-end comparisons against Phase 6. Profile GPU passes separately."""
import argparse
import json
import os
from pathlib import Path
import statistics
import tempfile
from unittest.mock import patch

from gpu_batch import ROOT, compare, execute, tensor
from gpu_nn import program

STEPS = 5
N = 64
CASES = ("sgd", "momentum", "adam", "adamw")


def forward(prefix, ce):
    z = prefix + "z"
    lines = [f"let {z} = tensor.matmul(x, w)"]
    if ce:
        lines += [f"let {prefix}p = tensor.softmax({z}, 1)",
                  f"let {prefix}logs = tensor.log({prefix}p)",
                  f"let {prefix}terms = tensor.multiply(target, {prefix}logs)",
                  f"let {prefix}rows = tensor.sum({prefix}terms, 1)",
                  f"let {prefix}loss = tensor.mean(tensor.negate({prefix}rows))"]
    else:
        lines += [f"let {prefix}e = tensor.subtract({z}, target)",
                  f"let {prefix}loss = tensor.mean(tensor.multiply({prefix}e, {prefix}e))"]
    return lines


def workload(name):
    ce = name.startswith("adam")
    target = "labels" if ce else "y"
    lines = ['let x = tensor.load("x.rstensor")',
             'let w = tensor.parameter(tensor.load("weights.rstensor"))',
             f'let target = tensor.load("{target}.rstensor")',
             'let gradout = w', 'let step = 1']
    outputs = ["w", "gradout", "final_loss"]
    for state in (["m", "v"] if ce else ["m"] if name == "momentum" else []):
        lines.append(f'let {state} = tensor.zeros([{N}, {N}], "f32")')
        outputs.append(state)
    lines += [f"while step <= {STEPS} {{"] + forward("", ce)
    lines += ["let g = tensor.grad(loss, [w])"]
    if ce:
        decay = ", 0.01" if name == "adamw" else ""
        lines += [f"let next = optimizer.{name}(w, g[0], m, v, step, 0.001, 0.9, 0.999, 0.00001{decay})",
                  "m = optimizer.adam_moment1(g[0], m, 0.9)",
                  "v = optimizer.adam_moment2(g[0], v, 0.999)"]
    elif name == "momentum":
        lines += ["let next = optimizer.momentum(w, g[0], m, 0.05, 0.9)",
                  "m = optimizer.momentum_velocity(g[0], m, 0.9)"]
    else:
        lines += ["let next = optimizer.sgd(w, g[0], 0.05)"]
    lines += ['w = tensor.parameter(tensor.cast(next, "f32"))', "gradout = g[0]",
              "step = step + 1", "}"] + forward("final_", ce)
    lines += [f'tensor.save({k}, "out-{k}.rstensor", true)' for k in outputs]
    return program(lines), outputs


def run(args, path, name):
    source, outputs = workload(name)
    path.write_text(source)
    hosts = {"phase6": args.baseline, "fp32": args.host, "mixed": args.host}
    values, metrics, profiles = {}, {}, {}
    times = {key: [] for key in hosts}

    def measure(key, host, profile=False):
        with patch.dict(os.environ, REASONSCRIPT_GPU_TIMING=str(int(profile)),
                        REASONSCRIPT_GPU_MIXED=str(int(key == "mixed"))):
            ms, data = execute(path, host, "cpu" if key == "cpu" else "gpu")
        result = {k: tensor(path.parent / f"out-{k}.rstensor") for k in outputs}
        if key in values and values[key] != result:
            raise ValueError(f"{key} output changed")
        values[key] = result
        if key in ("fp32", "mixed"):
            fusion = "cross_entropy_fusions" if name.startswith("adam") else "mse_fusions"
            assert data[fusion] == STEPS + 1 and data["optimizer_steps"] == STEPS, data
            assert data["backward_update_batches"] == STEPS, data
            assert data["readbacks"] == len(outputs), data
            assert bool(data["fp16_packs"] or data.get("native_fp16")) == (key == "mixed")
        return ms, data

    measure("cpu", args.host)
    for i in range(args.repeats + 1):
        order = list(hosts)
        for key in order[i % 3:] + order[:i % 3]:
            ms, metrics[key] = measure(key, hosts[key])
            if i:
                times[key].append(ms)
    for key in ("fp32", "mixed"):
        _, data = measure(key, args.host, True)
        profiles[key] = {"ns": data["kernel_ns"], "dropped": data["timing_dropped"]}
    errors = {key: {ref: {k: compare(values[ref][k], values[key][k]) for k in outputs}
                    for ref in ("cpu", "phase6")} for key in ("fp32", "mixed")}
    print(json.dumps(dict(case=name, ms=times, medians={k: statistics.median(t) for k, t in times.items()},
                          losses={k: v["final_loss"][1][0] for k, v in values.items()},
                          errors=errors, metrics=metrics, profiles=profiles)), flush=True)
    for key, limit in (("fp32", 1e-5), ("mixed", 1e-3)):
        assert all(e["max_abs"] < limit for ref in errors[key].values() for e in ref.values())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--repeats", type=int, default=7)
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("repeats must be positive")
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "train.rsn"
        init = []
        for i, key in enumerate(("x", "weights", "y")):
            scale = 0.05 if key == "weights" else 1.0
            rows = N if key == "weights" else 2 * N
            init += [f'let {key} = tensor.random_normal([{rows}, {N}], 0.0, {scale}, 42, {i}, "f32")',
                     f'tensor.save({key}, "{key}.rstensor")']
        init += ['let labels = tensor.softmax(y, 1)', 'tensor.save(labels, "labels.rstensor")']
        path.write_text(program(init))
        execute(path, args.host, "cpu")
        for name in CASES:
            run(args, path, name)


if __name__ == "__main__":
    main()
