"""Adaptive change format selection and compact execution saves."""
import json
import subprocess

import pytest

from computation_ir_tests.test_shared_trace_changes import source
from computation_ir_tests.test_shared_trace_checkpoint import DESCRIPTOR, LIMITS, ROOT, SCHEMA, SOURCE
from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import expand_state_changes, iter_resolved_state_events, run_ir
from frontend.language_surface import parse


def size(value):
    return len(json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode())


def packed(edit):
    return [edit[k] for k in ("operation", "path", "old", "new")]


def candidates(event):
    # Independent reference builds both representations from the v1 event.
    flat = {"compact_changes": [packed(e) for e in expand_state_changes(event)]}
    if "changes" in event:
        return [flat]
    groups = []
    for g in event["shared_changes"]["groups"]:
        if "paths" in g:
            paths = None if g["paths"] == "previous" else g["paths"]
            groups.append([paths, [packed(e) for e in g["edits"]]])
        else:
            groups.append(packed(g))
    return [flat, {"shared_changes": dict(schema="reasonscript-state-changes/2.0", groups=groups)}]


@pytest.mark.parametrize("kind", ["map", "set"])
@pytest.mark.parametrize("aliases", [0, 1, 64])
def test_size_and_checkpoint(tmp_path, kind, aliases):
    ir = source(kind, aliases)

    def run(fmt, cp=None):
        return run_ir(ir, cwd=tmp_path, limits=LIMITS, trace_enabled=True, checkpoint=cp,
                      trace_config=dict(change_format=fmt, state_hash="keyed", checkpoint_format="row-delta",
                                        checkpoint_interval=0))

    regular, shared, auto = [run(fmt) for fmt in ("expanded", "shared", "auto")]
    assert regular.calculation_results == shared.calculation_results == auto.calculation_results == {"Answer": 128}
    events = auto.metadata["loop_trace"]
    assert list(iter_resolved_state_events(events)) == list(iter_resolved_state_events(regular.metadata["loop_trace"]))
    for old, event in zip(shared.metadata["loop_trace"], events, strict=True):
        SCHEMA.validate(event)
        selected = min(candidates(old), key=size)
        assert selected.items() <= event.items()
    metrics = [r.metadata["runtime_metrics"] for r in (regular, shared, auto)]
    assert len({m["vm_instructions_charged"] for m in metrics}) == 1
    trace = [m["trace_bytes"] for m in metrics]
    assert trace[2] <= min(trace[:2])
    files = []
    for fmt in ("expanded", "shared", "auto"):
        paused = run(fmt, dict(output=fmt, after_steps=metrics[0]["vm_instructions_charged"]-2))
        desc = paused.metadata["checkpoint"]
        DESCRIPTOR.validate(desc)
        files.append((tmp_path / fmt).stat().st_size)
        assert files[-1] == desc["bytes"]
    assert desc["schema"] == "reasonscript-checkpoint/7.0"
    assert files[2] <= min(files[:2])
    if aliases == 64:
        assert trace[2] * 10 <= trace[1] * 9
        assert files[2] * 4 <= files[1] * 3
    assert run("auto", dict(resume="auto")).metadata == auto.metadata
    for fmt, other in [("auto", "shared"), ("shared", "auto")]:
        assert run(fmt, dict(resume=other)).error_code == "RT-CHECKPOINT-001"


def test_auto_changes_in_same_stream(tmp_path):
    text = """module Adaptive {
 calculation Answer {
  let a = [0]
  let b = a
  let i = 0
  while i < 2 {
   if i == 0 {
    a[0] = 1
   } else {
    a[0] = 2
    a[0] = 3
    a[0] = 4
    a[0] = 5
   }
   i = i + 1
  }
  result = b
 }
}"""
    path = tmp_path / "adaptive.rsn"
    path.write_text(text)
    command = [str(ROOT / "reason"), "run", str(path), "--json", "--trace=delta"]

    def trace(*args):
        return json.loads(subprocess.check_output([*command, *args], cwd=ROOT))["trace"]

    auto = trace("--trace-change-format=auto")
    assert auto == trace("--trace-change-format", "auto")
    assert "compact_changes" in auto[0] and "shared_changes" in auto[1]
    assert list(iter_resolved_state_events(auto)) == trace()
    for event, old in zip(auto, trace("--trace-change-format", "shared"), strict=True):
        assert min(candidates(old), key=size).items() <= event.items()
    for mode in ("off", "full"):
        invalid = run_ir(lower_program(parse(SOURCE)), trace_config=dict(mode=mode, change_format="auto"))
        assert invalid.error_code == "TRACE-DELTA-001"


def test_tuple_validation_and_expansion_budget():
    edit = ["replace", "", 1, 2]

    def shared(*groups):
        return dict(shared_changes=dict(schema="reasonscript-state-changes/2.0", groups=list(groups)))

    group = [["/名", "/a~1b"], [edit]]
    event = shared(group, [None, [edit]])
    restored = expand_state_changes(event)
    assert [e["path"] for e in restored] == ["/名", "/a~1b"] * 2
    assert expand_state_changes(event, max_bytes=size(restored), max_changes=4) == restored
    for opts in [dict(max_changes=3), dict(max_bytes=size(restored)-1)]:
        with pytest.raises(ValueError):
            expand_state_changes(event, **opts)
    for bad in (shared([None, [edit]]), shared([False, [edit]]), shared(["previous", [edit]]),
                shared([group[0], [edit[:3]]]), shared([group[0], []]), shared(group, ["move", "/b", 2, 1]),
                shared(group, edit), dict(compact_changes=[]), dict(compact_changes=[group]),
                dict(compact_changes=[edit]), dict(event, changes=[]), dict(event, compact_changes=[])):
        with pytest.raises(ValueError):
            expand_state_changes(bad)
