"""Disk-backed causal evaluation through the production VM."""
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import random
import subprocess
import time

import pytest
from jsonschema import Draft202012Validator

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import find_binary, restore_trace_file, run_ir
from frontend.language_surface import parse
from toolchain.resident import Worker

ROOT = Path(__file__).resolve().parents[1]
pytestmark = pytest.mark.skipif(find_binary() is None, reason="native host not built")
SCHEMA = json.loads((ROOT / "schemas/runtime_request.schema.json").read_text())
TRACE = Draft202012Validator(SCHEMA["properties"]["context"]["properties"]["trace"])
INFO = Draft202012Validator(json.loads((ROOT / "schemas/runtime_result.schema.json").read_text())
                            ["properties"]["metadata"]["properties"]["trace_file"])
CAP = {"max_output_bytes": 1000000}
CONFIG = {"scope": "all", "graph": "disk", "output": "graph.jsonl"}


def source(n):
    return f"""module Causal {{
 struct Candidate {{ value: int }}
 calculation Answer {{
  let rows = [Candidate {{ value: 5 }}, Candidate {{ value: 7 }}]
  let i = 0
  while i < {n} {{
   let kept = relation.filter(rows, candidate.value == 7)
   i = i + kept.length
  }}
  result = i
 }}
}}"""


SMALL = lower_program(parse(source(2)))
NATIVE = dict(executable_reason_units="full", reason_units="rus_with_state", causal_observation_source="native")
OBS = [
    {"ru_id": "C", "requires": ["b"], "produces": ["c"]},
    {"ru_id": "A", "produces": ["a"], "requires": ["c"]},
    {"ru_id": "D", "blocked_by": ["a"], "success": False},
    {"ru_id": "B", "requires": ["a"], "produces": ["b"]},
    {"ru_id": "E", "requires_any": [["a", "b"]]},
    {"ru_id": "F", "requires": ["a"], "blocked_by": ["a"]},
    {"ru_id": "G", "requires": ["missing", ""]},
]


def disk(root, program=SMALL, config=None, limits=CAP, **kwargs):
    return run_ir(program, cwd=root, trace_enabled=True, trace_config={**CONFIG, **(config or {})},
                  limits=limits, **{"causal_evaluation": "full", **kwargs})


def parity(root, **options):
    inline = run_ir(SMALL, cwd=root, trace_enabled=True, limits=CAP, **options)
    saved = disk(root, **options)
    assert saved.ok and inline.ok, (saved.error_message, inline.error_message)
    assert saved.calculation_results == inline.calculation_results
    meta = saved.metadata
    INFO.validate(meta["trace_file"])
    assert meta["trace_file"]["graph"]["storage"] == "disk"
    assert not meta["causal_bridge"]["observations"] and not meta["causal_trace"]["relations"]
    restored = restore_trace_file(root / "graph.jsonl", meta)
    assert restored == inline.metadata
    assert [p.name for p in root.iterdir()] == ["graph.jsonl"]
    return restored


@pytest.mark.parametrize("mode", ["off", "dependency", "counterfactual", "full"])
@pytest.mark.parametrize("depth,budget", [(0, 0), (1, 2), (8, 64)])
def test_late_evidence_cycles_conflicts_and_budget(tmp_path, mode, depth, budget):
    result = parity(tmp_path, causal_observations=OBS, causal_evaluation=mode,
                    max_causal_depth=depth, max_counterfactual_runs=budget)
    if depth == 8 and mode == "full":
        causal = result["causal_trace"]
        assert "CAUSAL-CYCLE-001" in causal["diagnostics"]
        assert any(r["relation_kind"] == "PREVENTS" for r in causal["relations"])
        assert any(r["status"] == "CONFLICT" for r in causal["relations"])
        assert any(r["provenance"].get("indirect") for r in causal["relations"])


@pytest.mark.parametrize("source_name", ["native", "merge", "external"])
def test_combined_state_and_observation_projection(tmp_path, source_name):
    options = {**NATIVE, "causal_observation_source": source_name, "state_causality": "full"}
    result = parity(tmp_path, **options, causal_evaluation="full",
                    causal_observations=OBS + [{"ru_id": "C", "success": False}])
    assert result["state_causality"]["transitions"]
    if source_name == "merge":
        assert "CAUSAL-BRIDGE-006" in result["causal_bridge"]["diagnostics"]


@pytest.mark.parametrize("seed", range(6))
def test_duplicate_ids_and_multiple_producers(tmp_path, seed):
    rng = random.Random(seed)

    def keys():
        return rng.choices(["a", "b", "c", "d", "検証", "f", "g", "h", "i", "", "j"], k=rng.randrange(4))

    observations = [dict(ru_id=str(rng.randint(1, 12)), produces=keys(), requires=keys(),
                         requires_any=[keys()], blocked_by=keys(), success=bool(rng.randrange(2)))
                    for _ in range(15)]
    parity(tmp_path, causal_evaluation="full", causal_observations=observations)


