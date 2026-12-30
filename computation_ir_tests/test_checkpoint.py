"""Cross-process execution checkpoints on the production host."""
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import subprocess
import time

import pytest
from jsonschema import Draft202012Validator

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import find_binary, run_ir
from frontend.language_surface import parse
from toolchain.resident import Worker

ROOT = Path(__file__).resolve().parents[1]
pytestmark = pytest.mark.skipif(find_binary() is None, reason="native runtime required")
SOURCE = """module Resume {
 struct Candidate { value: int }
 fn Increment(x: int) -> int {
   reasoning.event("HYPOTHESIS_VERIFIED", x, "確認")
   return x + 1
 }
 calculation First {
   print(11)
   result = 11
 }
 calculation Answer {
   let a = [First, 2]
   let b = a
   let rows = [Candidate { value: 5 }, Candidate { value: 7 }]
   let i = 0
   while i < 3 {
     b[0] = Increment(b[0])
     let kept = relation.filter(rows, candidate.value == 7)
     i = i + kept.length
   }
   print(i)
   result = a[0]
 }
}"""
PROGRAM = lower_program(parse(SOURCE))
OPTIONS = dict(reason_units="rus_with_state", executable_reason_units="full",
               causal_observation_source="native", causal_evaluation="full", trace_enabled=True,
               limits={"max_output_bytes": 10000000, "max_vm_instructions": 500,
                       "max_managed_bytes": 2000000})
SAVE = {"output": "saved", "after_steps": 12}
LOAD = {"resume": "saved"}


@pytest.mark.parametrize("trace", [
    {"mode": "full"}, {"mode": "sampled", "format": "compact"},
    {"output": "events"}, {"scope": "all", "output": "events", "graph": "disk"},
])
def test_multiple_slices_preserve_projection_aliases_and_metrics(tmp_path, trace):
    def execute(root, checkpoint=None):
        return run_ir(PROGRAM, cwd=root, checkpoint=checkpoint, trace_config=trace, **OPTIONS)

    whole = tmp_path / "whole"
    whole.mkdir()
    reference = execute(whole)
    assert reference.ok and reference.calculation_results == {"First": 11, "Answer": 14}
    config = {}
    steps = 0
    for i in range(100):
        config.update(output=str(i), after_steps=1)
        response = execute(tmp_path, config)
        assert response.ok, response.error_message
        if "checkpoint" not in response.metadata:
            break
        descriptor = response.metadata["checkpoint"]
        assert descriptor["bytes"] == (tmp_path / str(i)).stat().st_size
        assert descriptor["steps"] > steps
        steps = descriptor["steps"]
        assert response.calculation_results is None and not response.console_output
        assert not (tmp_path / "events").exists()
        assert not (tmp_path / "events.partial").exists()
        config = {"resume": str(i)}
    assert 10 < i < 99
    assert response.calculation_results == reference.calculation_results
    assert response.console_output == reference.console_output
    assert response.metadata == reference.metadata
    if "output" in trace:
        assert (tmp_path / "events").read_bytes() == (whole / "events").read_bytes()


@pytest.mark.parametrize("limit,code", [
    ({"max_vm_instructions": 15}, "RT-BUDGET-001"),
    ({"max_loop_iterations": 2}, "RT-LOOP-001"),
])
def test_cumulative_limits(tmp_path, limit, code):
    saved = run_ir(PROGRAM, cwd=tmp_path, limits=limit, checkpoint=SAVE)
    assert saved.ok and saved.metadata["checkpoint"]
    for i in range(20):
        result = run_ir(PROGRAM, cwd=tmp_path, limits=limit, checkpoint={
            "resume": saved.metadata["checkpoint"]["path"], "output": str(i), "after_steps": 1})
        if not result.ok:
            break
        saved = result
    assert result.error_code == code


def test_incompatible_and_corrupt_files(tmp_path):
    assert run_ir(PROGRAM, cwd=tmp_path, checkpoint=SAVE).ok
    for options in ({"limits": {"max_vm_instructions": 99}}, {"trace_enabled": True},
                    {"filesystem_read": False}):
        assert not run_ir(PROGRAM, cwd=tmp_path, checkpoint=LOAD, **options).ok
    other = lower_program(parse(SOURCE.replace("i < 3", "i < 4")))
    assert not run_ir(other, cwd=tmp_path, checkpoint=LOAD).ok
    path = tmp_path / "saved"
    original = path.read_bytes()
    assert not run_ir(PROGRAM, cwd=tmp_path, checkpoint=SAVE).ok
    assert path.read_bytes() == original
    for bad in (original[:-1], original[:100] + b"bad" + original[103:], b""):
        path.write_bytes(bad)
        assert run_ir(PROGRAM, cwd=tmp_path, checkpoint=LOAD).error_code == "RT-CHECKPOINT-001"
    assert list(tmp_path.iterdir()) == [path]


def test_no_publication_on_error_or_early_completion(tmp_path):
    for config, options in [
        (SAVE, {"filesystem_write": False}), (SAVE, {"limits": {"max_output_bytes": 1}}),
        (SAVE, {"limits": {"max_vm_instructions": 1}}),
        ({"output": "../escape"}, {}), ({"output": "/absolute"}, {}),
        ({"output": "events", "after_steps": 1}, {"trace_enabled": True, "trace_config": {"output": "events"}}),
        (["bad", None, 1], {}), ({"after_steps": 1}, {}), ({"output": "bad", "after_steps": 0}, {}),
    ]:
        assert not run_ir(PROGRAM, cwd=tmp_path, checkpoint=config, **options).ok
        assert not list(tmp_path.iterdir())
    assert run_ir(PROGRAM, cwd=tmp_path, checkpoint={**SAVE, "after_steps": 500}).calculation_results
    assert not list(tmp_path.iterdir())


