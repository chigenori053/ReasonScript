"""External VM trace retention, publication, recovery and integrity."""
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import shutil
import subprocess
import time

import pytest
from jsonschema import Draft202012Validator

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import find_binary, iter_trace_file, run_ir
from frontend.language_surface import parse
from toolchain.resident import Worker

ROOT = Path(__file__).resolve().parents[1]
pytestmark = pytest.mark.skipif(find_binary() is None, reason="native host not built")
RECORD = Draft202012Validator(json.loads((ROOT / "schemas/runtime_trace_record.schema.json").read_text()))
RESULT = json.loads((ROOT / "schemas/runtime_result.schema.json").read_text())
DESCRIPTOR = Draft202012Validator(RESULT["properties"]["metadata"]["properties"]["trace_file"])
CATEGORIES = ["loop_trace", "tensor_trace", "vision_trace", "reasoning_trace", "complex_trace"]


def loop(n):
    return f'''module Journal {{
 calculation Answer {{
  let i = 0
  while i < {n} {{
   reasoning.event("HYPOTHESIS_VERIFIED", i, "検証")
   i = i + 1
  }}
  result = i
 }}
}}'''


PROGRAM = lower_program(parse(loop(350)))


def save(root, program=PROGRAM, output="events.jsonl", mode="delta", config=None, **kwargs):
    return run_ir(program, cwd=root, trace_enabled=True, trace_config={
        "output": output, "mode": mode, **(config or {})}, **kwargs)


@pytest.mark.parametrize("mode", ["delta", "full", "sampled"])
@pytest.mark.parametrize("maximum", [90000, 10000000])
def test_replay_matches_inline_with_and_without_suppression(tmp_path, mode, maximum):
    config = dict(max_bytes=maximum, checkpoint_interval=57)
    options = dict(reason_units="rus_with_state", executable_reason_units="full")
    inline = run_ir(PROGRAM, cwd=tmp_path, trace_enabled=True, trace_config=dict(mode=mode, **config), **options)
    external = save(tmp_path, mode=mode, config=config, **options)
    assert inline.ok and external.ok and inline.calculation_results == external.calculation_results
    meta = external.metadata
    info = meta["trace_file"]
    DESCRIPTOR.validate(info)
    assert meta["trace"] == [] and not any(meta[key] for key in CATEGORIES)
    for key in ("reason_unit_trace", "reason_structure_trace", "trace_diagnostics"):
        assert meta[key] == inline.metadata[key]
    assert meta["runtime_metrics"]["trace_bytes"] == inline.metadata["runtime_metrics"]["trace_bytes"]
    restored = {key: [] for key in CATEGORIES}
    for record in iter_trace_file(tmp_path / info["path"], info):
        RECORD.validate(record)
        restored[record["category"]].append(record["event"])
    for key in CATEGORIES:
        assert restored[key] == inline.metadata[key]
    assert bool(meta["trace_diagnostics"]) == (maximum == 90000)


def test_native_categories_ordinals_and_integrity(tmp_path):
    for name in ("model.json", "observation.json", "image.bin"):
        shutil.copyfile(ROOT / "tests/fixtures/vision_language" / name, tmp_path / name)
    ir = lower_program(parse('''module Mixed {
 calculation A {
  let a = tensor.ones([2], "f32")
  let b = tensor.zeros([2], "f32")
  let c = complex.scalar(1.0, 2.0)
  let d = complex.abs(c)
  let v = vision.infer("model.json", "image.bin")
  result = d
 }
}'''))
    inline = run_ir(ir, cwd=tmp_path, trace_enabled=True)
    external = save(tmp_path, ir, config={"format": "compact"})
    assert inline.ok and external.ok, (inline.error_message, external.error_message)
    path = tmp_path / "events.jsonl"
    info = external.metadata["trace_file"]
    rows = list(iter_trace_file(path, info))
    for key in ("tensor_trace", "complex_trace", "vision_trace"):
        assert inline.metadata[key]
        assert [r["event"] for r in rows if r["category"] == key] == inline.metadata[key]
    path.write_bytes(path.read_bytes().replace(b'"sequence":1', b'"sequence":1 ', 1))
    with pytest.raises(ValueError, match="integrity"):
        list(iter_trace_file(path, info))


def test_streaming_does_not_retain_emitted_events(tmp_path):
    limits = {"max_managed_bytes": 32000, "max_output_bytes": 30000}
    streamed = save(tmp_path, limits=limits)
    assert streamed.ok, streamed.error_message
    assert streamed.metadata["trace_file"]["bytes"] > 10 * streamed.metadata["runtime_metrics"]["peak_managed_bytes"]
    assert run_ir(PROGRAM, trace_enabled=True, limits=limits).error_code == "RT-BUDGET-003"
    assert save(tmp_path, output="empty", config={"max_bytes": 0}).metadata["trace_file"]["events"] == 0
    assert (tmp_path / "empty").read_bytes() == b""


