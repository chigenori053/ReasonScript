"""Production host trace storage, wire compatibility and budget boundaries."""
import json
from pathlib import Path
import subprocess

import pytest
from jsonschema import Draft202012Validator

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import find_binary, inflate_trace_metadata
from frontend.language_surface import parse

HOST = find_binary()
pytestmark = pytest.mark.skipif(HOST is None, reason="native host not built")
SCHEMAS = Path(__file__).resolve().parents[1] / "schemas"
REQUEST, RESULT = [Draft202012Validator(json.loads((SCHEMAS / f"runtime_{name}.schema.json").read_text()))
                   for name in ("request", "result")]


def request(n=5, value="x" * 2048, mode="delta"):
    program = lower_program(parse(f'''module Audit {{
 calculation A {{
  let i = 0
  while i < {n} {{
    reasoning.event("HYPOTHESIS_VERIFIED", i, "{value}")
    i = i + 1
  }}
  result = i
 }}
}}'''))
    return dict(schema="reasonscript-runtime-request/1.0", request_id="audit",
                operation="execute", program=program,
                context=dict(resource_root=".", capabilities={}, limits={"max_output_bytes": 10000000},
                             trace={"enabled": True, "mode": mode}, reason_units="rus_with_state",
                             executable_reason_units="full", numeric_mode="compat-reference"))


@pytest.fixture
def exchange():
    with subprocess.Popen([HOST, "--serve"], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as host:
        def send(req):
            host.stdin.write(json.dumps(req).encode() + b"\n")
            host.stdin.flush()
            data = host.stdout.readline().rstrip(b"\n")
            payload = json.loads(data)
            RESULT.validate(payload)
            return data, payload
        yield send
        host.stdin.close()


@pytest.mark.parametrize("mode,n", [("full", 5), ("delta", 15), ("sampled", 350), ("off", 3)])
def test_round_trip_and_provenance(exchange, mode, n):
    req = request(n, mode=mode)
    original, legacy = exchange(req)
    assert legacy["ok"] and "trace_storage" not in legacy["metadata"]
    req["context"]["trace"]["format"] = "legacy"
    assert exchange(req)[0] == original
    req["context"]["trace"]["format"] = "compact"
    REQUEST.validate(req)
    data, compact = exchange(req)
    meta = compact["metadata"]
    assert meta["trace"] == []
    assert meta["trace_storage"]["values"] == ["x" * 2048]
    assert len(data) < len(original) * 0.65
    assert inflate_trace_metadata(meta) == legacy["metadata"]
    for section in ("reason_structure_trace", "reason_unit_trace"):
        rows = meta[section]["evidence"]
        assert len(rows) == len({e["id"] for e in rows}) == len({e["source_ru"] for e in rows}) == n
        assert all(e["value"] == 0 for e in rows)
    if mode == "sampled":
        ids = [event["event_id"] for event in meta["loop_trace"]]
        assert ids == sorted(set(ids))
        assert 100 in ids and 101 not in ids and 200 in ids and 300 in ids


def test_worker_limits_and_isolation(exchange):
    req = request()
    ctx = req["context"]
    ctx["trace"].update(format="compact", max_bytes=0)
    ctx["limits"]["max_managed_bytes"] = 10000000
    baseline, result = exchange(req)
    meta = result["metadata"]
    assert meta["trace_diagnostics"][0]["code"] == "TRACE-BUDGET-001"
    assert meta["trace_storage"]["semantic_indices"] == []
    peak = meta["runtime_metrics"]["peak_managed_bytes"]
    ctx["limits"].update(max_managed_bytes=peak, max_output_bytes=len(baseline))
    assert exchange(req)[0] == baseline
    for key, code in [("max_output_bytes", "RT-BUDGET-002"), ("max_managed_bytes", "RT-BUDGET-003")]:
        ctx["limits"][key] -= 1
        _, failure = exchange(req)
        assert failure["calculation_results"] is None and failure["diagnostics"][0]["code"] == code
        ctx["limits"][key] += 1
    req = request(1, "別")
    req["context"]["trace"]["format"] = "compact"
    _, result = exchange(req)
    meta = result["metadata"]
    assert meta["trace_storage"]["values"] == ["別"]
    meta["reasoning_trace"][0]["evidence"] = -1
    with pytest.raises(ValueError):
        inflate_trace_metadata(meta)
    req["context"]["trace"]["format"] = "unknown"
    assert not REQUEST.is_valid(req)
    assert exchange(req)[1]["diagnostics"][0]["code"] == "RTH-PROTO-004"
