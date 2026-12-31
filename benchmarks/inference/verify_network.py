"""Compare Frontier.Predict against the original Test_NetWorkModel oracle."""

import argparse
import inspect
import json
import subprocess
import time
import os
from pathlib import Path
import tempfile

import numpy as np

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import run_ir
from frontend.language_surface import parse
from frontend.tensor.runtime import TensorPolicy, TensorRuntime


def write_inputs(io, features, weights):
    for name, data in zip(
        ("features", "first", "recurrent", "output"),
        (features, *weights),
        strict=True,
    ):
        io.call("tensor.save", io.create(data.tolist(), "f32"), name + ".rstensor")


def verify_workers(features, weights, expected):
    adapter = Path(__file__).resolve().with_name("run")
    elapsed = {1: [], 2: [], 4: []}
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        write_inputs(
            TensorRuntime(resource_root=root, filesystem_write=True), features, weights
        )
        for trial in range(10):
            order = [1, 2, 4]
            shift = trial % len(order)
            for workers in order[shift:] + order[:shift]:
                start = time.perf_counter()
                output = subprocess.check_output(
                    [adapter, "predict", str(workers), "false"], cwd=root, timeout=60
                )
                elapsed[workers].append((time.perf_counter() - start) * 1000)
                result = json.loads(output)
                np.testing.assert_allclose(
                    result["scores"], expected, atol=1e-6, rtol=1e-5
                )
                if (
                    result["best"] != expected.argmax()
                    or result["active_workers"] != workers
                ):
                    raise AssertionError(result["decision"])
                if trial < 3 and result["decision"]["mode"] != trial:
                    raise AssertionError("Did not probe all modes")
    for workers, samples in elapsed.items():
        print(
            "workers",
            workers,
            "trials",
            len(samples),
            "wall_ms_p50_p90",
            np.percentile(samples, [50, 90]),
            flush=True,
        )


def run_block(program, features, weights):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        io = TensorRuntime(
            resource_root=root,
            filesystem_read=True,
            filesystem_write=True,
            policy=TensorPolicy(inline_elements=len(features)),
        )
        write_inputs(io, features, weights)
        result = run_ir(program, cwd=root)
        if not result.ok:
            raise RuntimeError((result.error_code, result.error_message))
        scores = np.asarray(io.to_array(io.load("scores.rstensor")))
        if scores.shape != (len(features), 1) or not np.isfinite(scores).all():
            raise AssertionError("Invalid score tensor")
        (best,) = result.calculation_results.values()
        if best != int(scores.argmax()):
            raise AssertionError((best, scores.argmax()))
        return scores[:, 0]


def verify_schedule():
    import random
    from collections import Counter

    from chunk_feedback import ChunkFeedback, MODES

    rng = random.Random(42)
    program = lower_program(
        parse((Path(__file__).parent / "src" / "schedule.rsn").read_text())
    )
    counts = Counter()
    for use_gap in (True, False):
        for use_quota in (True, False):
            oracle = ChunkFeedback(use_gap=use_gap, use_quota=use_quota)
            for step in range(80):
                initial = rng.choice(MODES)
                expected = oracle.choose("frontier", initial)
                history = [
                    dict(
                        mode=MODES.index(mode),
                        ms=ms,
                        gap=gap,
                        quota=-1 if limited is None else int(limited),
                    )
                    for mode, ms, gap, limited in oracle.history.get("frontier", ())
                ]
                result = run_ir(
                    program,
                    entry="Choose",
                    inputs=dict(history=history, initial=MODES.index(initial)),
                )
                if not result.ok:
                    raise RuntimeError(result.error_message)
                (decision,) = result.calculation_results.values()
                fields = decision["fields"]
                if fields != dict(mode=MODES.index(expected[0]), reason=expected[1]):
                    raise AssertionError((step, history, expected, fields))
                counts[expected[1]] += 1
                oracle.observe(
                    "frontier",
                    expected[0],
                    rng.uniform(1, 20),
                    rng.random(),
                    rng.choice([None, True, False]),
                )
    if set(counts) != {"initial", "probe", "refresh", "keep", "switch"}:
        raise AssertionError(counts)
    print("Scheduling decisions:", dict(counts))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--full", action="store_true")
    parser.add_argument(
        "--workers", action="store_true", help="Check the Linux adapter on 2047 rows"
    )
    args = parser.parse_args()
    verify_schedule()
    import parallel_test as oracle

    program = lower_program(
        parse((Path(__file__).parent / "src" / "forward.rsn").read_text())
    )
    predict = oracle.make_network()
    params = inspect.getclosurevars(predict).nonlocals
    weights = [params[key] for key in ("a", "b", "c")]
    cases = [oracle.frontier(11)[:-1], *map(oracle.frontier, oracle.DEPTHS)]
    if not args.full:
        cases = [cases[0] if args.workers else cases[0][:129]]
    for ids in cases:
        features = ((ids[:, None] >> np.arange(16)) & 1).astype(np.float32)
        expected = np.concatenate(
            [
                predict(features[i : i + oracle.BATCH])
                for i in range(0, len(ids), oracle.BATCH)
            ]
        )
        if args.workers and len(ids) == 2047:
            verify_workers(features, weights, expected)
        actual = np.concatenate(
            [
                run_block(program, features[i : i + 4096], weights)
                for i in range(0, len(ids), 4096)
            ]
        )
        np.testing.assert_allclose(actual, expected, atol=1e-6, rtol=1e-5)
        if actual.argmax() != expected.argmax():
            raise AssertionError("Different best node")
        print(
            os.getenv("REASONSCRIPT_NUMERIC_MODE", "compat-reference"),
            len(ids),
            "best",
            ids[actual.argmax()],
            "max_error",
            abs(actual - expected).max(),
            flush=True,
        )


if __name__ == "__main__":
    main()
