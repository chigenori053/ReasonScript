"""Persistent caller continuations and incremental checkpoint chains."""
import json
from pathlib import Path
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor

import pytest

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import find_binary, run_ir
from frontend.language_surface import parse
from toolchain.resident import Worker

ROOT = Path(__file__).resolve().parents[1]
pytestmark = pytest.mark.skipif(find_binary() is None, reason="native runtime required")

SOURCE = """module Calls {
 fn Mark(x: int) -> int {
  print(x)
  reasoning.event("HYPOTHESIS_VERIFIED", x, "確認")
  return x + 1
 }
 fn Add(a: int, b: int) -> int { return a + b }
 fn Descend(n: int) -> int {
  if n == 0 {
   let i = 0
   while i < 5 {
    i = Mark(i)
   }
   return i
  }
  return Add(Mark(n), Descend(n - 1))
 }
 calculation Answer {
  result = 2 + Descend(4)
 }
}"""
PROGRAM = lower_program(parse(SOURCE))
OPTIONS = dict(trace_enabled=True, reason_units="rus_with_state", executable_reason_units="full",
               causal_observation_source="native", causal_evaluation="full",
               limits=dict(max_managed_bytes=3000000, max_vm_instructions=1000, max_output_bytes=1000000))


def save(root, program, name, steps, parent=None, incremental=True, **options):
    config = dict(output=name, after_steps=steps)
    if parent:
        config.update(resume=parent, incremental=incremental)
    result = run_ir(program, cwd=root, checkpoint=config, **options)
    assert result.ok and "checkpoint" in result.metadata, result.error_message
    desc = result.metadata["checkpoint"]
    assert desc["bytes"] == (root / name).stat().st_size
    return desc


@pytest.mark.parametrize("trace", [{"mode": "delta"}, {"output": "log", "scope": "all", "graph": "disk"}])
def test_recursive_argument_continuations(tmp_path, trace):
    ref = tmp_path / "ref"
    ref.mkdir()
    options = dict(**OPTIONS, trace_config=trace)
    whole = run_ir(PROGRAM, cwd=ref, **options)
    assert whole.ok and whole.calculation_results == {"Answer": 21}
    total = whole.metadata["runtime_metrics"]["vm_instructions_charged"]
    depth = 0
    parent = None
    for step in range(1, total):
        name = f"frame-{step}"
        desc = save(tmp_path, PROGRAM, name, 1, parent, step % 20 != 1, **options)
        assert desc["steps"] == step and desc["generation"] == (step - 1) % 20
        depth = max(depth, desc["frames"])
        assert not (tmp_path / "log").exists()
        parent = name
    assert depth >= 7
    final = run_ir(PROGRAM, cwd=tmp_path, checkpoint={"resume": parent}, **options)
    assert final.ok, final.error_message
    assert final.console_output == whole.console_output
    assert final.metadata == whole.metadata
    assert final.calculation_results == whole.calculation_results
    if "output" in trace:
        assert (tmp_path / "log").read_bytes() == (ref / "log").read_bytes()


def test_incremental_size_and_independent_rebase(tmp_path):
    program = lower_program(parse(SOURCE.replace("i < 5", "i < 120")))
    base = save(tmp_path, program, "base", 410, **OPTIONS)
    delta = save(tmp_path, program, "delta", 3, "base", **OPTIONS)
    assert delta["parent"] == "base" and delta["bytes"] < base["bytes"] // 4
    save(tmp_path, program, "next", 3, "delta", **OPTIONS)
    standalone = save(tmp_path, program, "full", 3, "next", False, **OPTIONS)
    assert standalone["generation"] == 0 and "parent" not in standalone
    (tmp_path / "base").rename(tmp_path / "moved")
    opts = dict(cwd=tmp_path, checkpoint={"resume": "next", "output": "never", "incremental": True, "after_steps": 1})
    assert run_ir(program, **opts, **OPTIONS).error_code == "RT-CHECKPOINT-002"
    (tmp_path / "base").write_bytes((tmp_path / "full").read_bytes())
    assert run_ir(program, **opts, **OPTIONS).error_code == "RT-CHECKPOINT-001"
    assert not (tmp_path / "never").exists()
    resumed = run_ir(program, cwd=tmp_path, checkpoint={"resume": "full"}, **OPTIONS)
    assert resumed.calculation_results == {"Answer": 136}


