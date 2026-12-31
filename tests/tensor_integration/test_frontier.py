"""Small native regressions, independent of external repositories and NumPy."""

from pathlib import Path

import pytest

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import run_ir
from frontend.language_surface import parse
from frontend.tensor import TensorRuntime

NETWORK = Path(__file__).resolve().parents[2] / "benchmarks" / "inference" / "src"


def program(name):
    return lower_program(parse((NETWORK / name).read_text(encoding="utf-8")))


@pytest.mark.parametrize("mode", ["compat-reference", "native-fast"])
def test_forward(tmp_path, monkeypatch, mode):
    monkeypatch.setenv("REASONSCRIPT_NUMERIC_MODE", mode)
    io = TensorRuntime(
        resource_root=tmp_path, filesystem_read=True, filesystem_write=True
    )
    for name, matrix in {
        "features": [[1, 0], [0, 1], [1, 1]],
        "first": [[2, -4], [-1, 3]],
        "recurrent": [[1, -2], [1, 1]],
        "output": [[1], [2]],
    }.items():
        io.call("tensor.save", io.create(matrix, "f32"), name + ".rstensor")
    result = run_ir(program("forward.rsn"), cwd=tmp_path)
    assert result.ok, result.error_message
    assert list(result.calculation_results.values()) == [1]
    assert io.to_array(io.load("scores.rstensor")) == [[2], [9], [1]]


@pytest.mark.parametrize(
    ("rows", "mode", "reason"),
    [
        ([], 2, "initial"),
        ([(0, 10)], 1, "probe"),
        ([(0, 10), (1, 10)] + [(2, 10)] * 7, 0, "refresh"),
        ([(0, 97), (1, 100), (2, 100)], 2, "keep"),
        ([(0, 96), (1, 96), (2, 100)], 0, "switch"),
        ([(3, 1)], -1, "invalid"),
        ([(0, 10)] * 17, -1, "invalid"),
    ],
)
def test_choose(rows, mode, reason):
    history = [dict(mode=m, ms=float(ms), gap=0.0, quota=-1) for m, ms in rows]
    result = run_ir(
        program("schedule.rsn"), entry="Choose", inputs=dict(history=history, initial=2)
    )
    assert result.ok, result.error_message
    (decision,) = result.calculation_results.values()
    assert decision["fields"] == dict(mode=mode, reason=reason)


@pytest.mark.parametrize(
    ("left", "right", "unbind", "expected"),
    [
        ([1, 2, 3, 4], [0, 1, 0, 0], False, [4, 1, 2, 3]),
        ([4, 1, 2, 3], [0, 1, 0, 0], True, [1, 2, 3, 4]),
        ([1, 2, 3], [0, 1, 0], False, []),
        ([1, 2], [0], True, []),
        ([], [], False, []),
    ],
)
def test_holographic_memory(left, right, unbind, expected):
    source = NETWORK / "hrr.rsn"
    ir = lower_program(parse(source.read_text(encoding="utf-8")))
    result = run_ir(
        ir,
        entry="Combine",
        inputs=dict(
            left=list(map(float, left)), right=list(map(float, right)), unbind=unbind
        ),
    )
    assert result.ok, result.error_message
    (values,) = result.calculation_results.values()
    assert values == pytest.approx(expected, abs=1e-12)


@pytest.mark.parametrize(
    ("rows", "index"),
    [
        ([[0.0, 1.0], [1.0, 0.0], [1.0, 0.0]], 1),
        ([[-1.0, 0.0], [-1.0, 1.0]], 1),
        ([], -1),
        ([[0.0, 0.0]], -1),
        ([[1.0]], -1),
    ],
)
def test_nearest(rows, index):
    result = run_ir(
        program("recall.rsn"),
        entry="Nearest",
        inputs={"probe": [1.0, 0.0], "rows": rows},
    )
    assert result.ok, result.error_message
    (candidate,) = result.calculation_results.values()
    assert candidate["fields"]["index"] == index
