"""Resident GPU training and writer-independent evaluation on UCI Optdigits.

Pass a saved Phase 17 executable and the UCI archive (dataset 80).
Requires NumPy. Each timed request includes loading, training, checkpoint
serialization and held-out inference. CPU scoring is outside the timer.
"""
import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import zipfile

import numpy as np

from gpu_batch import ROOT, tensor, compare
from gpu_resume import program


def save(path, data):
    body = data.astype("<f4").tobytes()
    header = json.dumps(dict(byte_size=len(body), dtype="f32", shape=data.shape,
                             payload_sha256=hashlib.sha256(body).hexdigest(),
                             profile="reasonscript-tensor-file/1.0")).encode()
    path.write_bytes(b"RSNTNSR1" + len(header).to_bytes(4, "little") + header + body)


def prepare(folder, archive):
    with zipfile.ZipFile(archive) as z:
        for ext, x, y, size in [("tra", "train", "labels", 3823), ("tes", "test", "expected", 1797)]:
            data = np.loadtxt(z.open("optdigits." + ext), delimiter=",", dtype=np.int32)
            assert data.shape == (size, 65)
            images = data[:, :64].reshape(-1, 1, 8, 8) / 16
            labels = data[:, 64]
            save(folder / (x + ".rstensor"), images)
            save(folder / (y + ".rstensor"), np.eye(10)[labels].reshape(-1, 10, 1, 1))
    return images, labels


def cpu_scores(images, state):
    # Widen master weights to FP64 for a separate CPU forward pass.
    pos = 6
    x = np.pad(images, ((0, 0), (0, 0), (1, 1), (1, 1)))
    for i in range(4):
        assert state[pos] == 4
        shape = tuple(map(int, state[pos + 1:pos + 5]))
        n = int(np.prod(shape))
        w = np.asarray(state[pos + 6:pos + 6 + n]).reshape(shape)
        pos += 5 + 3 * (1 + n)
        patches = np.lib.stride_tricks.sliding_window_view(x, shape[2:], axis=(2, 3))
        x = np.einsum("nchwij,ocij->nohw", patches, w, optimize=True)
        if i < 3:
            x = np.maximum(x, 0)
        if i == 1:
            x = x.reshape(len(x), 16, 3, 2, 3, 2).mean(axis=(3, 5))
    assert pos == len(state)
    return x.reshape(-1, 10)


def measure(args, folder, dataset, epochs, mixed, rounds):
    source = folder / "train.rsn"
    model = folder / ("model.rstensor" if epochs else "cnn.rstensor")
    text = Path(__file__).with_suffix(".rsn").read_text() if epochs else program(40)
    source.write_text(text.replace("step <= 180", f"step <= {epochs * 60}"))
    cli = [ROOT / "reason", "run", source, "--allow-read", "--allow-write", "--device", "gpu", "--resident"]
    modes = ["phase17", "phase18"]
    if rounds:
        modes.extend(["unbound", "fused"])

    def config(mode):
        host = args.baseline if mode == "phase17" else args.host
        return dict(os.environ, REASONSCRIPT_RUNTIME_HOST=str(host.resolve()),
                    REASONSCRIPT_NUMERIC_MODE="native-fast", REASONSCRIPT_GPU_TIMING="0",
                    REASONSCRIPT_GPU_MIXED=str(int(mixed)), REASONSCRIPT_GPU_ACTIVATIONS_F16=str(int(mixed)),
                    REASONSCRIPT_GPU_GRAPH="1", REASONSCRIPT_GPU_COMPILE="1",
                    REASONSCRIPT_GPU_BIND_CACHE=str(int(mode != "unbound")),
                    REASONSCRIPT_GPU_SCHEDULE_CACHE="1", REASONSCRIPT_GPU_CACHE_MIB="64",
                    REASONSCRIPT_GPU_FUSE_DW=str(int(mode == "fused")))

    with ExitStack() as stack:
        workers = {m: stack.enter_context(subprocess.Popen(
            cli, env=config(m), stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)) for m in modes}
        try:
            for j in range(rounds + 1):
                order = modes[j % len(modes):] + modes[:j % len(modes)]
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
                    if j == 0 and mode == "phase17":
                        baseline = state
                    error = compare(baseline, state)
                    assert error["bit_equal"], (mode, error)
                    if mode != "phase17":
                        assert g["compiled_steps"] == (epochs * 60 or 40)
                        assert g["compiled_runs"] == (epochs * 2 or 1)
                        assert g["cache_total_bytes"] <= g["cache_budget_bytes"]
                        if j and mode != "unbound":
                            assert g["bind_groups_reused"] > 0 and not g["bind_groups_created"]
                        if mode == "unbound":
                            assert not g["bind_groups_reused"]
                    metrics = {}
                    if epochs:
                        images, labels = dataset
                        scores = np.asarray(tensor(folder / "scores.rstensor")[1]).reshape(-1, 10)
                        if j == 0 and mode == "phase17":
                            ref = scores
                            cpu = cpu_scores(images, state[1])
                        assert np.array_equal(ref, scores)
                        metrics.update(correct=int(np.sum(scores.argmax(1) == labels)), size=len(labels),
                                       cpu_max_abs=float(np.max(np.abs(cpu - scores))),
                                       cpu_class_agreement=float(np.mean(cpu.argmax(1) == scores.argmax(1))))
                    print(json.dumps(dict(mode=mode, mixed=mixed, epochs=epochs, warmup=j == 0,
                                          ms=ms, mse=r["result"], gpu=g, state_error=error, **metrics)), flush=True)
        finally:
            for p in workers.values():
                if p.poll() is None:
                    print("quit", file=p.stdin, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT/"ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--rounds", type=int, default=8)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as name:
        folder = Path(name)
        dataset = prepare(folder, args.archive)
        measure(args, folder, dataset, 0, False, args.rounds * 2)
        for mixed in (False, True):
            for epochs in (1, 2, 3):
                measure(args, folder, dataset, epochs, mixed, args.rounds if epochs == 3 else 0)
