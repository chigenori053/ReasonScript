"""Set REASONSCRIPT_GPU_TEST_HOST to a GPU-enabled binary for device tests."""
import os
from pathlib import Path

import pytest

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import find_binary, run_ir
from frontend.language_surface import parse
from toolchain.resident import Worker


TWO_CALLS = lower_program(parse("""module Budget {
 fn Work() -> float {
  let a = tensor.cast(tensor.create([1.0]), "f32")
  return tensor.scalar(tensor.add(a,a))
 }
 calculation A {
  let x = Work()
  result = x + Work()
 }
}"""))


@pytest.mark.skipif(find_binary() is None, reason="native runtime required")
def test_cpu_does_not_consume_gpu_limits(monkeypatch):
    monkeypatch.setenv("REASONSCRIPT_GPU", "0")
    result = run_ir(TWO_CALLS, limits=dict(max_gpu_dispatches=1, max_gpu_resident_bytes=1))
    assert result.calculation_results == {"A": 4.0}
    assert "gpu" not in result.metadata["runtime_metrics"]


@pytest.fixture
def device(monkeypatch):
    binary = os.environ.get("REASONSCRIPT_GPU_TEST_HOST")
    if not binary:
        pytest.skip("requires GPU-enabled host and adapter")
    monkeypatch.setenv("REASONSCRIPT_GPU", "1")
    monkeypatch.setenv("REASONSCRIPT_NUMERIC_MODE", "native-fast")
    return Path(binary).resolve()


def test_worker_isolation_and_release(device, tmp_path):
    worker = Worker()
    try:
        def run(memory, dispatches):
            return run_ir(TWO_CALLS, binary=device, worker=worker, cwd=tmp_path,
                          limits=dict(max_gpu_resident_bytes=memory, max_gpu_dispatches=dispatches))

        assert run(7, 2).error_code == "RT-BUDGET-006"
        assert run(8, 1).error_code == "RT-BUDGET-007"
        for _ in range(2):
            result = run(8, 2)
            assert result.calculation_results == {"A": 4.0}, result.error_message
            gpu = result.metadata["runtime_metrics"]["gpu"]
            assert gpu["peak_resident_bytes"] == 8 and gpu["dispatches"] == 2
    finally:
        worker.close()


def test_gpu_resume(device, tmp_path):
    for limit in (1, 2):
        config = dict(binary=device, cwd=tmp_path, limits=dict(max_gpu_dispatches=limit))
        name = f"step-{limit}"
        paused = run_ir(TWO_CALLS, checkpoint=dict(output=name, after_steps=4), **config)
        assert paused.metadata["checkpoint"]["frames"] == 2
        result = run_ir(TWO_CALLS, checkpoint=dict(resume=name), **config)
        if limit == 1:
            assert result.error_code == "RT-BUDGET-007"
        else:
            assert result.calculation_results == {"A": 4.0}
            assert result.metadata["runtime_metrics"]["gpu"]["dispatches"] == 2


def test_auto_small_cpu_job_and_selected_gpu(device, monkeypatch):
    monkeypatch.setenv("REASONSCRIPT_GPU", "auto")
    limits = dict(max_gpu_resident_bytes=1)
    small = run_ir(TWO_CALLS, binary=device, limits=limits)
    assert small.ok and small.metadata["runtime_metrics"]["gpu"]["dispatches"] == 0
    large = lower_program(parse("""module Budget {
 calculation A {
  let a = tensor.cast(tensor.zeros([65536]), "f32")
  result = tensor.add(a,a)
 }
}"""))
    assert run_ir(large, binary=device, limits=limits).error_code == "RT-BUDGET-006"
