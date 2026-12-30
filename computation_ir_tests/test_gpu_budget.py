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


def test_gpu_output_boundary_is_repeatable(device):
    import json
    import subprocess

    request = dict(schema="reasonscript-runtime-request/1.0", operation="execute",
                   request_id="sizing", program=TWO_CALLS,
                   context=dict(resource_root=".", capabilities={}, limits={},
                                trace={"enabled": False}, numeric_mode="native-fast"))

    def execute(cap):
        request["context"]["limits"] = dict(max_output_bytes=cap, max_gpu_dispatches=2)
        response = subprocess.run([device], input=json.dumps(request).encode(),
                                  capture_output=True, timeout=30)
        return response.stdout.rstrip(b"\n")

    reference = execute(100000)
    result = json.loads(reference)
    assert result["ok"], result["diagnostics"]
    metrics = result["metadata"]["runtime_metrics"]["gpu"]
    assert not any(k.endswith(("_us", "_ns", "_ms")) for k in metrics)
    for _ in range(12):
        assert execute(len(reference)) == reference
    assert json.loads(execute(len(reference) - 1))["diagnostics"][0]["code"] == "RT-BUDGET-002"


def test_resume_requires_same_device_policy_and_precision(device, tmp_path, monkeypatch):
    monkeypatch.setenv("REASONSCRIPT_GPU_MIXED", "0")
    options = dict(cwd=tmp_path, binary=device, limits={"max_gpu_dispatches": 1})
    saved = run_ir(TWO_CALLS, checkpoint=dict(output="profile", after_steps=3), **options)
    assert saved.ok, saved.error_message
    for mode, mixed, expected in [("0", "0", "RT-CHECKPOINT-001"),
                                  ("auto", "0", "RT-CHECKPOINT-001"),
                                  ("1", "1", "RT-CHECKPOINT-001"),
                                  ("1", "0", "RT-BUDGET-007")]:
        monkeypatch.setenv("REASONSCRIPT_GPU", mode)
        monkeypatch.setenv("REASONSCRIPT_GPU_MIXED", mixed)
        result = run_ir(TWO_CALLS, checkpoint=dict(resume="profile"), **options)
        assert result.error_code == expected, result.error_message