def test_cache_accounting_and_physical_graph_limit(tmp_path):
    program = lower_program(parse(source(250)))
    opts = {"max_managed_bytes": 300000, "max_output_bytes": 20000}
    saved = disk(tmp_path, program, limits=opts, **NATIVE)
    assert saved.ok, saved.error_message
    info = saved.metadata["trace_file"]["graph"]
    used = info["bytes"]
    peak = saved.metadata["runtime_metrics"]["peak_managed_bytes"]
    assert used > peak >= info["cache_bytes"] == 262144
    for key, code in [("max_graph_bytes", "CAUSAL-STORAGE-002"), ("max_file_bytes", "TRACE-BUDGET-002")]:
        limit = used if key == "max_graph_bytes" else saved.metadata["trace_file"]["bytes"]
        failed = disk(tmp_path, program, config={"output": "short", key: limit - 1}, **NATIVE)
        assert failed.error_code == code and failed.calculation_results is None
        assert not (tmp_path / "short").exists()
    exact = disk(tmp_path, program, config={"output": "exact", "max_graph_bytes": used}, **NATIVE)
    assert exact.ok
    assert (tmp_path / "graph.jsonl").read_bytes() == (tmp_path / "exact").read_bytes()
    assert disk(tmp_path, program, config={"output": "short"}, limits={"max_managed_bytes": peak - 1},
                **NATIVE).error_code == "RT-BUDGET-003"
    assert {p.name for p in tmp_path.iterdir()} == {"graph.jsonl", "exact"}


@pytest.mark.parametrize("overrides", [{"scope": "events"}, {"graph": "invalid"},
                                        {"graph": "memory", "max_graph_bytes": 100},
                                        {"max_graph_bytes": -1}, {"max_graph_bytes": True}])
def test_invalid_config(tmp_path, overrides):
    assert not TRACE.is_valid({"enabled": True, **CONFIG, **overrides})
    assert disk(tmp_path, config=overrides).error_code == "RTH-PROTO-004"
    assert not list(tmp_path.iterdir())


def test_interruption_and_worker_isolation(tmp_path):
    worker = Worker()
    program = lower_program(parse(source(10000000)))
    try:
        with ThreadPoolExecutor(max_workers=1) as pool:
            future = pool.submit(disk, tmp_path, program, worker=worker, **NATIVE,
                                 limits={"max_execution_ms": 15000, "max_loop_iterations": 10000000})
            end = time.monotonic() + 8
            while not any(p.stat().st_size > 262144 for p in tmp_path.glob(".reason-graph-*/graph.db")):
                assert not future.done() and time.monotonic() < end
                time.sleep(0.003)
            assert not (tmp_path / "graph.jsonl").exists()
            assert worker.cancel()
            assert future.result(timeout=5).error_code == "RT-CANCEL-001"
        assert not list(tmp_path.iterdir())
        process = worker.process
        for limits, code in [({"max_execution_ms": 1}, "RT-DEADLINE-001"),
                             ({"max_vm_instructions": 1}, "RT-BUDGET-001")]:
            assert disk(tmp_path, program, worker=worker, limits=limits, **NATIVE).error_code == code
        assert disk(tmp_path, worker=worker, **NATIVE, limits={"max_output_bytes": 1}).error_code == "RT-BUDGET-002"
        assert not list(tmp_path.iterdir())
        saved = disk(tmp_path, worker=worker, **NATIVE)
        assert saved.ok and worker.process is process
        assert saved.metadata["causal_bridge"]["observation_count"] == 8
    finally:
        worker.close()


@pytest.mark.parametrize("project", [True, False])
def test_cli(tmp_path, project):
    args = [ROOT / "reason", "run"]
    if project:
        (tmp_path / "reason.toml").write_text('[package]\nname="test"\nversion="1.0.0"\n')
        (tmp_path / "src").mkdir()
        entry = tmp_path / "src/main.rsn"
    else:
        entry = tmp_path / "main.rsn"
        args.append(entry)
    entry.write_text(source(3))
    proc = subprocess.run([*args, "--trace-output", "cli.jsonl", "--allow-write", "--trace-scope=all",
                           "--trace-graph=disk", "--trace-max-graph-bytes", "1048576", "--json"],
                          cwd=tmp_path, capture_output=True, text=True, timeout=30)
    assert proc.returncode == 0, (proc.stderr, proc.stdout[-600:])
    result = json.loads(proc.stdout)["runtime_result"]
    assert result["result"] == 3 and result["trace_file"]["graph"]["storage"] == "disk"
    restored = restore_trace_file(tmp_path / "cli.jsonl", result)
    assert restored["causal_trace"]["metrics"]["causal_candidate_count"] == 6


def test_cancel_after_vm_during_graph_evaluation(tmp_path):
    # Many distinct causal paths through a small layered DAG. Wait for the
    # post-VM intervention rows before cancelling the graph traversal.
    rows = []
    for layer in range(24):
        previous = [f"{layer-1}-{i}" for i in range(2)] if layer else []
        for i in range(2):
            key = f"{layer}-{i}"
            rows.append({"ru_id": key, "produces": [key], "requires": previous})
    worker = Worker()
    stage = tmp_path / "graph.jsonl.partial"
    try:
        with ThreadPoolExecutor(max_workers=1) as pool:
            pending = pool.submit(disk, tmp_path, worker=worker, causal_observations=rows,
                                  max_causal_depth=24, max_counterfactual_runs=1000,
                                  limits={"max_execution_ms": 10000})
            end = time.monotonic() + 6
            while not stage.exists() or b"causal_trace.counterfactuals" not in stage.read_bytes():
                assert time.monotonic() < end and not pending.done()
                time.sleep(0.003)
            assert worker.cancel()
            assert pending.result(timeout=5).error_code == "RT-CANCEL-001"
        assert not list(tmp_path.iterdir())
        assert disk(tmp_path, worker=worker).ok
    finally:
        worker.close()