def test_cli_resumes_without_repeating_io(tmp_path):
    path = tmp_path / "pause.rsn"
    path.write_text(SOURCE.replace("print(11)", 'let wrote = artifact.write_text("marker", "once")'))
    cmd = [str(ROOT / "reason"), "run", str(path), "--json"]
    first = json.loads(subprocess.check_output(cmd + [
        "--allow-write", "--checkpoint-output", "saved", "--pause-after-steps", "12"]))
    assert first["status"] == "paused" and not first["goal_reached"]
    marker = tmp_path / "marker"
    assert marker.read_text() == "once"
    marker.write_text("changed")
    second = json.loads(subprocess.check_output(cmd + ["--allow-read", "--resume", "saved"]))
    assert second["runtime_result"]["result"] == 14 and marker.read_text() == "changed"


def test_entry_and_schema(tmp_path):
    program = lower_program(parse("""module Entry {
 pub fn Start(n: int) -> int {
  let i = 0
  while i < n {
   i = i + 1
  }
  return i
 }
}"""))
    class Verify:
        def exchange(self, binary, request, cwd, timeout):
            response = json.loads(subprocess.check_output([binary], input=json.dumps(request), text=True))
            for kind, data in (("request", request), ("result", response)):
                schema = (ROOT / f"schemas/runtime_{kind}.schema.json").read_text()
                Draft202012Validator(json.loads(schema)).validate(data)
            return response

    opts = dict(cwd=tmp_path, entry="Start", inputs={"n": 20})
    first = run_ir(program, checkpoint=SAVE, worker=Verify(), **opts)
    assert first.ok and "checkpoint" in first.metadata
    assert run_ir(program, checkpoint=LOAD, **opts).calculation_results == {"fn.Entry::Start": 20}
    opts["inputs"]["n"] = 21
    assert not run_ir(program, checkpoint=LOAD, **opts).ok


def test_worker_pause_and_cancel(tmp_path):
    program = lower_program(parse("""module Long {
 calculation A {
  let start = artifact.write_text("started", "yes")
  let i = 0
  while i < 800000 {
   i = i + 1
  }
  result = i
 }
}"""))
    worker = Worker()
    try:
        with ThreadPoolExecutor() as pool:
            future = pool.submit(run_ir, program, cwd=tmp_path, worker=worker, checkpoint={"output": "saved"})
            end = time.monotonic() + 5
            while not (tmp_path / "started").exists():
                assert time.monotonic() < end
                time.sleep(0.003)
            assert worker.pause()
            assert future.result().metadata["checkpoint"]["steps"] > 0
            future = pool.submit(run_ir, program, cwd=tmp_path, worker=worker,
                                 checkpoint={**LOAD, "output": "next"})
            while not worker.cancel():
                assert time.monotonic() < end
                time.sleep(0.003)
            assert future.result().error_code == "RT-CANCEL-001"
            assert not (tmp_path / "next").exists()
            assert run_ir(PROGRAM, worker=worker, cwd=tmp_path).ok
    finally:
        worker.close()


def test_tensor_rejected_at_suspension(tmp_path):
    ir = lower_program(parse("""module TensorCheckpoint {
 calculation A {
  let a = tensor.ones([2], "f32")
  let b = 2
  result = b
 }
}"""))
    result = run_ir(ir, cwd=tmp_path, checkpoint={"output": "saved", "after_steps": 1})
    assert result.error_code == "RT-CHECKPOINT-001"
    assert not list(tmp_path.iterdir())


def test_time_suspended_does_not_consume_deadline(tmp_path):
    opts = dict(cwd=tmp_path, limits={"max_execution_ms": 250})
    assert run_ir(PROGRAM, checkpoint=SAVE, **opts).metadata["checkpoint"]
    time.sleep(0.3)
    assert run_ir(PROGRAM, checkpoint=LOAD, **opts).calculation_results["Answer"] == 14


def test_project_cli_with_disk_trace(tmp_path):
    (tmp_path / "reason.toml").write_text('[package]\nname="resume"\nversion="1.0.0"\n')
    (tmp_path / "src").mkdir()
    (tmp_path / "src/main.rsn").write_text(SOURCE)
    cmd = [ROOT / "reason", "run", "--entry", "Answer", "--allow-write", "--json",
           "--trace-output", "all.jsonl", "--trace-scope=all", "--trace-graph", "disk"]
    first = json.loads(subprocess.check_output(
        cmd + ["--checkpoint-output=one", "--pause-after-steps=20"], cwd=tmp_path))
    assert first["status"] == "paused" and not (tmp_path / "all.jsonl").exists()
    second = json.loads(subprocess.check_output(cmd + ["--resume=one", "--allow-read"], cwd=tmp_path))
    assert second["runtime_result"]["result"] == 14
    assert (tmp_path / "all.jsonl").stat().st_size == second["runtime_result"]["trace_file"]["bytes"]
