"""Regularized CIFAR-10. Reserve the final 5000 training rows for model selection."""
import argparse
import json
from pathlib import Path
import tempfile

import numpy as np

from gpu_batch import tensor
from gpu_images import BATCH, SHARD, prepare, program, reference, request
from gpu_stream import worker

SHARDS = 18


def inference(split, start):
    return program(3, start, True, regularized=True, split=split)


def evaluate(folder, host, split):
    scores, labels, losses = [], [], []
    for start in (range(45000, 50000, SHARD) if split == "train" else range(0, 10000, SHARD)):
        [(_, _, ce)] = request(folder, host, inference(split, start), False, filename="score.rsn")
        losses.append(ce)
        labels.extend(np.asarray(tensor(folder/f"{split}{start}y.rstensor")[1]).reshape(-1, 10).argmax(1))
        scores.extend(np.asarray(tensor(folder/f"scores{i}.rstensor")[1]).reshape(-1, 10)
                      for i in range(0, SHARD, 500))
    scores = np.vstack(scores)
    if split == "test":
        verify(folder, scores)
    return float(np.mean(scores.argmax(1) == labels)), float(np.mean(losses))


def verify(folder, scores):
    # Last triple contains [2,16] EMA and two zero moments. Evaluate the
    # original, unfused network using independent FP64 arithmetic.
    state = tensor(folder/"model.rstensor")[1]
    size = 3 + 3*(1+32)
    assert list(state[-size:-size+4]) == [2, 2, 16, 32]
    stats = np.array(state[-size+4:-size+36]).reshape(2, 16)
    weights = state[:-size]
    logits = []
    for start in range(0, 10000, SHARD):
        images = np.array(tensor(folder/f"test{start}.rstensor")[1]).reshape(-1, 3, 32, 32)
        for chunk in np.split(images, SHARD//BATCH):
            logits.append(reference((chunk-0.48)/0.25, weights, stats))
    cpu = np.vstack(logits)
    error = float(np.max(np.abs(cpu-scores)))
    assert error < 1e-3
    print(json.dumps(dict(cpu_max_abs=error, agreement=float(np.mean(cpu.argmax(1) == scores.argmax(1))))))


def train(folder, host, epochs, destination):
    best = (-1, -np.inf)
    packet = folder / "model.rstensor"
    steps = SHARDS * epochs
    stream = request(folder, host, worker(epochs, regularized=True), True, steps, "training.rsn", storage_half=True)
    for i, (ms, gpu, _) in enumerate(stream):
        print(json.dumps(dict(shard=i, ms=ms, gpu=gpu)), flush=True)
        if i < steps:
            assert gpu["compiled_steps"] == SHARD // BATCH
        if i and i % SHARDS == 0:
            acc, ce = evaluate(folder, host, "train")
            if (acc, -ce) > best:
                best = acc, -ce
                with tempfile.NamedTemporaryFile(dir=destination.parent, delete=False) as tmp:
                    tmp.write(packet.read_bytes())
                Path(tmp.name).replace(destination)
            print(json.dumps(dict(epoch=i//SHARDS, validation=acc, loss=ce, best=best[0])), flush=True)
    packet.write_bytes(destination.read_bytes())
    acc, ce = evaluate(folder, host, "test")
    print(json.dumps(dict(test=acc, loss=ce)), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("archive", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--epochs", type=int, default=30)
    args = parser.parse_args()
    if args.epochs < 4 or args.destination.exists():
        parser.error("use at least four epochs and a new output path")
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        prepare(folder, "cifar", args.archive)
        train(folder, args.host, args.epochs, args.destination)
