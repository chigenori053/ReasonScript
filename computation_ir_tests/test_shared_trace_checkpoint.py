"""Shared event snapshots and execution checkpoints on the Rust VM."""
import json
from pathlib import Path
import subprocess

from jsonschema import Draft202012Validator
import pytest

from computation_ir_tests.test_native_collections import program
from computation_ir_tests.test_relation_state_runtime import verify_trace
from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import (
    expand_state_checkpoint, iter_resolved_state_events, restore_trace_file, run_ir,
)
from frontend.language_surface import parse

ROOT = Path(__file__).resolve().parents[1]
SCHEMA = Draft202012Validator(json.loads((ROOT / "schemas/state_delta_trace.schema.json").read_text()))
DESCRIPTOR = Draft202012Validator(json.loads((ROOT / "schemas/runtime_result.schema.json").read_text())
                                 ["properties"]["metadata"]["properties"]["checkpoint"])
LIMITS = dict(max_vm_instructions=100000, max_managed_bytes=10000000, max_output_bytes=10000000)


def expanded(events):
    result = []
    for event in events:
        SCHEMA.validate(event)
        copy = dict(event)
        if "shared_checkpoint" in copy:
            copy["checkpoint"] = expand_state_checkpoint(copy)
            del copy["shared_checkpoint"]
        result.append(copy)
    return result


@pytest.mark.parametrize("kind", ["map", "set"])
def test_size_and_resume(tmp_path, kind):
    rows = "\n".join(f"{i}: {i}" if kind == "map" else str(i) for i in range(1024))
    aliases = "\n".join(f"let a{i} = xs" for i in range(32))
    ir = program(f"""let xs = {kind} {{
{rows}
}}
{aliases}
let i = 0
while i < 8 {{
{kind}.remove(xs, i)
i = i + 1
}}
result = xs.length""")

    def run(fmt, checkpoint=None):
        return run_ir(ir, cwd=tmp_path, limits=LIMITS, checkpoint=checkpoint, trace_enabled=True,
                      trace_config=dict(checkpoint_format=fmt, state_hash="keyed", checkpoint_interval=1))

    dense, shared = run("dense"), run("shared")
    assert shared.calculation_results == dense.calculation_results == {"Answer": 1016}
    events = shared.metadata["loop_trace"]
    assert expanded(events) == dense.metadata["loop_trace"]
    for event in events:
        cp = event["shared_checkpoint"]
        assert len(cp["collections"]) == 1 and len(cp["links"]) == 33
    m, base = (r.metadata["runtime_metrics"] for r in (shared, dense))
    assert m["trace_bytes"] * 10 <= base["trace_bytes"]
    assert m["vm_instructions_charged"] == base["vm_instructions_charged"]
    sizes = []
    for fmt, version in [("dense", 2), ("shared", 3)]:
        pause = run(fmt, {"output": fmt, "after_steps": m["vm_instructions_charged"] - 8})
        desc = pause.metadata["checkpoint"]
        DESCRIPTOR.validate(desc)
        assert desc["schema"] == f"reasonscript-checkpoint/{version}.0"
        sizes.append((tmp_path / fmt).stat().st_size)
        assert desc["bytes"] == sizes[-1]
    assert sizes[1] * 10 <= sizes[0]
    assert run("shared", {"resume": "shared"}).metadata == shared.metadata
    assert run("dense", {"resume": "shared"}).error_code == "RT-CHECKPOINT-001"
    assert run("shared", {"resume": "dense"}).error_code == "RT-CHECKPOINT-001"


SOURCE = """module Graph {
 fn Edit(m: map<int, set<int>>) -> int {
  let alias = m
  let i = 0
  while i < 3 {
   let inner = alias[5]
   set.remove(inner, i)
   map.remove(alias, i)
   i = i + 1
  }
  return m.length
 }
 calculation Answer {
  let s = set {
   0
   1
   2
   3
   4
   5
  }
  let same = set {
   0
   1
   2
   3
   4
   5
  }
  let m = map {
   0: s
   1: s
   2: s
   3: same
   4: same
   5: s
  }
  let copies = [m, m]
  let n = 0
  while n < 1 {
   n = Edit(m)
  }
  map.insert(m, 1, s)
  result = (n, copies)
 }
}"""


