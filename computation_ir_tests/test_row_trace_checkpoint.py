"""Row deltas across checkpoint boundaries on the native VM."""
import json
import subprocess

import pytest

from computation_ir_tests.test_native_collections import program
from computation_ir_tests.test_shared_trace_checkpoint import DESCRIPTOR, LIMITS, ROOT, SCHEMA
from frontend.computation_ir.rust_bridge import iter_resolved_state_events, restore_trace_file, run_ir


def run(ir, path, fmt="row-delta", cp=None, interval=1, **config):
    result = run_ir(ir, cwd=path, checkpoint=cp, trace_enabled=True, limits=LIMITS,
                    trace_config=dict(checkpoint_format=fmt, checkpoint_interval=interval, **config))
    assert result.ok, result.error_message
    return result


def resolved(result):
    events = result.metadata["loop_trace"]
    for event in events:
        SCHEMA.validate(event)
    return list(iter_resolved_state_events(events))


@pytest.mark.parametrize("kind", ["map", "set"])
def test_front_deletion_cost(tmp_path, kind):
    rows = "\n".join(f"{i}: {i}" if kind == "map" else str(i) for i in range(1024))
    ir = program(f"""let xs = {kind} {{
{rows}
}}
let i = 0
while i < 32 {{
{kind}.remove(xs, i)
i = i + 1
}}
result = xs.length""")
    prior = run(ir, tmp_path, "incremental", state_hash="keyed")
    whole = run(ir, tmp_path, state_hash="keyed")
    assert whole.calculation_results == prior.calculation_results == {"Answer": 992}
    assert resolved(whole) == resolved(prior)
    events = whole.metadata["loop_trace"]
    assert len(events) == 32
    for i, event in enumerate(events[1:], 1):
        assert event["shared_checkpoint"]["collections"] == [
            dict(patch=1, length=1024-i, remove=[0], replace=[], append=[])]
    metrics = whole.metadata["runtime_metrics"]
    baseline = prior.metadata["runtime_metrics"]
    assert metrics["trace_bytes"] * 5 <= baseline["trace_bytes"]
    assert metrics["peak_managed_bytes"] < baseline["peak_managed_bytes"]
    assert metrics["vm_instructions_charged"] == baseline["vm_instructions_charged"]
    for fmt in ("incremental", "row-delta"):
        pause = run(ir, tmp_path, fmt, dict(output=fmt, after_steps=metrics["vm_instructions_charged"]-2),
                    state_hash="keyed")
        desc = pause.metadata["checkpoint"]
        DESCRIPTOR.validate(desc)
        assert desc["bytes"] == (tmp_path / fmt).stat().st_size
    assert desc["schema"] == "reasonscript-checkpoint/5.0"
    assert desc["bytes"] * 10 <= (tmp_path / "incremental").stat().st_size * 3
    assert run(ir, tmp_path, cp=dict(resume="row-delta"), state_hash="keyed").metadata == whole.metadata
    for fmt, other in [("incremental", "row-delta"), ("row-delta", "incremental")]:
        mismatch = run_ir(ir, cwd=tmp_path, checkpoint=dict(resume=other), trace_enabled=True,
                          limits=LIMITS, trace_config=dict(checkpoint_interval=1, checkpoint_format=fmt,
                                                         state_hash="keyed"))
        assert mismatch.error_code == "RT-CHECKPOINT-001"


