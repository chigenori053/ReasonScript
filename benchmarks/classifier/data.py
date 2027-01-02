"""Frozen synthetic benchmarks. Generation is separate from fitting and evaluation."""
import math
import random
from pathlib import Path

SEEDS = (11, 29, 47)
# Classification thresholds apply independently to every seed (80/10/10).
# Train-label permutation only: require >= 20 percentage points loss of accuracy.
CASES = {
    "xor": dict(rows=1600, classes=2, epochs=32, batch_size=32, minimum=0.98),
    "rings": dict(rows=10000, classes=3, epochs=16, batch_size=64, minimum=0.90),
}


def rows(name, count):
    rng = random.Random(32001 if name == "xor" else 32002)
    for i in range(count):
        if name == "xor":
            x = rng.choice((-1, 1)) * rng.uniform(0.25, 1)
            y = rng.choice((-1, 1)) * rng.uniform(0.25, 1)
            yield x, y, int(x * y < 0)
        else:
            label = i % 3
            angle = rng.uniform(0, 2 * math.pi)
            radius = (0.35, 1.35, 2.7)[label] + rng.uniform(-0.12, 0.12)
            yield radius * math.cos(angle), radius * math.sin(angle), label


def config(name, seed=11):
    case = CASES[name]
    return dict(dataset=f"{name}.csv", seed=seed, learning_rate=0.12,
                split=[80, 10, 10], **{k: case[k] for k in ("classes", "epochs", "batch_size")})


def generate(folder: Path, name, count=None):
    with (folder / f"{name}.csv").open("w", encoding="utf-8", newline="") as out:
        for x, y, label in rows(name, count or CASES[name]["rows"]):
            out.write(f"{x:.9f},{y:.9f},{label}\n")
