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
