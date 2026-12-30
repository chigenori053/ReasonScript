"""Behavioral and deterministic complexity checks on the production Rust VM."""
from copy import deepcopy

import pytest

from frontend.computation_ir import lower_program
from frontend.computation_ir.optimizer import optimize_program
from frontend.computation_ir.rust_bridge import run_ir
from frontend.language_surface import parse


def program(body):
    return lower_program(parse("module Demo {\ncalculation Answer {\n" + body + "\n}\n}"))


def measured(ir, **options):
    result = run_ir(ir, limits={"max_vm_instructions": 1000000}, **options)
    assert result.ok, result.error_message
    return result.calculation_results["Answer"], result.metadata["runtime_metrics"]["vm_instructions_charged"]


def test_lookup_and_update_cost_independent_of_position():
    for n in (8, 256, 1024):
        rows = "\n".join(f"{i}: {i}" for i in range(n))
        costs = []
        for key in (0, n - 1):
            ir = program(f"let m = map {{\n{rows}\n}}\nm[{key}] = 77\nresult = m[{key}]")
            result, cost = measured(ir)
            assert result == 77
            costs.append(cost - n)
        assert costs == [6, 6]


@pytest.mark.parametrize("kind", ["map", "set"])
def test_linear_construction_and_equality(kind):
    costs = []
    for n in (16, 128, 1024):
        rows = [f"{i}: {2*i}" if kind == "map" else str(i) for i in range(n)]
        a, b = "\n".join(rows), "\n".join(reversed(rows))
        ir = program(f"let a = {kind} {{\n{a}\n}}\nlet b = {kind} {{\n{b}\n}}\nresult = a == b")
        result, cost = measured(optimize_program(ir))
        assert result is True
        costs.append(cost - 3*n)
        assert run_ir(ir, limits={"max_vm_instructions": cost-1}).error_code == "RT-BUDGET-001"
    assert len(set(costs)) == 1


SOURCE = """let m = map {
"b": 2
"a": 1
}
let alias = m
let tags = set {
"b"
"a"
}
let total = 0
for row in m {
  alias[row.0] = row.1 + 10
  total = total + row.1
}
print(m)
result = (total, m, tags, alias["a"])"""


@pytest.mark.parametrize("mode", ["full", "delta"])
def test_alias_memory_trace_and_incremental_resume(tmp_path, monkeypatch, mode):
    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    ir = program(SOURCE)

    def execute(memory=1000000, checkpoint=None):
        return run_ir(ir, cwd=tmp_path, trace_enabled=True, trace_config={"mode": mode},
                      limits={"max_managed_bytes": memory, "max_vm_instructions": 10000, "max_output_bytes": 1000000},
                      checkpoint=checkpoint)

    whole = execute()
    assert whole.ok, whole.error_message
    assert whole.calculation_results == {"Answer": [23, [["b", 12], ["a", 11]], ["b", "a"], 11]}
    peak = whole.metadata["runtime_metrics"]["peak_managed_bytes"]
    assert execute(peak).ok
    assert execute(peak-1).error_code == "RT-BUDGET-003"
    first = execute(checkpoint={"output": "base", "after_steps": 8})
    assert first.ok and "checkpoint" in first.metadata
    second = execute(checkpoint={"output": "delta", "resume": "base", "incremental": True, "after_steps": 7})
    assert second.metadata["checkpoint"]["generation"] == 1
    final = execute(checkpoint={"resume": "delta"})
    assert final.calculation_results == whole.calculation_results
    assert final.console_output == whole.console_output
    assert final.metadata == whole.metadata


def test_unmarked_ir_retains_helper_execution():
    ir = program(SOURCE)
    legacy = deepcopy(ir)
    def unmark(node):
        if isinstance(node, dict):
            node.pop("native_collection", None)
            for child in node.values():
                unmark(child)
        elif isinstance(node, list):
            for child in node:
                unmark(child)
    unmark(legacy)
    value, cost = measured(ir)
    reference, old_cost = measured(legacy)
    assert value == reference and cost < old_cost


def test_numeric_key_zero_and_missing_update():
    duplicate = program("let x = -0.0\nlet s = set {\nx\n0.0\n}\nresult = s")
    assert run_ir(duplicate).error_code == "RT-COLLECTION-001"
    assert measured(program("let m = map {\n0.0: 42\n}\nresult = m[-0.0]"))[0] == 42
    missing = program("let m = map {\n10: 3\n}\nm[9] = 0\nresult = m")
    assert run_ir(missing).error_code == "RT-INDEX-002"


