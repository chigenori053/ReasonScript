"""Shared deltas preserve the complete ordered edit stream and trace budgets."""
import json
import subprocess

import pytest

from computation_ir_tests.test_native_collections import program
from computation_ir_tests.test_relation_state_runtime import verify_trace
from computation_ir_tests.test_shared_trace_checkpoint import (
    DESCRIPTOR, LIMITS, ROOT, SCHEMA, SOURCE, expanded,
)
from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import (
    expand_state_changes, iter_resolved_state_events, restore_trace_file, run_ir,
)
from frontend.language_surface import parse


def source(kind, alias_count=64):
    rows = "\n".join(f"{i}: {i}" if kind == "map" else str(i) for i in range(128))
    aliases = "\n".join(f"let a{i} = xs" for i in range(alias_count))
    add = "map.insert(xs, i + 128, i)" if kind == "map" else "set.add(xs, i + 128)"
    return program(f"""let xs = {kind} {{
{rows}
}}
{aliases}
let i = 0
while i < 64 {{
{kind}.remove(xs, i)
{add}
i = i + 1
}}
result = xs.length""")


@pytest.mark.parametrize("kind", ["map", "set"])
def test_alias_cost_and_resume(tmp_path, kind):
    ir = source(kind)

    def run(fmt, cp=None):
        return run_ir(ir, cwd=tmp_path, trace_enabled=True, limits=LIMITS, checkpoint=cp,
                      trace_config=dict(change_format=fmt, checkpoint_format="row-delta",
                                        checkpoint_interval=0, state_hash="keyed"))

    regular, shared = run("expanded"), run("shared")
    assert shared.calculation_results == regular.calculation_results == {"Answer": 128}
    events = shared.metadata["loop_trace"]
    assert len(events) == 64
    assert list(iter_resolved_state_events(events)) == list(iter_resolved_state_events(regular.metadata["loop_trace"]))
    for event in events:
        SCHEMA.validate(event)
        remove, add, scalar = event["shared_changes"]["groups"]
        assert len(remove["paths"]) == 65
        assert add["paths"] == "previous"
        assert len(remove["edits"]) == len(add["edits"]) == (3 if kind == "map" else 1)
        assert scalar["path"] == "/i"
    metrics, base = (r.metadata["runtime_metrics"] for r in (shared, regular))
    assert metrics["trace_bytes"] * 10 <= base["trace_bytes"] * 3
    assert metrics["peak_managed_bytes"] < base["peak_managed_bytes"]
    assert metrics["vm_instructions_charged"] == base["vm_instructions_charged"]
    for fmt, version in [("expanded", 5), ("shared", 6)]:
        pause = run(fmt, dict(output=fmt, after_steps=metrics["vm_instructions_charged"] - 2))
        desc = pause.metadata["checkpoint"]
        DESCRIPTOR.validate(desc)
        assert desc["schema"] == f"reasonscript-checkpoint/{version}.0"
        assert desc["bytes"] == (tmp_path / fmt).stat().st_size
    assert (tmp_path / "shared").stat().st_size * 100 <= (tmp_path / "expanded").stat().st_size * 35
    assert run("shared", dict(resume="shared")).metadata == shared.metadata
    for fmt, other in [("expanded", "shared"), ("shared", "expanded")]:
        assert run(fmt, dict(resume=other)).error_code == "RT-CHECKPOINT-001"


@pytest.mark.parametrize("fmt", ["dense", "shared", "incremental", "row-delta"])
@pytest.mark.parametrize("keyed", [True, False])
@pytest.mark.parametrize("change_format", ["shared", "auto", "dictionary"])
def test_nested_aliases_and_suspended_frames(tmp_path, monkeypatch, fmt, keyed, change_format):
    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    ir = lower_program(parse(SOURCE))

    def run(cp=None, limits=LIMITS, **options):
        config = dict(change_format=change_format, checkpoint_format=fmt, checkpoint_interval=1,
                      state_hash="keyed" if keyed else "positional")
        return run_ir(ir, cwd=tmp_path, trace_enabled=True, limits=limits, checkpoint=cp,
                      trace_config={**config, **options})

    baseline = run(change_format="expanded", checkpoint_format="dense")
    whole = run()
    assert whole.ok, whole.error_message
    events = whole.metadata["loop_trace"]
    assert any("shared_changes" in e for e in events)
    for event in events:
        SCHEMA.validate(event)
    resolved = expanded(iter_resolved_state_events(events))
    assert resolved == baseline.metadata["loop_trace"]
    verify_trace(resolved, keyed)
    assert whole.calculation_results == baseline.calculation_results
    metrics = whole.metadata["runtime_metrics"]
    assert run(max_bytes=metrics["trace_bytes"]).metadata == whole.metadata
    suppressed = run(max_bytes=metrics["trace_bytes"] - 1)
    assert suppressed.metadata["trace_diagnostics"][0]["code"] == "TRACE-BUDGET-001"
    assert suppressed.calculation_results == whole.calculation_results
    peak = metrics["peak_managed_bytes"]
    assert run(limits={**LIMITS, "max_managed_bytes": peak}).ok
    assert run(limits={**LIMITS, "max_managed_bytes": peak-1}).error_code == "RT-BUDGET-003"
    previous = None
    depth = 0
    for i in range(100):
        cp = dict(output=f"p{i}", after_steps=5)
        if previous:
            cp.update(resume=previous, incremental=i % 15 != 0)
        sliced = run(cp)
        assert sliced.ok, sliced.error_message
        if "checkpoint" not in sliced.metadata:
            break
        depth = max(depth, sliced.metadata["checkpoint"]["frames"])
        previous = cp["output"]
    assert depth >= 2
    assert sliced.metadata == whole.metadata
    assert sliced.calculation_results == whole.calculation_results