def test_path_admission_and_no_overwrite(tmp_path):
    root = tmp_path / "root"
    root.mkdir()
    (root / "outside").symlink_to(tmp_path, target_is_directory=True)
    for name in ("../bad", "outside/bad", str(tmp_path / "bad"), "", "a\\b"):
        assert save(root, output=name).error_code == "TRACE-PATH-001"
    assert not (tmp_path / "bad").exists()
    assert save(root, filesystem_write=False).error_code == "TRACE-PERM-001"
    assert save(root, mode="off").error_code == "RTH-PROTO-004"
    assert save(root, output=True).error_code == "RTH-PROTO-004"
    assert save(root, output="absent/file").error_code == "TRACE-IO-001"
    for name in ("first", "second.partial"):
        (root / name).write_text("keep")
        assert save(root, output=name.split(".")[0]).error_code == "TRACE-IO-001"
        assert (root / name).read_text() == "keep"


@pytest.mark.parametrize("limit,code", [
    ("max_execution_ms", "RT-DEADLINE-001"), ("max_output_bytes", "RT-BUDGET-002"),
    ("max_managed_bytes", "RT-BUDGET-003"), ("max_vm_instructions", "RT-BUDGET-001")])
def test_no_publication_after_failure(tmp_path, limit, code):
    ir = lower_program(parse(loop(1000000))) if limit == "max_execution_ms" else PROGRAM
    failed = save(tmp_path, ir, limits={limit: 1})
    assert failed.error_code == code and failed.calculation_results is None
    assert not list(tmp_path.iterdir())


def test_visible_progress_cancel_and_worker_reuse(tmp_path):
    worker = Worker()
    target = tmp_path / "events.jsonl"
    staging = tmp_path / "events.jsonl.partial"
    try:
        with ThreadPoolExecutor(max_workers=1) as pool:
            future = pool.submit(save, tmp_path, lower_program(parse(loop(100000000))),
                                 worker=worker, limits={"max_loop_iterations": 100000000})
            end = time.monotonic() + 8
            while not staging.exists() or staging.stat().st_size < 2048:
                assert not future.done() and time.monotonic() < end
                time.sleep(0.002)
            with staging.open("rb") as file:
                RECORD.validate(json.loads(file.readline()))
            assert not target.exists() and worker.cancel()
            assert future.result(timeout=5).error_code == "RT-CANCEL-001"
        assert not staging.exists() and not target.exists()
        process = worker.process
        assert save(tmp_path, worker=worker).ok and worker.process is process
        assert target.exists() and not staging.exists()
    finally:
        worker.close()


@pytest.mark.parametrize("project", [False, True])
def test_cli(tmp_path, project):
    args = [ROOT / "reason", "run"]
    if project:
        (tmp_path / "reason.toml").write_text('[package]\nname="sample"\nversion="1.0.0"\n')
        (tmp_path / "src").mkdir()
        source = tmp_path / "src/main.rsn"
    else:
        source = tmp_path / "main.rsn"
        args.append(source)
    source.write_text(loop(3))
    proc = subprocess.run([*args, "--trace-output=run.jsonl", "--allow-write", "--json"],
                          cwd=tmp_path, capture_output=True, text=True, timeout=30)
    assert proc.returncode == 0, (proc.stderr, proc.stdout[-800:])
    result = json.loads(proc.stdout)["runtime_result"]
    assert result["result"] == 3
    assert list(iter_trace_file(tmp_path / "run.jsonl", result["trace_file"]))


def test_final_publication_never_replaces_program_output(tmp_path):
    ir = lower_program(parse('''module Concurrent {
 calculation Answer {
  let marker = artifact.write_text("events.jsonl", "created during execution")
  result = 1
 }
}'''))
    result = save(tmp_path, ir)
    assert result.error_code == "TRACE-IO-001"
    assert (tmp_path / "events.jsonl").read_text() == "created during execution"
    assert not (tmp_path / "events.jsonl.partial").exists()


def test_typed_entry_and_empty_trace(tmp_path):
    ir = lower_program(parse('''module Typed {
 pub fn Add(x: int) -> int { return x + 1 }
}'''))
    result = save(tmp_path, ir, mode="full", entry="Add", inputs={"x": 2})
    assert result.ok and result.calculation_results == {"fn.Typed::Add": 3}
    assert list(iter_trace_file(tmp_path / "events.jsonl", result.metadata["trace_file"])) == []