def test_ir_cannot_replace_an_indexed_key():
    ir = program('let m = map {\n10: 1\n}\nm[10] = 2\nresult = m')
    update = ir["functions"][0]["blocks"][0]["instructions"][1]
    assert update["op"] == "index_assign"
    update["index"]["value"] = 0
    assert run_ir(ir).error_code == "RT-COLLECTION-002"


def test_typed_input_budget_and_no_helper_frame():
    ir = lower_program(parse("""module Demo {
      pub fn Get(m: map<int, int>) -> int { return m[99] }
    }"""))
    opts = dict(entry="Demo::Get", inputs={"m": [[i, i*2] for i in range(100)]})
    assert run_ir(ir, **opts, limits={"max_vm_instructions": 99}).error_code == "RT-BUDGET-001"
    assert run_ir(ir, **opts, limits={"max_managed_bytes": 10000}).error_code == "RT-BUDGET-003"
    result = run_ir(ir, **opts, limits={"max_call_depth": 1, "max_managed_bytes": 100000})
    assert result.ok, result.error_message
    assert result.metadata["runtime_metrics"]["peak_call_frames"] == 1


EDITS = """let m = map {
"a": 1
"b": 2
"c": 3
}
let alias = m
let s = set {
1
2
3
}
let seen = 0
for key in s {
  set.remove(s, key)
  set.add(s, key + 3)
  seen = seen + key
}
map.remove(m, "a")
alias["b"] = 20
map.insert(alias, "a", 10)
for row in m {
  map.remove(alias, row.0)
  map.insert(alias, row.0, row.1 + 1)
}
result = (seen, s, m, alias["b"])"""