@pytest.mark.parametrize("mode", ["delta", "sampled"])
@pytest.mark.parametrize("change_format", ["shared", "auto", "dictionary"])
def test_streamed_mutations_and_rebinding(tmp_path, mode, change_format):
    ir = program("""let m = map {
1: 1
2: 2
}
let a = m
let pair = [a, m]
let other = map {
1: 1
2: 2
}
let i = 0
while i < 310 {
  a[1] = i
  m[2] = i + 1
  pair[0] = other
  a[2] = i + 2
  pair[0] = m
  i = i + 1
}
m[1] = 99
result = pair""")

    def run(cp=None, **config):
        trace = dict(mode=mode, checkpoint_format="row-delta", change_format=change_format, checkpoint_interval=3)
        result = run_ir(ir, cwd=tmp_path, limits=LIMITS, trace_enabled=True,
                        checkpoint=cp, trace_config={**trace, **config})
        assert result.ok, result.error_message
        return result

    whole = run()
    events = whole.metadata["loop_trace"]
    assert events[-1]["operation"] == "state_finalize"
    assert "shared_changes" in events[-1] or (change_format == "auto" and "compact_changes" in events[-1])
    expected = run(change_format="expanded").metadata["loop_trace"]
    assert expand_state_changes(events[-1]) == expected[-1]["changes"]
    assert list(iter_resolved_state_events(events)) == list(iter_resolved_state_events(expected))
    steps = whole.metadata["runtime_metrics"]["vm_instructions_charged"] // 3
    if change_format in ("auto", "dictionary"):
        run(dict(output="inline", after_steps=steps * 2))
        assert run(dict(resume="inline")).metadata == whole.metadata
    stream = dict(output="history", scope="all", format="compact")
    run(dict(output="first", after_steps=steps), **stream)
    run(dict(output="second", resume="first", incremental=True, after_steps=steps), **stream)
    final = run(dict(resume="second"), **stream)
    assert restore_trace_file(tmp_path / "history", final.metadata)["loop_trace"] == events
    run(**{**stream, "output": "full"})
    assert (tmp_path / "history").read_bytes() == (tmp_path / "full").read_bytes()


def test_reader_order_limits_and_invalid_groups():
    edit = dict(operation="add", path="/a~1b~0", old=None, new=[])
    group = dict(paths=["/α", "/b"], edits=[edit])
    again = dict(paths="previous", edits=[dict(edit, path="")])

    def event(*groups):
        return {"shared_changes": dict(schema="reasonscript-state-changes/1.0", groups=list(groups))}

    raw = event(group, edit, again)
    result = expand_state_changes(raw)
    assert [e["path"] for e in result] == ["/α/a~1b~0", "/b/a~1b~0", "/a~1b~0", "/α", "/b"]
    size = len(json.dumps(result, ensure_ascii=False, separators=(",", ":")).encode())
    assert expand_state_changes(raw, max_bytes=size, max_changes=5) == result
    assert expand_state_changes({"changes": result}) == result
    result[0]["new"].append(1)
    assert not edit["new"] and not result[1]["new"]
    for limits in (dict(max_changes=4), dict(max_bytes=size-1), dict(max_changes=True)):
        with pytest.raises(ValueError):
            list(iter_resolved_state_events([raw], max_changes=limits.get("max_changes", 5),
                                            max_change_bytes=limits.get("max_bytes", size)))
    for bad in (event(), event(again), event(edit), dict(raw, changes=[]),
                event(dict(group, paths=["/a", "/a"])), event(dict(group, paths=["/a", "/~2"])),
                event(dict(group, edits=[])), event(dict(group, edits=[dict(edit, operation="move")])),
                event(dict(group, edits=[dict(edit, path="bad")]))):
        with pytest.raises(ValueError):
            expand_state_changes(bad)


def test_change_format_cli_and_invalid_requests(tmp_path):
    path = tmp_path / "aliases.rsn"
    path.write_text(SOURCE)
    command = [str(ROOT / "reason"), "run", str(path), "--trace=delta", "--json"]
    original = json.loads(subprocess.check_output(command, cwd=ROOT))["trace"]
    for args in (["--trace-change-format=shared"], ["--trace-change-format", "shared"]):
        trace = json.loads(subprocess.check_output([*command, *args], cwd=ROOT))["trace"]
        assert any("shared_changes" in e for e in trace)
        assert list(iter_resolved_state_events(trace)) == original
    assert subprocess.run([*command, "--trace-change-format=unknown"], cwd=ROOT).returncode != 0
    for mode, fmt in (("full", "shared"), ("off", "shared"), ("delta", 1), ("sampled", "bogus")):
        r = run_ir(lower_program(parse(SOURCE)), trace_config=dict(mode=mode, change_format=fmt))
        assert r.error_code == "TRACE-DELTA-001"
