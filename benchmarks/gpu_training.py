"""Compare Phase 5 with resident GPU backpropagation and SGD."""
import argparse
import json
from pathlib import Path
import statistics
import tempfile

from gpu_batch import ROOT, compare, execute, tensor
from gpu_nn import program

CONV = "tensor.conv2d(x, w, b, [1, 1], [1, 1], [1, 1], 1)"
FORWARD = ["let z = " + CONV, "let h = tensor.relu(z)",
           "let err = tensor.subtract(h, target)",
           "let loss = tensor.mean(tensor.multiply(err, err))"]


def case(name):
    if name == "tiles":
        return ["let y = " + CONV, "let i = 1", "while i < 32 {",
                "  y = " + CONV, "  i = i + 1", "}"], ["y"]
    if name == "backward":
        return (["x = tensor.parameter(x)", "w = tensor.parameter(w)",
                 "b = tensor.parameter(b)"] + FORWARD +
                ["let g = tensor.grad(loss, [x, w, b])",
                 "let dx = g[0]", "let dw = g[1]", "let db = g[2]"],
                ["loss", "dx", "dw", "db"])
    lines = ["w = tensor.parameter(w)", "b = tensor.parameter(b)",
             "let i = 0", "while i < 5 {"] + FORWARD
    lines += ["let g = tensor.grad(loss, [w, b])"]
    for index, param in enumerate("wb"):
        lines += [f"let step{param} = optimizer.sgd({param}, g[{index}], 0.05)",
                  f'{param} = tensor.parameter(tensor.cast(step{param}, "f32"))']
    lines += ["i = i + 1", "}", "let final_z = " + CONV,
              "let residual = tensor.subtract(tensor.relu(final_z), target)",
              "let final_loss = tensor.mean(tensor.multiply(residual, residual))"]
    return lines, ["w", "b", "final_loss"]


def run(args, name, root):
    path = root / "work.rsn"
    c, h, width = (16, 128, 128) if name == "tiles" else (4, 47, 49)
    n = 16 if name == "tiles" else 8
    shapes = dict(x=[1, c, h, width], w=[n, c, 3, 3], b=[n])
    if name != "tiles":
        shapes["target"] = [1, n, h, width]
    init, loads = [], []
    for i, (k, shape) in enumerate(shapes.items()):
        std = 0.1 if k in ("w", "b") else 1.0
        init += [f'let {k} = tensor.random_normal({shape}, 0.0, {std}, 42, {i}, "f32")',
                 f'tensor.save({k}, "{k}.rstensor", true)']
        loads.append(f'let {k} = tensor.load("{k}.rstensor")')
    path.write_text(program(init))
    execute(path, args.host, "cpu")
    body, outputs = case(name)
    saves = [f'tensor.save({k}, "out-{k}.rstensor", true)' for k in outputs]
    path.write_text(program(loads + body + saves))

    def read():
        return {k: tensor(root / f"out-{k}.rstensor") for k in outputs}

    # Each tile iteration has identical immutable inputs.
    if name == "tiles":
        path.write_text(program(loads + body[:1] + saves))
    execute(path, args.host, "cpu")
    values = {"cpu": read()}
    path.write_text(program(loads + body + saves))
    hosts = [("phase5", args.baseline), ("phase6", args.host)]
    times = {label: [] for label, _ in hosts}
    metrics = {}
    for i in range(args.repeats + 1):
        for label, host in (hosts if i % 2 == 0 else reversed(hosts)):
            ms, metrics[label] = execute(path, host, "gpu")
            if i:
                times[label].append(ms)
            current = read()
            if label in values and values[label] != current:
                raise ValueError("non-repeatable result")
            values[label] = current
    gpu = metrics["phase6"]
    assert gpu["tiled_convolutions"] == dict(tiles=32, backward=1, train=6)[name], gpu
    assert gpu["backward_passes"] == dict(tiles=0, backward=1, train=5)[name], gpu
    assert gpu["optimizer_steps"] == (10 if name == "train" else 0), gpu
    assert gpu["readbacks"] == len(outputs), gpu
    errors = {label: {k: compare(values[label][k], values["phase6"][k]) for k in outputs}
              for label in ("cpu", "phase5")}
    losses = {label: data[outputs[-1 if name == "train" else 0]][1][0]
              for label, data in values.items()} if name != "tiles" else {}
    print(json.dumps(dict(case=name, shapes=shapes, ms=times, metrics=metrics, losses=losses,
                          medians={k: statistics.median(v) for k, v in times.items()},
                          errors=errors)), flush=True)
    for results in errors.values():
        assert all(e["max_abs"] <= 1e-5 for e in results.values()), results


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--repeats", type=int, default=7)
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("repeats must be positive")
    for name in ("backward", "train", "tiles"):
        with tempfile.TemporaryDirectory() as directory:
            run(args, name, Path(directory))
