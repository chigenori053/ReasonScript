"""Check mixed direct and array paths against independent state replay."""
import pytest

from computation_ir_tests.test_native_collections import program
from computation_ir_tests.test_relation_state_runtime import verify_trace
from computation_ir_tests.test_shared_trace_checkpoint import LIMITS, expanded
from frontend.computation_ir.rust_bridge import iter_resolved_state_events, restore_trace_file, run_ir


@pytest.mark.parametrize("keyed", [True, False])
def test_mixed_alias_hashes_across_compaction_and_resume(tmp_path, monkeypatch, keyed):
    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    aliases = "\n".join(f"let a{i} = m" for i in range(12))
    ir = program(f"""let m = map {{
0: 0
1: 1
2: 2
}}
{aliases}
let pair = [m, m]
let other = map {{
0: 0
}}
let i = 0
while i < 8 {{
  pair[0] = other
  map.remove(a1, i)
  map.insert(m, i + 3, i)
  pair[0] = m
  a2[i + 3] = i + 1
  i = i + 1
}}
result = m.length""")

    def run(cp=None, limits=LIMITS, **options):
        config = dict(mode="delta", checkpoint_format="row-delta", change_format="auto",
                      checkpoint_interval=3, state_hash="keyed" if keyed else "positional")
        return run_ir(ir, cwd=tmp_path, trace_enabled=True, limits=limits, checkpoint=cp,
                      trace_config={**config, **options})

    whole = run()
    assert whole.ok, whole.error_message
    assert whole.calculation_results == {"Answer": 3}
    events = whole.metadata["loop_trace"]
    assert len(events) == 8
    verify_trace(expanded(iter_resolved_state_events(events)), keyed)
    metrics = whole.metadata["runtime_metrics"]
    peak = metrics["peak_managed_bytes"]
    assert run(limits={**LIMITS, "max_managed_bytes": peak}).ok
    assert run(limits={**LIMITS, "max_managed_bytes": peak - 1}).error_code == "RT-BUDGET-003"
    steps = metrics["vm_instructions_charged"] // 3
    stream = dict(output="history", scope="all", format="compact")
    assert run(dict(output="first", after_steps=steps), **stream).ok
    assert run(dict(output="second", resume="first", incremental=True, after_steps=steps), **stream).ok
    resumed = run(dict(resume="second"), **stream)
    assert resumed.calculation_results == whole.calculation_results
    assert restore_trace_file(tmp_path / "history", resumed.metadata)["loop_trace"] == events


@pytest.mark.parametrize("keyed", [True, False])
def test_same_alias_count_with_different_paths(tmp_path, keyed):
    aliases = "\n".join(f"let a{i} = m" for i in range(130))
    ir = program(f"""let m = map {{
0: 0
}}
let other = map {{
0: 0
}}
{aliases}
let z = other
let i = 0
while i < 3 {{
  m[0] = 1
  a0 = other
  z = m
  m[0] = 0
  z = other
  a0 = m
  i = i + 1
}}
result = m[0]""")
    result = run_ir(ir, cwd=tmp_path, limits=LIMITS, trace_enabled=True,
                    trace_config=dict(mode="delta", change_format="shared",
                                      state_hash="keyed" if keyed else "positional"))
    assert result.ok, result.error_message
    events = result.metadata["loop_trace"]
    assert len(events) == 3
    verify_trace(expanded(iter_resolved_state_events(events)), keyed)


@pytest.mark.parametrize("keyed", [True, False])
@pytest.mark.parametrize("change_format", ["shared", "dictionary"])
def test_cached_nested_paths_follow_parent_row_moves(tmp_path, monkeypatch, keyed, change_format):
    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    ir = program("""let child = map {
7: 0
}
let other = map {
7: 0
}
let parent = map {
0: other
1: other
2: child
3: other
}
let alias = parent
let i = 0
while i < 3 {
  child[7] = i + 1
  child[7] = i + 2
  if i < 2 {
    map.remove(parent, i)
  }
  child[7] = i + 3
  child[7] = i + 4
  i = i + 1
}
result = alias[2][7]""")

    def run(fmt, checkpoint=None):
        config = dict(mode="delta", change_format=fmt, checkpoint_interval=2,
                      state_hash="keyed" if keyed else "positional")
        result = run_ir(ir, cwd=tmp_path, trace_enabled=True, limits=LIMITS,
                        checkpoint=checkpoint, trace_config=config)
        assert result.ok, result.error_message
        return result

    dense = run("expanded")
    assert dense.calculation_results == {"Answer": 6}
    expected = dense.metadata["loop_trace"]
    verify_trace(expected, keyed)
    shared = run(change_format)
    events = shared.metadata["loop_trace"]
    assert list(iter_resolved_state_events(events)) == expected
    steps = shared.metadata["runtime_metrics"]["vm_instructions_charged"] // 2
    run(change_format, dict(output="pause", after_steps=steps))
    assert run(change_format, dict(resume="pause")).metadata["loop_trace"] == events


@pytest.mark.parametrize("keyed", [False, True])
def test_row_switches_reuse_collection_paths_across_sparse_slots(tmp_path, monkeypatch, keyed):
    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    # The last batch has one direct alias. The ordinary array also forces
    # before/after subtree hashing in keyed mode.
    aliases = "\n".join(f"let a{i} = m" for i in range(128))
    ir = program(f"""let m = map {{
"first": 0
"discard": 1
"a~/b": 2
"last": 3
}}
{aliases}
let z = [m]
let i = 0
while i < 3 {{
  m["first"] = i + 10
  a1["last"] = i + 20
  if i == 0 {{
    map.remove(m, "discard")
  }}
  m["a~/b"] = i + 30
  a2["last"] = i + 40
  i = i + 1
}}
result = m["last"]""")

    def run(fmt, cp=None, **options):
        config = dict(mode="delta", state_hash="keyed" if keyed else "positional",
                      change_format=fmt, checkpoint_format="row-delta", checkpoint_interval=2)
        result = run_ir(ir, cwd=tmp_path, trace_enabled=True, limits=LIMITS,
                        checkpoint=cp, trace_config={**config, **options})
        assert result.ok, result.error_message
        return result

    expected = expanded(iter_resolved_state_events(run("expanded").metadata["loop_trace"]))
    verify_trace(expected, keyed)
    for fmt in ("shared", "auto"):
        whole = run(fmt)
        assert whole.calculation_results == {"Answer": 42}
        events = whole.metadata["loop_trace"]
        assert expanded(iter_resolved_state_events(events)) == expected
        if fmt == "shared":
            groups = events[0]["shared_changes"]["groups"]
            assert groups[0]["paths"][0] == "/a0"
            assert all(group["paths"] == "previous" for group in groups[1:5])
            assert [group["edits"][0]["path"] for group in groups[:5]] == [
                "/0/1", "/3/1", "/1/1", "/1/1", "/2/1"]
        metrics = whole.metadata["runtime_metrics"]
        assert run(fmt, max_bytes=metrics["trace_bytes"]).metadata == whole.metadata
        limited = run(fmt, max_bytes=metrics["trace_bytes"] - 1)
        assert limited.metadata["trace_diagnostics"][0]["code"] == "TRACE-BUDGET-001"
        pause = run(fmt, dict(output=fmt, after_steps=metrics["vm_instructions_charged"] - 8))
        assert "checkpoint" in pause.metadata
        assert run(fmt, dict(resume=fmt)).metadata == whole.metadata