@pytest.mark.parametrize("mode", ["delta", "sampled"])
def test_mixed_edits_through_compaction(tmp_path, monkeypatch, mode):
    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    rows = "\n".join(f"{i}: {i}" for i in range(48))
    ir = program(f"""let m = map {{
{rows}
}}
let alias = m
let i = 0
while i < 310 {{
  alias[i] = 5
  map.remove(m, i)
  map.insert(alias, i + 48, i)
  alias[i + 47] = 999
  m[i + 10] = i
  i = i + 1
}}
result = alias""")
    opts = dict(mode=mode, state_hash="keyed", interval=2)
    whole = run(ir, tmp_path, **opts)
    events = whole.metadata["loop_trace"]
    shared = run(ir, tmp_path, "shared", **opts)
    assert resolved(whole) == shared.metadata["loop_trace"]
    assert whole.calculation_results == shared.calculation_results
    second = events[1]["shared_checkpoint"]["collections"][0]
    assert second == dict(patch=1, length=48, remove=[0], replace=[[10, [11, 1]], [47, [48, 999]]],
                          append=[[49, 1]])
    steps = whole.metadata["runtime_metrics"]["vm_instructions_charged"] // 3
    for output in (None, "history"):
        opts.update({"output": output} if output else {})
        first, child = f"{output}-first", f"{output}-child"
        run(ir, tmp_path, cp=dict(output=first, after_steps=steps), **opts)
        run(ir, tmp_path, cp=dict(output=child, resume=first, incremental=True, after_steps=steps), **opts)
        resumed = run(ir, tmp_path, cp=dict(resume=child), **opts)
        if output:
            assert restore_trace_file(tmp_path / output, resumed.metadata)["loop_trace"] == events
        else:
            assert resumed.metadata == whole.metadata


@pytest.mark.parametrize("size,interval", [(6, 2), (300, 131)])
def test_small_or_overflow_falls_back(tmp_path, size, interval):
    rows = "\n".join(str(i) for i in range(size))
    ir = program(f"""let s = set {{
{rows}
}}
let i = 0
while i < {interval} {{
set.remove(s, i)
i = i + 1
}}
result = s.length""")
    result = run(ir, tmp_path, interval=interval, state_hash="keyed")
    assert resolved(result) == run(ir, tmp_path, "shared", interval=interval, state_hash="keyed").metadata["loop_trace"]
    assert result.metadata["loop_trace"][-1]["shared_checkpoint"]["collections"] == [list(range(interval, size))]


def test_invalid_patch_rejected():
    def event(i, bodies):
        cp = dict(schema="reasonscript-state-checkpoint/3.0", frame_depth=1, durable=True,
                  bindings={"x": None}, links=[dict(owner=0, path=["x"], target=1)], collections=bodies)
        if i > 1:
            cp["base_event_id"] = i-1
        return dict(frame_id=1, event_id=i, shared_checkpoint=cp)

    first = event(1, [[1, 2, 3]])
    patch = dict(patch=1, length=3, remove=[0], replace=[[2, 7]], append=[8])
    result = list(iter_resolved_state_events([first, event(2, [patch])]))
    assert result[0]["shared_checkpoint"]["collections"] == [[1, 2, 3]]
    assert result[1]["shared_checkpoint"]["collections"] == [[2, 7, 8]]
    for bad in (dict(length=4), dict(patch=True), dict(patch=2), dict(remove=[1, 1]), dict(remove=[2, 0]),
                dict(remove=[-1]), dict(remove=[False]), dict(replace=[[0, 2]]), dict(replace=[[3, 2]]),
                dict(replace=[[1]]), dict(append=None), dict(extra=1)):
        with pytest.raises(ValueError):
            list(iter_resolved_state_events([first, event(2, [{**patch, **bad}])]))
    with pytest.raises(ValueError):
        list(iter_resolved_state_events([first, event(2, [patch, patch])]))


def test_row_cli(tmp_path):
    path = tmp_path / "demo.rsn"
    rows = "\n".join(str(i) for i in range(64))
    path.write_text(f"""module Demo {{
 calculation Answer {{
  let s = set {{
{rows}
  }}
  let i = 0
  while i < 3 {{
   set.remove(s, i)
   i = i + 1
  }}
  result = s.length
 }}
}}""")
    command = [str(ROOT / "reason"), "run", str(path), "--trace=delta", "--trace-checkpoint-interval=1", "--json"]
    def events(fmt):
        return json.loads(subprocess.check_output([*command, "--trace-checkpoint-format", fmt], cwd=ROOT))["trace"]
    trace = events("row-delta")
    assert list(iter_resolved_state_events(trace)) == events("shared")
    assert trace[1]["shared_checkpoint"]["collections"][0]["remove"] == [0]
