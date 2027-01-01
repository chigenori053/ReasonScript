"""Event-local path lists shared across nonconsecutive map and set edits."""
import json
import subprocess

import pytest
from jsonschema import Draft202012Validator

from computation_ir_tests.test_native_collections import program
from computation_ir_tests.test_relation_state_runtime import verify_trace
from computation_ir_tests.test_shared_trace_checkpoint import DESCRIPTOR, LIMITS, ROOT, SCHEMA, expanded
from frontend.computation_ir.rust_bridge import expand_state_changes, iter_resolved_state_events, run_ir


def alternating(count):
    maps = "\n".join(f"let m{k} = map {{\n7: -1\n}}\nlet a{k} = m{k}" for k in range(count))
    writes = "\n".join(f"m{k % count}[7] = i + {k}" for k in range(3 * count))
    return f"""{maps}
let i = 0
while i < 3 {{
{writes}
i = i + 1
}}
result = m0[7]"""


@pytest.mark.parametrize("count", [2, 4, 5])
@pytest.mark.parametrize("keyed", [False, True])
def test_dictionary_eviction_and_resume(tmp_path, monkeypatch, count, keyed):
    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    ir = program(alternating(count))

    def run(fmt="dictionary", cp=None, **config):
        return run_ir(ir, cwd=tmp_path, limits=LIMITS, trace_enabled=True, checkpoint=cp,
                      trace_config=dict(mode="delta", change_format=fmt, checkpoint_format="row-delta",
                                        checkpoint_interval=2, state_hash="keyed" if keyed else "positional",
                                        **config))

    whole = run()
    assert whole.ok, whole.error_message
    events = whole.metadata["loop_trace"]
    assert len(events) == 3
    for event in events:
        SCHEMA.validate(event)
        shared = event["shared_changes"]
        assert shared["schema"] == "reasonscript-state-changes/3.0"
        for i, group in enumerate(shared["groups"][:-1]):
            k = i % count
            expected = [f"/a{k}", f"/m{k}"] if i < count or k >= 4 else k
            assert group["paths"] == expected

    resolved = expanded(iter_resolved_state_events(events))
    assert resolved == expanded(iter_resolved_state_events(run("expanded").metadata["loop_trace"]))
    verify_trace(resolved, keyed)
    metrics = whole.metadata["runtime_metrics"]
    assert run(max_bytes=metrics["trace_bytes"]).metadata == whole.metadata
    assert run(max_bytes=metrics["trace_bytes"] - 1).metadata["trace_diagnostics"][0]["code"] == "TRACE-BUDGET-001"
    # Pause with references pending. After restore the LRU starts cold.
    pause = run(cp=dict(output="pause", after_steps=metrics["vm_instructions_charged"] - 8))
    descriptor = pause.metadata["checkpoint"]
    DESCRIPTOR.validate(descriptor)
    assert descriptor["schema"] == "reasonscript-checkpoint/8.0"
    assert run(cp=dict(resume="pause")).metadata == whole.metadata
    assert run("shared", dict(resume="pause")).error_code == "RT-CHECKPOINT-001"


def test_dictionary_cli_and_sets(tmp_path):
    source = tmp_path / "sets.rsn"
    source.write_text("""module Demo {
calculation Answer {
let s = set {
0
}
let a = s
let t = set {
0
}
let b = t
let i = 1
while i < 3 {
  set.add(a, i)
  set.add(b, i)
  set.remove(s, i - 1)
  set.remove(t, i - 1)
  i = i + 1
}
result = s.length
}
}""")
    cmd = [str(ROOT / "reason"), "run", str(source), "--trace=delta", "--json"]

    def trace(*args):
        return json.loads(subprocess.check_output([*cmd, *args], cwd=ROOT))["trace"]

    events = trace("--trace-change-format=dictionary")
    assert events == trace("--trace-change-format", "dictionary")
    assert list(iter_resolved_state_events(events)) == trace()
    assert [g["paths"] for g in events[0]["shared_changes"]["groups"][2:4]] == [0, 1]


@pytest.mark.parametrize("mode", ["delta", "sampled", "off", "full"])
def test_dictionary_trace_request(mode):
    request = json.loads((ROOT / "schemas/runtime_request.schema.json").read_text())
    validator = Draft202012Validator(request["properties"]["context"]["properties"]["trace"])
    config = dict(enabled=True, mode=mode, change_format="dictionary")
    valid = mode in ("delta", "sampled")
    assert validator.is_valid(config) == valid
    result = run_ir(program(alternating(2)), trace_enabled=True, trace_config=config)
    assert result.ok == valid
    if not valid:
        assert result.error_code == "TRACE-DELTA-001"


def test_dictionary_reader_bounds_and_scope():
    def event(*lists):
        edit = dict(operation="replace", path="/0", old=1, new=2)
        return {"shared_changes": dict(schema="reasonscript-state-changes/3.0",
                                       groups=[dict(paths=p, edits=[edit]) for p in lists])}

    a, b = ["/a~0", "/b"], ["/c", "/d"]
    raw = event(a, b, 0, 1)
    edits = expand_state_changes(raw)
    assert [e["path"] for e in edits] == ["/a~0/0", "/b/0", "/c/0", "/d/0"] * 2
    size = len(json.dumps(edits, separators=(",", ":")).encode())
    assert expand_state_changes(raw, max_changes=8, max_bytes=size) == edits
    for kwargs in [dict(max_changes=7), dict(max_bytes=size-1)]:
        with pytest.raises(ValueError):
            expand_state_changes(raw, **kwargs)
    with pytest.raises(ValueError):
        expand_state_changes(event(0))
    for bad in [-1, 1, 4, False, True, 0.0, "previous", None]:
        with pytest.raises(ValueError):
            expand_state_changes(event(a, bad))
    large = [f"/x{i}" for i in range(2049)]
    assert expand_state_changes(event(large, a, 0))[-2:] == edits[:2]