def test_alias_across_stack_and_prior_argument_effect(tmp_path):
    ir = lower_program(parse("""module Mutation {
 fn Write() -> int {
  let wrote = artifact.write_text("marker", "once")
  return 2
 }
 fn Update(arg: [int]) -> int {
  let a = arg
  a[0] = a[0] + 1
  let i = 0
  while i < 4 {
   a[0] = a[0] + 1
   i = i + 1
  }
  return a[0]
 }
 fn Add(x: int, y: int) -> int { return x + y }
 calculation Answer {
  let a = [5]
  let resultValue = a[0] + Add(Write(), Update(a))
  result = resultValue + a[0]
 }
}"""))
    parent = save(tmp_path, ir, "saved", 10, **OPTIONS)
    assert parent["frames"] == 2
    marker = tmp_path / "marker"
    assert marker.read_text() == "once"
    marker.write_text("kept")
    final = run_ir(ir, cwd=tmp_path, filesystem_write=False, checkpoint={"resume": "saved"}, **OPTIONS)
    assert final.calculation_results == {"Answer": 27} and marker.read_text() == "kept"
    ref = tmp_path / "ref"
    ref.mkdir()
    assert final.metadata == run_ir(ir, cwd=ref, **OPTIONS).metadata


def test_nested_worker_pause(tmp_path):
    ir = lower_program(parse("""module Worker {
 fn Long() -> int {
  let wrote = artifact.write_text("started", "yes")
  let i = 0
  while i < 900000 {
   i = i + 1
  }
  return i
 }
 fn Outer() -> int { return Long() }
 calculation A {
  result = Outer()
 }
}"""))
    worker = Worker()
    try:
        with ThreadPoolExecutor() as pool:
            future = pool.submit(run_ir, ir, cwd=tmp_path, worker=worker, checkpoint={"output": "saved"},
                                 limits={"max_loop_iterations": 1000000, "max_execution_ms": 5000})
            end = time.monotonic() + 5
            while not (tmp_path / "started").exists():
                assert not future.done() and time.monotonic() < end
                time.sleep(0.002)
            assert worker.pause()
            assert future.result(timeout=5).metadata["checkpoint"]["frames"] == 3
            assert run_ir(PROGRAM, worker=worker, cwd=tmp_path).ok
    finally:
        worker.close()


def test_nested_budget_and_chain_limit(tmp_path):
    limits = {"max_vm_instructions": 40}
    save(tmp_path, PROGRAM, "0", 1, limits=limits)
    for i in range(1, 33):
        assert save(tmp_path, PROGRAM, str(i), 1, str(i-1), limits=limits)["generation"] == i
    result = run_ir(PROGRAM, cwd=tmp_path, limits=limits, checkpoint={
        "output": "extra", "resume": "32", "after_steps": 1, "incremental": True})
    assert result.error_code == "RT-CHECKPOINT-001" and not (tmp_path / "extra").exists()
    desc = save(tmp_path, PROGRAM, "full", 1, "32", False, limits=limits)
    assert desc["steps"] == 34
    assert run_ir(PROGRAM, cwd=tmp_path, limits=limits,
                  checkpoint={"resume": "full"}).error_code == "RT-BUDGET-001"


@pytest.mark.parametrize("project", [False, True])
def test_incremental_cli(tmp_path, project):
    cmd = [ROOT / "reason", "run"]
    if project:
        (tmp_path / "reason.toml").write_text('[package]\nname="stack"\nversion="1.0.0"\n')
        (tmp_path / "src").mkdir()
        path = tmp_path / "src/main.rsn"
    else:
        path = tmp_path / "main.rsn"
        cmd.append(path)
    path.write_text(SOURCE)
    cmd.extend(["--allow-write", "--allow-read", "--json"])
    assert subprocess.run(cmd + ["--incremental"], cwd=tmp_path, capture_output=True).returncode == 2
    for name, flags in (("base", []), ("child", ["--resume", "base", "--incremental"])):
        result = json.loads(subprocess.check_output(
            cmd + flags + ["--checkpoint-output", name, "--pause-after-steps", "9"], cwd=tmp_path))
        info = result["runtime_result"]["checkpoint"]
        assert info["frames"] > 1 and info["generation"] == int(name == "child")
    assert info["parent"] == "base"
    result = json.loads(subprocess.check_output(cmd + ["--resume", "child"], cwd=tmp_path))
    assert result["runtime_result"]["result"] == 21


def test_delta_shares_large_frame_without_projection_history(tmp_path):
    program = lower_program(parse("""module Data {
 fn Sum(items: [int]) -> int {
  let i = 0
  let total = 0
  while i < 80 {
   total = total + items[i]
   i = i + 1
  }
  return total
 }
 calculation Answer {
  let data = sequence.range(0, 10000, 1)
  result = Sum(data)
 }
}"""))
    base = save(tmp_path, program, "a", 50)
    child = save(tmp_path, program, "b", 25, "a")
    assert child["frames"] == 2 and child["bytes"] < base["bytes"] // 10
    assert run_ir(program, cwd=tmp_path, checkpoint={"resume": "b"}).calculation_results == {"Answer": 3160}