@pytest.mark.parametrize("mode", ["full", "delta"])
def test_structural_edits_resume_and_memory(tmp_path, monkeypatch, mode):
    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    ir = optimize_program(program(EDITS))

    def execute(memory=2000000, checkpoint=None, steps=10000):
        return run_ir(ir, cwd=tmp_path, trace_enabled=True, trace_config={"mode": mode},
                      reason_units="rus_with_state", executable_reason_units="full",
                      limits={"max_managed_bytes": memory, "max_vm_instructions": steps,
                              "max_output_bytes": 2000000}, checkpoint=checkpoint)

    whole = execute()
    assert whole.calculation_results == {"Answer": [6, [4, 5, 6], [["b", 21], ["c", 4], ["a", 11]], 21]}, whole.error_message
    peak = whole.metadata["runtime_metrics"]["peak_managed_bytes"]
    used = whole.metadata["runtime_metrics"]["vm_instructions_charged"]
    assert execute(peak).ok
    assert execute(peak - 1).error_code == "RT-BUDGET-003"
    assert execute(steps=used - 1).error_code == "RT-BUDGET-001"
    first = execute(checkpoint={"output": "before", "after_steps": used // 3})
    assert first.ok and "checkpoint" in first.metadata
    second = execute(checkpoint={"resume": "before", "output": "during", "incremental": True,
                                 "after_steps": used // 3})
    assert second.metadata["checkpoint"]["generation"] == 1
    final = execute(checkpoint={"resume": "during"})
    assert final.ok, final.error_message
    assert final.calculation_results == whole.calculation_results
    assert final.metadata == whole.metadata


def test_collection_edits_skip_suffix_and_release_storage(monkeypatch):
    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    rows = "\n".join(str(i) for i in range(64))

    def cost(expr):
        return measured(program(f"let s = set {{\n{rows}\n}}\nresult = {expr}"))[1]

    assert cost("set.contains(s, 0)") == cost("set.contains(s, 63)") == cost("set.contains(s, 99)")
    assert cost("set.remove(s, 0)") == cost("set.remove(s, 63)")
    ir = program("""let m: map<int, int> = map {
}
let i = 0
while i < 500 {
  map.insert(m, i, i)
  map.remove(m, i)
  i = i + 1
}
result = m.length""")
    result = run_ir(ir, limits={"max_managed_bytes": 4096})
    assert result.calculation_results == {"Answer": 0}, result.error_message


@pytest.mark.parametrize("kind,baseline,percent", [("map", 295320, 70), ("set", 115096, 80)])
def test_collection_peak_and_bulk_delete(kind, baseline, percent):
    # Release 4eaa8704, same 1,024 integer rows and budget settings.
    n = 1024
    rows = "\n".join(f"{i}: {i}" if kind == "map" else str(i) for i in range(n))
    prefix = f"let xs = {kind} {{\n{rows}\n}}\n"

    def execute(body, expected):
        ir = program(prefix + body)
        result = run_ir(ir, limits={"max_managed_bytes": 10000000, "max_vm_instructions": 10000000})
        assert result.calculation_results == {"Answer": expected}, result.error_message
        return result.metadata["runtime_metrics"]

    peak = execute("result = xs.length", n)["peak_managed_bytes"]
    assert peak * 100 <= baseline * percent
    loop = execute("let total = 0\nfor x in xs {\ntotal = total + 1\n}\nresult = total", n)
    assert loop["peak_managed_bytes"] - peak < 1024
    delete = execute(f"let i = 0\nwhile i < {n} {{\n{kind}.remove(xs, i)\ni = i + 1\n}}\nresult = xs.length", 0)
    assert delete["vm_instructions_charged"] * 10 <= 531975
    assert delete["vm_instructions_charged"] <= 11*n


@pytest.mark.parametrize("kind", ["map", "set"])
def test_sparse_rows_snapshot_and_resume_at_each_boundary(tmp_path, monkeypatch, kind):
    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    rows = "\n".join(f"{i}: {i}" if kind == "map" else str(i) for i in range(6))
    key = "x.0" if kind == "map" else "x"
    add = "map.insert(xs, 1, 100)" if kind == "map" else "set.add(xs, 1)"
    ir = program(f"""let xs = {kind} {{
{rows}
}}
let alias = xs
let total = 0
for x in xs {{
  {kind}.remove(alias, 1)
  total = total + {key}
}}
for x in alias {{
  total = total + {key}
}}
{kind}.remove(xs, 0)
{kind}.remove(alias, 4)
{add}
result = (total, xs, {kind}.contains(alias, 4))""")

    def run(checkpoint=None, memory=100000):
        return run_ir(ir, cwd=tmp_path, limits={"max_managed_bytes": memory,
                      "max_vm_instructions": 10000, "max_output_bytes": 1000000},
                      checkpoint=checkpoint)

    whole = run()
    expected = [[2, 2], [3, 3], [5, 5], [1, 100]] if kind == "map" else [2, 3, 5, 1]
    assert whole.calculation_results == {"Answer": [29, expected, False]}
    peak = whole.metadata["runtime_metrics"]["peak_managed_bytes"]
    assert run(memory=peak-1).error_code == "RT-BUDGET-003"
    parent = None
    for i in range(160):
        config = {"output": f"step-{i}", "after_steps": 3}
        if parent:
            config.update(resume=parent, incremental=i % 10 != 0)
        result = run(config, peak)
        assert result.ok, result.error_message
        if "checkpoint" not in result.metadata:
            break
        parent = config["output"]
    assert parent and result.calculation_results == whole.calculation_results
    assert result.metadata == whole.metadata


@pytest.mark.parametrize("mode", ["delta", "sampled", "full", "off"])
def test_collection_trace_storage_and_admission(mode, tmp_path):
    from frontend.computation_ir.rust_bridge import restore_trace_file

    ir = program(EDITS)

    def execute(**config):
        return run_ir(ir, cwd=tmp_path, trace_enabled=True, filesystem_write=True,
                      trace_config={"mode": mode, "checkpoint_interval": 0, **config})

    inline = execute()
    assert inline.ok, inline.error_message
    assert inline.calculation_results["Answer"] == [6, [4, 5, 6], [["b", 21], ["c", 4], ["a", 11]], 21]
    if mode == "off":
        assert not inline.metadata["loop_trace"]
        return
    saved = execute(output="edits.jsonl", format="compact")
    assert saved.ok, saved.error_message
    restored = restore_trace_file(tmp_path / "edits.jsonl", saved.metadata)
    assert restored["loop_trace"] == inline.metadata["loop_trace"]
    size = inline.metadata["runtime_metrics"]["trace_bytes"]
    assert execute(max_bytes=size).metadata["loop_trace"] == restored["loop_trace"]
    limited = execute(max_bytes=size - 1)
    assert limited.ok and limited.calculation_results == inline.calculation_results
    assert [d["code"] for d in limited.metadata["trace_diagnostics"]] == ["TRACE-BUDGET-001"]


@pytest.mark.parametrize("mode", ["delta", "sampled"])
def test_keyed_hash_incremental_resume_storage_and_limits(tmp_path, monkeypatch, mode):
    from frontend.computation_ir.rust_bridge import restore_trace_file
    from computation_ir_tests.test_relation_state_runtime import verify_trace

    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    ir = program(EDITS)

    def execute(cp=None, memory=1000000, **options):
        config = {"mode": mode, "state_hash": "keyed", "checkpoint_interval": 2, **options}
        return run_ir(ir, cwd=tmp_path, trace_enabled=True, trace_config=config,
                      limits={"max_managed_bytes": memory, "max_vm_instructions": 10000,
                              "max_output_bytes": 1000000}, checkpoint=cp)

    whole = execute()
    assert whole.ok, whole.error_message
    events = whole.metadata["loop_trace"]
    verify_trace(events, keyed=True)
    positional = execute(state_hash="positional")
    assert positional.calculation_results == whole.calculation_results
    assert [e["changes"] for e in positional.metadata["loop_trace"]] == [e["changes"] for e in events]
    metrics = whole.metadata["runtime_metrics"]
    assert metrics["vm_instructions_charged"] == positional.metadata["runtime_metrics"]["vm_instructions_charged"]
    peak = metrics["peak_managed_bytes"]
    assert execute(memory=peak).ok
    assert execute(memory=peak - 1).error_code == "RT-BUDGET-003"
    assert execute(max_bytes=metrics["trace_bytes"]).metadata["loop_trace"] == events
    assert execute(max_bytes=metrics["trace_bytes"] - 1).metadata["trace_diagnostics"][0]["code"] == "TRACE-BUDGET-001"
    saved = execute(output="events", format="compact", scope="all")
    assert saved.ok, saved.error_message
    assert restore_trace_file(tmp_path / "events", saved.metadata)["loop_trace"] == events
    step = metrics["vm_instructions_charged"] // 3
    assert execute({"output": "base", "after_steps": step}).ok
    assert execute({"resume": "base"}, state_hash="positional").error_code == "RT-CHECKPOINT-001"
    delta = execute({"resume": "base", "output": "delta", "incremental": True, "after_steps": step})
    assert delta.metadata["checkpoint"]["generation"] == 1
    final = execute({"resume": "delta"})
    assert final.calculation_results == whole.calculation_results
    assert final.metadata == whole.metadata


@pytest.mark.parametrize("keyed", [False, True])
def test_sparse_trace_nested_aliases_and_dense_resume(tmp_path, monkeypatch, keyed):
    from computation_ir_tests.test_relation_state_runtime import verify_trace
    from frontend.computation_ir.rust_bridge import restore_trace_file

    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    rows = "\n".join(f"{i}: shared" for i in range(16))
    items = "\n".join(str(i) for i in range(12))
    ir = program(f"""let shared = set {{
{items}
}}
let m = map {{
{rows}
}}
let wrapper = [m]
map.remove(m, 2)
let late = m
let i = 0
while i < 9 {{
  map.remove(late, i)
  set.remove(shared, i)
  i = i + 1
}}
map.insert(m, 2, shared)
set.add(shared, 42)
result = m""")

    def run(root, checkpoint=None, memory=4000000, output=None):
        config = {"mode": "delta", "state_hash": "keyed" if keyed else "positional",
                  "checkpoint_interval": 3}
        if output:
            config.update(output=output, format="compact")
        return run_ir(ir, cwd=root, trace_enabled=True, trace_config=config,
                      limits={"max_managed_bytes": memory, "max_output_bytes": 4000000,
                              "max_vm_instructions": 100000}, checkpoint=checkpoint)

    whole = run(tmp_path)
    expected = [[i, [9, 10, 11, 42]] for i in [*range(9, 16), 2]]
    assert whole.calculation_results == {"Answer": expected}, whole.error_message
    events = whole.metadata["loop_trace"]
    state, = verify_trace(events, keyed).values()
    assert state["m"] == state["late"] == state["wrapper"][0] == expected
    # Aliases on either side of the decimal digit boundary retain wire order.
    for event in events:
        paths = [c["path"] for c in event["changes"]
                 if c["path"].startswith("/m/") and c["path"].endswith("/1/0")]
        assert paths == sorted(paths)
    metrics = whole.metadata["runtime_metrics"]
    peak = metrics["peak_managed_bytes"]
    assert run(tmp_path, memory=peak - 1).error_code == "RT-BUDGET-003"
    step = metrics["vm_instructions_charged"] // 4
    assert run(tmp_path, {"after_steps": step, "output": "base"}, peak).ok
    second = run(tmp_path, {"after_steps": step, "output": "next", "resume": "base",
                            "incremental": True}, peak)
    assert second.metadata["checkpoint"]["generation"] == 1
    resumed = run(tmp_path, {"resume": "next"}, peak)
    assert resumed.metadata == whole.metadata
    external = run(tmp_path, output="history.jsonl")
    restored = restore_trace_file(tmp_path / "history.jsonl", external.metadata)
    assert restored["loop_trace"] == events


@pytest.mark.parametrize("kind,baseline", [("map", 332506), ("set", 132592)])
def test_shared_trace_alias_overhead(kind, baseline):
    # A zero-trip loop enables state tracking without retaining any events.
    rows = "\n".join(f"{i}: {i}" if kind == "map" else str(i) for i in range(1024))
    aliases = "\n".join(f"let a{i} = xs" for i in range(32))
    ir = program(f"""let xs = {kind} {{
{rows}
}}
{aliases}
let j = 0
while j < 0 {{
  j = j + 1
}}
result = xs.length""")

    def execute(enabled, memory=10000000):
        return run_ir(ir, trace_enabled=enabled, limits={"max_managed_bytes": memory})

    plain, traced = execute(False), execute(True)
    assert traced.calculation_results == plain.calculation_results == {"Answer": 1024}
    assert not traced.metadata["loop_trace"]
    peak = traced.metadata["runtime_metrics"]["peak_managed_bytes"]
    overhead = peak - plain.metadata["runtime_metrics"]["peak_managed_bytes"]
    assert 0 < overhead * 10 <= baseline  # Phase 15 release 2c73d27c.
    assert execute(True, peak).ok
    assert execute(True, peak - 1).error_code == "RT-BUDGET-003"


@pytest.mark.parametrize("keyed", [False, True])
def test_shared_trace_rebinding_isolation_and_repeated_paths(tmp_path, monkeypatch, keyed):
    from computation_ir_tests.test_relation_state_runtime import verify_trace
    from frontend.computation_ir.rust_bridge import restore_trace_file

    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    ir = program("""let original = map {
1: 10
2: 20
3: 30
4: 40
}
let other = map {
1: 10
2: 20
3: 30
4: 40
}
let keep = original
let pair = [original, original]
let i = 0
while i < 2 {
  original = other
  map.remove(keep, i + 1)
  keep[4] = keep[4] + 1
  map.insert(keep, i + 5, i)
  original[1] = 15
  i = i + 1
}
pair[0] = other
map.remove(other, 3)
keep[4] = 99
result = (original, keep, pair)""")

    def execute(checkpoint=None, **opts):
        return run_ir(ir, cwd=tmp_path, trace_enabled=True, checkpoint=checkpoint,
                      trace_config={"state_hash": "keyed" if keyed else "positional",
                                    "checkpoint_interval": 0, **opts},
                      limits={"max_managed_bytes": 1000000, "max_vm_instructions": 10000,
                              "max_output_bytes": 1000000})

    whole = execute()
    left = [[1, 15], [2, 20], [4, 40]]
    right = [[3, 30], [4, 99], [5, 0], [6, 1]]
    assert whole.calculation_results == {"Answer": [left, right, [left, right]]}, whole.error_message
    events = whole.metadata["loop_trace"]
    state, = verify_trace(events, keyed).values()
    assert state["original"] == state["other"] == left
    assert state["keep"] == right and state["pair"] == [left, right]
    size = whole.metadata["runtime_metrics"]["trace_bytes"]
    assert execute(max_bytes=size).metadata["loop_trace"] == events
    assert execute(max_bytes=size-1).metadata["trace_diagnostics"][0]["code"] == "TRACE-BUDGET-001"
    external = execute(output="shared.jsonl", format="compact")
    assert restore_trace_file(tmp_path / "shared.jsonl", external.metadata)["loop_trace"] == events
    step = whole.metadata["runtime_metrics"]["vm_instructions_charged"] // 3
    assert execute({"output": "base", "after_steps": step}).ok
    assert execute({"output": "next", "resume": "base", "after_steps": step, "incremental": True}).ok
    resumed = execute({"resume": "next"})
    assert resumed.metadata == whole.metadata
