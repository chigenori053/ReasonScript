"""Cross-event collection reuse, retention and execution checkpoint costs."""
import json
import subprocess

import pytest

from computation_ir_tests.test_native_collections import program
from computation_ir_tests.test_shared_trace_checkpoint import (
    DESCRIPTOR, LIMITS, ROOT, SCHEMA, SOURCE, expanded,
)
from frontend.computation_ir.rust_bridge import iter_resolved_state_events, restore_trace_file, run_ir


def run(ir, path, fmt="incremental", cp=None, **config):
    result = run_ir(ir, cwd=path, checkpoint=cp, trace_enabled=True, limits=LIMITS,
                    trace_config=dict(checkpoint_format=fmt, checkpoint_interval=1, **config))
    assert result.ok, result.error_message
    return result


@pytest.mark.parametrize("kind", ["map", "set"])
def test_reuse_and_file_size(tmp_path, kind):
    rows = "\n".join(f"{i}: {i}" if kind == "map" else str(i) for i in range(1024))
    ir = program(f"""let xs = {kind} {{
{rows}
}}
let i = 0
while i < 32 {{
i = i + 1
}}
result = xs.length""")
    shared = run(ir, tmp_path, "shared")
    whole = run(ir, tmp_path)
    events = whole.metadata["loop_trace"]
    assert len(events) == 32
    assert list(iter_resolved_state_events(events)) == shared.metadata["loop_trace"]
    for i, event in enumerate(events):
        SCHEMA.validate(event)
        cp = event["shared_checkpoint"]
        if i:
            assert cp["base_event_id"] == i and cp["collections"] == [{"reuse": 1}]
        else:
            assert len(cp["collections"][0]) == 1024
    metrics = whole.metadata["runtime_metrics"]
    baseline = shared.metadata["runtime_metrics"]
    assert metrics["trace_bytes"] * 5 <= baseline["trace_bytes"]
    assert metrics["peak_managed_bytes"] < baseline["peak_managed_bytes"]
    assert metrics["vm_instructions_charged"] == baseline["vm_instructions_charged"]
    for fmt in ("shared", "incremental"):
        pause = run(ir, tmp_path, fmt, dict(output=fmt, after_steps=metrics["vm_instructions_charged"]-2))
        desc = pause.metadata["checkpoint"]
        DESCRIPTOR.validate(desc)
        assert desc["bytes"] == (tmp_path / fmt).stat().st_size
    assert desc["schema"] == "reasonscript-checkpoint/4.0"
    assert desc["bytes"] * 5 <= (tmp_path / "shared").stat().st_size
    assert run(ir, tmp_path, cp=dict(resume="incremental")).metadata == whole.metadata
    for fmt, other in [("shared", "incremental"), ("incremental", "shared")]:
        mismatch = run_ir(ir, cwd=tmp_path, checkpoint=dict(resume=other), trace_enabled=True,
                          limits=LIMITS, trace_config=dict(checkpoint_interval=1, checkpoint_format=fmt))
        assert mismatch.error_code == "RT-CHECKPOINT-001"


@pytest.mark.parametrize("mode", ["delta", "sampled"])
def test_rollover_and_sample_eviction(tmp_path, mode):
    ir = program("""let fixed = set {
42
}
let moving = set {
1
2
3
4
}
let i = 0
while i < 350 {
set.remove(moving, i)
set.add(moving, i + 5)
i = i + 1
}
result = (fixed, moving)""")
    whole = run(ir, tmp_path, mode=mode)
    events = whole.metadata["loop_trace"]
    assert list(iter_resolved_state_events(events)) == run(ir, tmp_path, "shared", mode=mode).metadata["loop_trace"]
    by_id = {e["event_id"]: e["shared_checkpoint"] for e in events}
    assert "base_event_id" not in by_id[33]
    for i in (2, 34, 100, 300, 350):
        fixed, moving = by_id[i]["collections"]
        assert fixed == {"reuse": 1} and isinstance(moving, list)
    if mode == "sampled":
        assert 199 not in by_id and by_id[200]["base_event_id"] == 100
        assert by_id[350]["base_event_id"] == 300
    steps = whole.metadata["runtime_metrics"]["vm_instructions_charged"] // 2
    run(ir, tmp_path, cp=dict(output="pause", after_steps=steps), mode=mode, output="history")
    saved = run(ir, tmp_path, cp=dict(resume="pause"), mode=mode, output="history")
    assert restore_trace_file(tmp_path / "history", saved.metadata)["loop_trace"] == events
    run(ir, tmp_path, cp=dict(output="inline", after_steps=steps), mode=mode)
    assert run(ir, tmp_path, cp=dict(resume="inline"), mode=mode).metadata == whole.metadata


def test_reader_rejects_broken_history():
    def event(i, base=None, ref=1, frame=1, durable=True):
        cp = dict(schema="reasonscript-state-checkpoint/2.0", durable=durable, frame_depth=1,
                  bindings={"x": None}, links=[dict(owner=0, path=["x"], target=1)], collections=[[7]])
        if base is not None:
            cp.update(base_event_id=base, collections=[dict(reuse=ref)])
        return dict(frame_id=frame, event_id=i, shared_checkpoint=cp)

    first = event(1)
    for bad in ([event(2, 1)], [first, event(2, 1, frame=2)], [first, event(2, 1, ref=True)],
                [first, event(2, 1, ref=2)], [first, event(2, 1), event(3, 1)],
                [first, event(1, 1)], [event(1, durable=False), event(2, 1)],
                [first] + [event(i, i-1) for i in range(2, 34)]):
        with pytest.raises(ValueError):
            list(iter_resolved_state_events(bad))


def test_cli_incremental(tmp_path):
    path = tmp_path / "example.rsn"
    path.write_text(SOURCE)
    command = [str(ROOT / "reason"), "run", str(path), "--trace=delta", "--trace-checkpoint-interval=1", "--json"]
    events = json.loads(subprocess.check_output([*command, "--trace-checkpoint-format=incremental"], cwd=ROOT))["trace"]
    assert expanded(iter_resolved_state_events(events)) == json.loads(subprocess.check_output(command, cwd=ROOT))["trace"]
    assert any("base_event_id" in e["shared_checkpoint"] for e in events)
