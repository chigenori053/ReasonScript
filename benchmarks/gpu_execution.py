"""Benchmark Phase 12 and 13 on the same resident mini-batch training jobs."""
import argparse
import json
import os
from pathlib import Path
import statistics
import tempfile
from unittest.mock import patch

from gpu_batch import ROOT, compare, execute, tensor
from gpu_nn import program
from gpu_optimizers import forward


def workload(name, steps, width=64, batch=128):
    ce = name == "adamw"
    target = "labels" if ce else "y"
    lines = ['let samples = tensor.load("x.rstensor")',
             f'let targets = tensor.load("{target}.rstensor")',
             'let w = tensor.parameter(tensor.load("weights.rstensor"))',
             "let step = 1", "let start = 0", "let gradient = w"]
    outputs = ["w", "gradient", "final_loss"]
    if ce:
        for state in ("m", "v"):
            lines.append(f'let {state} = tensor.zeros([{width}, {width}], "f32")')
            outputs.append(state)
    lines += [f"while step <= {steps} {{",
              f"let x = tensor.narrow(samples, 0, start, {batch})",
              f"let target = tensor.narrow(targets, 0, start, {batch})"]
    lines += forward("", ce) + ["let g = tensor.grad(loss, [w])"]
    if ce:
        lines += ["let next = optimizer.adamw(w, g[0], m, v, step, 0.001, 0.9, 0.999, 0.00001, 0.01)",
                  "m = optimizer.adam_moment1(g[0], m, 0.9)",
                  "v = optimizer.adam_moment2(g[0], v, 0.999)"]
    else:
        lines += ["let next = optimizer.sgd(w, g[0], 0.05)"]
    lines += ['w = tensor.parameter(tensor.cast(next, "f32"))', "gradient = g[0]",
              f"start = (start + {batch}) % 512", "step = step + 1", "}",
              'let ids = tensor.create([0, 100, 234, 399, 450, -1], "i32")',
              "let held = tensor.gather(samples, ids, 0)",
              "let expected = tensor.gather(targets, ids, 0)"]
    lines += [line.replace("(x, w)", "(held, w)").replace("target", "expected")
              for line in forward("final_", ce)]
    lines += [f'tensor.save({k}, "out-{k}.rstensor", true)' for k in outputs]
    return program(lines), outputs


def run(args, path, name):
    source, outputs = workload(name, args.steps, args.width, args.batch)
    path.write_text(source)
    builds = ["phase12", "phase13", "phase12_mixed", "phase13_mixed"]
    if args.storage:
        builds += ["storage_mixed"]
    if args.ablation:
        builds += ["no_graph", "sync", "no_pipeline"]
    times = {mode: [] for mode in builds}
    metrics, values = {}, {}

    def measure(mode):
        host = args.baseline if mode.startswith("phase12") else args.host
        with patch.dict(os.environ, REASONSCRIPT_GPU_GRAPH=str(int(mode != "no_graph")),
                        REASONSCRIPT_GPU_PIPELINE=str(int(mode != "no_pipeline")),
                        REASONSCRIPT_GPU_ASYNC=str(int(mode != "sync")),
                        REASONSCRIPT_GPU_MIXED=str(int(mode.endswith("_mixed"))),
                        REASONSCRIPT_GPU_STORAGE_F16=str(int(mode=="storage_mixed")),
                        REASONSCRIPT_GPU_TIMING="0"):
            ms, data = execute(path, host, "cpu" if mode == "cpu" else "gpu")
        result = {k: tensor(path.parent / f"out-{k}.rstensor") for k in outputs}
        if mode in values and result != values[mode]:
            raise ValueError(f"non-repeatable output in {mode}")
        values[mode] = result
        if mode != "cpu" and not mode.startswith("phase12"):
            assert data["loader_batches"] == 2 * args.steps + 2, data
            assert data["backward_passes"] == args.steps, data
            assert data["readbacks"] == len(outputs), data
            assert data["native_fp16"] == mode.endswith("_mixed"), data
            pipelined = 0 if mode in ("sync", "no_pipeline") else args.steps
            assert data["pipelined_steps"] == pipelined, data
            assert data["async_submissions"] == (0 if mode == "sync" else args.steps + pipelined), data
            if args.steps > 1 and mode != "no_graph":
                assert data["merged_passes"] > 0, data
            if args.steps > 2:
                assert (data["graph_replays"] > 0) == (mode != "no_graph"), data
        return ms, data

    measure("cpu")
    for i in range(args.repeats + 1):
        j = i % len(builds)
        for mode in builds[j:] + builds[:j]:
            ms, metrics[mode] = measure(mode)
            if i:
                times[mode].append(ms)
    errors = {k: {ref: {out: compare(values[ref][out], values[k][out]) for out in outputs}
                  for ref in ("cpu", "phase12", "phase12_mixed")} for k in builds}
    print(json.dumps(dict(case=name, steps=args.steps, width=args.width, batch=args.batch, ms=times, metrics=metrics,
                          medians={k: statistics.median(t) for k, t in times.items()},
                          losses={k: v["final_loss"][1][0] for k, v in values.items()},
                          errors=errors)), flush=True)
    for mode in builds:
        if mode in ("sync", "no_graph", "no_pipeline"):
            assert values[mode] == values["phase13"]
        limit = 0.002 if mode.endswith("_mixed") else 1e-5
        assert max(e["max_abs"] for e in errors[mode]["cpu"].values()) < limit, mode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--repeats", type=int, default=7)
    parser.add_argument("--width", type=int, default=64)
    parser.add_argument("--batch", type=int, choices=(32,64,128,256,512), default=128)
    parser.add_argument("--steps", type=int, default=16)
    parser.add_argument("--storage", action="store_true")
    parser.add_argument("--ablation", action="store_true")
    args = parser.parse_args()
    if min(args.steps, args.repeats) < 1:
        parser.error("steps and repeats must be positive")
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "train.rsn"
        init = []
        for i, key in enumerate(("x", "weights", "y")):
            scale = 0.05 if key == "weights" else 1.0
            rows = args.width if key == "weights" else 512
            init += [f'let {key} = tensor.random_normal([{rows}, {args.width}], 0.0, {scale}, 42, {i}, "f32")',
                     f'tensor.save({key}, "{key}.rstensor")']
        init += ['let labels = tensor.softmax(y, 1)', 'tensor.save(labels, "labels.rstensor")']
        path.write_text(program(init))
        execute(path, args.host, "cpu")
        for name in ("sgd", "adamw"):
            run(args, path, name)


if __name__ == "__main__":
    main()