@pytest.mark.parametrize("mode", ["sampled", "delta"])
@pytest.mark.parametrize("state_hash", ["positional", "keyed"])
@pytest.mark.parametrize("fmt", ["shared", "incremental", "row-delta"])
def test_nested_sharing_and_incremental_stack(tmp_path, monkeypatch, mode, state_hash, fmt):
    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    ir = lower_program(parse(SOURCE))

    def run(cp=None, limits=LIMITS, **config):
        trace = dict(mode=mode, state_hash=state_hash, checkpoint_format=fmt, checkpoint_interval=1)
        return run_ir(ir, cwd=tmp_path, checkpoint=cp, trace_enabled=True,
                      trace_config={**trace, **config}, limits=limits)

    dense = run(checkpoint_format="dense")
    whole = run()
    assert whole.ok, whole.error_message
    assert dense.calculation_results == whole.calculation_results
    events = whole.metadata["loop_trace"]
    for event in events:
        SCHEMA.validate(event)
    resolved = list(iter_resolved_state_events(events))
    assert expanded(resolved) == dense.metadata["loop_trace"]
    verify_trace(expanded(resolved), keyed=state_hash == "keyed")
    assert events[-1]["operation"] == "state_finalize"
    assert len(events[-1]["shared_checkpoint"]["collections"]) == 3
    assert run().metadata == whole.metadata
    metrics = whole.metadata["runtime_metrics"]
    assert run(max_bytes=metrics["trace_bytes"]).metadata["loop_trace"] == events
    limited = run(max_bytes=metrics["trace_bytes"] - 1)
    assert limited.metadata["trace_diagnostics"][0]["code"] == "TRACE-BUDGET-001"
    assert limited.calculation_results == whole.calculation_results
    peak = metrics["peak_managed_bytes"]
    assert run(limits={**LIMITS, "max_managed_bytes": peak}).ok
    assert run(limits={**LIMITS, "max_managed_bytes": peak-1}).error_code == "RT-BUDGET-003"

    previous = None
    depth = 0
    for i in range(100):
        config = {"output": f"checkpoint-{i}", "after_steps": 5}
        if previous:
            config.update(resume=previous, incremental=i % 15 != 0)
        sliced = run(config)
        assert sliced.ok, sliced.error_message
        if "checkpoint" not in sliced.metadata:
            break
        desc = sliced.metadata["checkpoint"]
        assert desc["generation"] == i % 15
        depth = max(depth, desc["frames"])
        previous = config["output"]
    assert depth >= 2
    assert sliced.calculation_results == whole.calculation_results
    assert sliced.metadata == whole.metadata
    saved = run(output="history", scope="all", format="compact")
    assert saved.ok, saved.error_message
    assert restore_trace_file(tmp_path / "history", saved.metadata)["loop_trace"] == events
    stream = dict(output="resumed", scope="all", format="compact")
    steps = metrics["vm_instructions_charged"] // 3
    assert run(dict(output="first", after_steps=steps), **stream).ok
    child = run(dict(output="second", resume="first", incremental=True, after_steps=steps), **stream)
    assert child.metadata["checkpoint"]["generation"] == 1
    assert not (tmp_path / "resumed").exists()
    assert run(dict(resume="second"), **stream).calculation_results == whole.calculation_results
    assert (tmp_path / "resumed").read_bytes() == (tmp_path / "history").read_bytes()


def test_reader_validates_references_and_limits():
    link = {"owner": 0, "path": ["a"], "target": 1}
    body = {"schema": "reasonscript-state-checkpoint/1.0", "bindings": {"a": None, "b": None},
            "collections": [[None, 3]], "links": [link, {**link, "path": ["b"]}]}
    event = {"shared_checkpoint": body}
    result = expand_state_checkpoint(event, max_nodes=7)
    assert result == {"a": [None, 3], "b": [None, 3]}
    result["a"].clear()
    assert result["b"] == [None, 3] and body["collections"] == [[None, 3]]
    with pytest.raises(ValueError):
        expand_state_checkpoint(event, max_nodes=6)
    for patch in ({"schema": "unknown"}, {"links": [link, link]}, {"links": []},
                  {"links": [{**link, "target": True}]}, {"links": [{**link, "target": 2}]},
                  {"links": [{**link, "path": ["bad"]}]}, {"bindings": {"a": 1}},
                  {"links": [link, {"owner": 1, "path": ["0"], "target": 1}]}):
        with pytest.raises(ValueError):
            expand_state_checkpoint({"shared_checkpoint": {**body, **patch}})
    dense = {"checkpoint": {"items": [1]}}
    assert expand_state_checkpoint(dense) == dense["checkpoint"]
    with pytest.raises(ValueError):
        expand_state_checkpoint({**dense, **event})


def test_checkpoint_format_cli_and_invalid_modes(tmp_path):
    path = tmp_path / "test.rsn"
    path.write_text(SOURCE)
    cmd = [str(ROOT / "reason"), "run", str(path), "--json", "--trace=delta"]
    dense = json.loads(subprocess.check_output(cmd, cwd=ROOT))
    shared = json.loads(subprocess.check_output([*cmd, "--trace-checkpoint-format=shared"], cwd=ROOT))
    assert expanded(shared["trace"]) == dense["trace"]
    assert subprocess.run([*cmd, "--trace-checkpoint-format", "bogus"], cwd=ROOT).returncode != 0
    ir = lower_program(parse(SOURCE))
    for mode, fmt in [("off", "shared"), ("full", "shared"), ("off", "incremental"),
                      ("full", "incremental"), ("delta", "invalid"), ("sampled", 1)]:
        r = run_ir(ir, trace_config={"mode": mode, "checkpoint_format": fmt})
        assert r.error_code == "TRACE-DELTA-001"
