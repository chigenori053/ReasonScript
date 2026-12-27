"""Compare a saved Phase 18 GPU host with the current host on Keras MNIST.
Timed resident requests include tensor loads, training and checkpoint I/O.
Evaluation uses the FP32 master weights and runs outside the timed region.
"""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

import numpy as np

from gpu_batch import ROOT, tensor, compare
from gpu_epochs import save


def prepare(folder, archive):
    with np.load(archive, allow_pickle=False) as z:
        for split, x, y, n in [("train", "images", "labels", 60000), ("test", "test", "expected", 10000)]:
            images, labels = z["x_" + split], z["y_" + split]
            assert images.shape == (n, 28, 28) and labels.shape == (n,)
            images = images[:, 2:-2, 2:-2].reshape(n, 1, 12, 2, 12, 2).mean((3, 5)) / 255
            save(folder / (x + ".rstensor"), images)
            save(folder / (y + ".rstensor"), np.eye(10)[labels].reshape(n, 10, 1, 1))
    return images.astype(np.float32).astype(float), labels


def evaluate(folder, env):
    source = folder / "eval.rsn"
    source.write_bytes(Path(__file__).with_name("gpu_mnist_eval.rsn").read_bytes())
    response = subprocess.check_output(
        [ROOT / "reason", "run", source, "--device", "gpu", "--allow-read", "--allow-write",
         "--runtime-only", "--json"], env=env)
    scores = np.vstack([np.asarray(tensor(folder / f"scores{i}.rstensor")[1]).reshape(1000, 10)
                        for i in range(0, 10000, 1000)])
    return scores, json.loads(response)["runtime_result"]["result"]


def cpu_scores(images, state):
    # Widen master weights to FP64 for a separate CPU forward pass.
    pos = 6
    x = images
    for i in range(5):
        if i < 3:
            x = np.pad(x, ((0, 0), (0, 0), (1, 1), (1, 1)))
        assert state[pos] == 4
        shape = tuple(map(int, state[pos + 1:pos + 5]))
        n = int(np.prod(shape))
        w = np.asarray(state[pos + 6:pos + 6 + n]).reshape(shape)
        pos += 5 + 3 * (1 + n)
        patches = np.lib.stride_tricks.sliding_window_view(x, shape[2:], axis=(2, 3))
        x = np.einsum("nchwij,ocij->nohw", patches, w, optimize=True)
        if i < 4:
            x = np.maximum(x, 0)
        if i < 2:
            size = x.shape[2] // 2
            x = x.reshape(len(x), shape[0], size, 2, size, 2).mean(axis=(3, 5))
    assert pos == len(state)
    return x.reshape(-1, 10)


def measure(args, folder, dataset, epochs, mixed, rounds):
    source = folder / "train.rsn"
    model = folder / "model.rstensor"
    text = Path(__file__).with_suffix(".rsn").read_text()
    source.write_text(text.replace("step <= 750", f"step <= {epochs * 250}"))
    cli = [ROOT / "reason", "run", source, "--allow-read", "--allow-write", "--device", "gpu", "--resident"]
    modes = ["phase18", "phase19"]
    if rounds and args.copies:
        modes.append("copies")

    def config(mode):
        host = args.baseline if mode == "phase18" else args.host
        return dict(os.environ, REASONSCRIPT_RUNTIME_HOST=str(host.resolve()),
                    REASONSCRIPT_NUMERIC_MODE="native-fast", REASONSCRIPT_GPU_TIMING="0",
                    REASONSCRIPT_GPU_MIXED=str(int(mixed)), REASONSCRIPT_GPU_ACTIVATIONS_F16=str(int(mixed)),
                    REASONSCRIPT_GPU_GRAPH="1", REASONSCRIPT_GPU_COMPILE="1",
                    REASONSCRIPT_GPU_BIND_CACHE="1", REASONSCRIPT_GPU_RESIDENT_REUSE=str(int(mode != "copies")),
                    REASONSCRIPT_GPU_SCHEDULE_CACHE="1", REASONSCRIPT_GPU_CACHE_MIB="192",
                    REASONSCRIPT_GPU_FUSE_DW="0")

    with ExitStack() as stack:
        workers = {m: stack.enter_context(subprocess.Popen(
            cli, env=config(m), stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)) for m in modes}
        try:
            for j in range(rounds + 1):
                order = modes
                for mode in order if j % 2 == 0 else reversed(order):
                    p = workers[mode]
                    start = time.perf_counter()
                    print("run", file=p.stdin, flush=True)
                    response = json.loads(p.stdout.readline())
                    ms = (time.perf_counter() - start) * 1000
                    assert response["ok"], response
                    r = response["runtime_result"]
                    g = r["runtime_metrics"]["gpu"]
                    state = tensor(model)
                    if j == 0 and mode == "phase18":
                        baseline = state
                    error = compare(baseline, state)
                    assert error["bit_equal"], (mode, error)
                    if mode != "phase18":
                        assert g["compiled_steps"] == g["cross_entropy_backward_fusions"] == epochs * 250
                        if epochs == 3 and mode == "phase19":
                            assert g["schedule_rebases"] >= 2 and g["dataset_reuse_bytes"] and g["state_reuse_bytes"]
                    metrics = {}
                    if not j:
                        images, labels = dataset
                        env = dict(config(mode), REASONSCRIPT_GPU_MIXED="0", REASONSCRIPT_GPU_ACTIVATIONS_F16="0")
                        scores, ce = evaluate(folder, env)
                        if mode == "phase18":
                            ref = scores
                        assert np.array_equal(ref, scores)
                        cpu = np.vstack([cpu_scores(chunk, state[1]) for chunk in np.split(images, 20)])
                        cpu_ce = np.mean(np.logaddexp.reduce(cpu, axis=1) - cpu[np.arange(len(cpu)), labels])
                        assert abs(ce - cpu_ce) < 1e-5 and np.allclose(scores, cpu, atol=5e-5)
                        metrics.update(correct=int(np.sum(scores.argmax(1) == labels)), size=len(labels),
                                       ce=ce, cpu_ce=float(cpu_ce), score_max_abs=float(np.max(np.abs(ref - scores))),
                                       cpu_max_abs=float(np.max(np.abs(cpu - scores))),
                                       cpu_class_agreement=float(np.mean(cpu.argmax(1) == scores.argmax(1))))
                    print(json.dumps(dict(mode=mode, mixed=mixed, epochs=epochs, warmup=j == 0,
                                          ms=ms, gpu=g, state_error=error, **metrics)), flush=True)
        finally:
            for p in workers.values():
                if p.poll() is None:
                    print("quit", file=p.stdin, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT/"ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--copies", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as name:
        folder = Path(name)
        dataset = prepare(folder, args.archive)
        for mixed in (False, True):
            for epochs in (1, 2, 3):
                measure(args, folder, dataset, epochs, mixed, args.rounds if epochs == 3 else 0)
