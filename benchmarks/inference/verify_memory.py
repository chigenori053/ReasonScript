"""Compare native ReasonScript HRR with LanguageModel's NumPy implementation."""

from pathlib import Path

import numpy as np
from mhsm.holographic import VectorConfig, bind, unbind, similarity

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import run_ir
from frontend.language_surface import parse


def main():
    program = lower_program(
        parse((Path(__file__).parent / "src" / "hrr.rsn").read_text())
    )
    recall = lower_program(
        parse((Path(__file__).parent / "src" / "recall.rsn").read_text())
    )
    rng = np.random.default_rng(42)
    for n in (64, 256, 1024, 4096):
        config = VectorConfig(dimension=n)
        left, right = rng.standard_normal((2, n)) / np.sqrt(n)
        original = left.copy()
        for operation in (bind, unbind):
            expected = operation(left, right, config)
            result = run_ir(
                program,
                entry="Combine",
                limits={"max_loop_iterations": 200_000},
                inputs=dict(
                    left=left.tolist(), right=right.tolist(), unbind=operation is unbind
                ),
            )
            if not result.ok:
                raise RuntimeError((result.error_code, result.error_message))
            (actual,) = result.calculation_results.values()
            np.testing.assert_allclose(actual, expected, atol=1e-12, rtol=1e-12)
            print(
                n,
                operation.__name__,
                "max_error",
                abs(actual - expected).max(),
                flush=True,
            )
            left = np.asarray(actual)

        rows = rng.standard_normal((8, n)) / np.sqrt(n)
        rows[3] = original
        scores = np.array([similarity(left, row) for row in rows])
        result = run_ir(
            recall,
            entry="Nearest",
            limits={"max_loop_iterations": 200_000},
            inputs={"probe": left.tolist(), "rows": rows.tolist()},
        )
        if not result.ok:
            raise RuntimeError((result.error_code, result.error_message))
        (candidate,) = result.calculation_results.values()
        fields = candidate["fields"]
        if fields["index"] != scores.argmax():
            raise AssertionError(fields)
        np.testing.assert_allclose(
            fields["score"], scores.max(), atol=1e-12, rtol=1e-12
        )
        print(n, "nearest", fields, flush=True)


if __name__ == "__main__":
    main()
