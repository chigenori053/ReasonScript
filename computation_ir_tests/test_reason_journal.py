"""Round-trip and retention contracts for the extended native trace file."""
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import subprocess
import time

import pytest
from jsonschema import Draft202012Validator

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import find_binary, iter_trace_file, restore_trace_file, run_ir
from frontend.language_surface import parse
from toolchain.resident import Worker

ROOT = Path(__file__).resolve().parents[1]
pytestmark = pytest.mark.skipif(find_binary() is None, reason="native host not built")
SCHEMA = Draft202012Validator(json.loads((ROOT / "schemas/runtime_trace_record_v2.schema.json").read_text()))
FACTORS = lower_program(parse("""module Factorization {
 struct Candidate { value: int }
 calculation Factors {
  let candidates = [Candidate { value: 5 }, Candidate { value: 7 }]
  let factors = relation.filter(candidates, candidate.value == 7)
  reasoning.event("HYPOTHESIS_VERIFIED", 7, "確認")
  reasoning.event("TERMINATION_INFERRED", 7, true)
  result = factors.length
 }
}"""))
OPTIONS = dict(reason_units="rus_with_state", executable_reason_units="full",
               causal_observation_source="native", causal_evaluation="full", trace_enabled=True)
CAP = {"max_output_bytes": 10000000}


def loop(n):
    return f'''module Journal {{
 calculation A {{
  let i = 0
  while i < {n} {{
   reasoning.event("HYPOTHESIS_VERIFIED", i, i)
   i = i + 1
  }}
  result = i
 }}
}}'''


def save(root, ir=FACTORS, name="extended.jsonl", limits=CAP, config=None, **kwargs):
    return run_ir(ir, cwd=root, limits=limits, trace_config={
        "scope": "all", "output": name, **(config or {})}, **{**OPTIONS, **kwargs})


@pytest.mark.parametrize("source,mode,state", [
    ("native", "full", "full"), ("native", "off", "trace"),
    ("merge", "counterfactual", "off"), ("external", "dependency", "off")])
@pytest.mark.parametrize("format", ["legacy", "compact"])
def test_complete_projection_and_counterfactual_round_trip(tmp_path, source, mode, state, format):
    options = dict(causal_observation_source=source, causal_evaluation=mode, state_causality=state,
                   causal_observations=[{"ru_id": "x", "produces": ["proof"]},
                                        {"ru_id": "y", "requires": ["proof"]}])
    inline = run_ir(FACTORS, cwd=tmp_path, limits=CAP, **{**OPTIONS, **options})
    saved = save(tmp_path, config={"format": format}, **options)
    assert saved.ok and saved.calculation_results == inline.calculation_results
    meta = saved.metadata
    info = meta["trace_file"]
    assert info["schema"] == "reasonscript-trace-jsonl/2.0"
    path = tmp_path / info["path"]
    for record in iter_trace_file(path, info):
        SCHEMA.validate(record)
        if "." in record["category"]:
            section, key = record["category"].split(".")
            assert meta[section][key] == []
    assert restore_trace_file(path, meta) == inline.metadata
    if state == "full":
        assert inline.metadata["state_causality"]["transitions"]
        assert inline.metadata["causal_trace"]["counterfactuals"]


@pytest.mark.parametrize("units,executable", [
    ("off", "off"), ("ru", "count"), ("rus", "off"), ("off", "full"), ("rus_with_state", "full")])
def test_selection_and_sampling(tmp_path, units, executable):
    ir = lower_program(parse(loop(310)))
    options = dict(reason_units=units, executable_reason_units=executable, causal_observation_source="external")
    config = {"mode": "sampled", "max_bytes": 78000}
    inline = run_ir(ir, cwd=tmp_path, trace_config=config, limits=CAP, **{**OPTIONS, **options})
    saved = save(tmp_path, ir, config=config, **options)
    assert saved.ok and saved.metadata["trace_diagnostics"]
    assert restore_trace_file(tmp_path / "extended.jsonl", saved.metadata) == inline.metadata


def test_long_run_releases_history_and_streams_temporal_relations(tmp_path):
    peaks = []
    for n in (50, 2000):
        ir = lower_program(parse(loop(n)))
        name = f"events{n}.jsonl"
        result = save(tmp_path, ir, name, limits={"max_managed_bytes": 8192, "max_output_bytes": 20000},
                      causal_evaluation="off")
        assert result.ok and result.calculation_results == {"A": n}
        peaks.append(result.metadata["runtime_metrics"]["peak_managed_bytes"])
        assert result.metadata["causal_bridge"]["observation_count"] == n
        assert result.metadata["trace_file"]["events"] >= 9 * n
    assert peaks[1] <= peaks[0] + 128
    assert run_ir(ir, cwd=tmp_path, limits={"max_managed_bytes": 8192}, **OPTIONS).error_code == "RT-BUDGET-003"
    ir = lower_program(parse(loop(250)))
    saved = save(tmp_path, ir)
    inline = run_ir(ir, cwd=tmp_path, limits=CAP, **OPTIONS)
    assert len(inline.metadata["causal_trace"]["relations"]) == 249
    assert restore_trace_file(tmp_path / "extended.jsonl", saved.metadata) == inline.metadata


def test_exact_file_limit_and_recovery(tmp_path):
    worker = Worker()
    try:
        first = save(tmp_path, name="a", worker=worker)
        n = first.metadata["trace_file"]["bytes"]
        failed = save(tmp_path, name="b", config={"max_file_bytes": n - 1}, worker=worker)
        assert failed.error_code == "TRACE-BUDGET-002"
        assert not (tmp_path / "b").exists() and not (tmp_path / "b.partial").exists()
        exact = save(tmp_path, name="b", config={"max_file_bytes": n}, worker=worker)
        assert exact.ok and (tmp_path / "a").read_bytes() == (tmp_path / "b").read_bytes()
        assert save(tmp_path, name="c", limits={"max_output_bytes": 1}, worker=worker).error_code == "RT-BUDGET-002"
        assert not (tmp_path / "c").exists() and not (tmp_path / "c.partial").exists()
    finally:
        worker.close()


@pytest.mark.parametrize("config", [{"scope": "all"}, {"scope": "unknown", "output": "x"},
                                    {"max_file_bytes": 1}, {"output": "x", "max_file_bytes": -1}])
def test_invalid_request(tmp_path, config):
    result = run_ir(FACTORS, cwd=tmp_path, trace_config=config, **OPTIONS)
    assert result.error_code == "RTH-PROTO-004"
    assert not list(tmp_path.iterdir())


def test_cancel_live_journal(tmp_path):
    ir = lower_program(parse(loop(10000000)))
    stage = tmp_path / "extended.jsonl.partial"
    worker = Worker()
    try:
        with ThreadPoolExecutor(max_workers=1) as pool:
            pending = pool.submit(save, tmp_path, ir, worker=worker,
                                  limits={"max_execution_ms": 10000, "max_loop_iterations": 10000000})
            end = time.monotonic() + 6
            while not stage.exists() or stage.stat().st_size < 8192:
                assert not pending.done() and time.monotonic() < end
                time.sleep(0.002)
            with stage.open("rb") as file:
                categories = {json.loads(file.readline())["category"] for _ in range(10)}
            assert {"reason_unit_trace.reason_units", "reason_structure_trace.evidence"} <= categories
            assert worker.cancel()
            assert pending.result(timeout=5).error_code == "RT-CANCEL-001"
        assert not list(tmp_path.iterdir())
        assert save(tmp_path, ir, limits={"max_execution_ms": 1}, worker=worker).error_code == "RT-DEADLINE-001"
        assert not list(tmp_path.iterdir())
        assert save(tmp_path, worker=worker).ok
    finally:
        worker.close()


@pytest.mark.parametrize("project", [True, False])
def test_cli(tmp_path, project):
    args = [ROOT / "reason", "run"]
    if project:
        (tmp_path / "reason.toml").write_text('[package]\nname="sample"\nversion="1.0.0"\n')
        (tmp_path / "src").mkdir()
        source = tmp_path / "src/main.rsn"
    else:
        source = tmp_path / "main.rsn"
        args.append(source)
    source.write_text(loop(4))
    proc = subprocess.run([*args, "--trace-output", "all.jsonl", "--trace-scope=all", "--allow-write",
                           "--trace-max-file-bytes", "100000", "--json"], cwd=tmp_path,
                          capture_output=True, text=True, timeout=30)
    assert proc.returncode == 0, (proc.stderr, proc.stdout[-600:])
    result = json.loads(proc.stdout)["runtime_result"]
    assert result["result"] == 4
    restored = restore_trace_file(tmp_path / "all.jsonl", result)
    assert len(restored["reason_unit_trace"]["evidence"]) == 4
    assert len(restored["causal_trace"]["relations"]) == 3


def test_nested_calls_keep_global_verification_links(tmp_path):
    program = lower_program(parse("""module Predicate {
 struct Candidate { value: int }
 fn Accept(x: int) -> bool {
  reasoning.event("HYPOTHESIS_CREATED", x, "nested")
  return x == 7
 }
 calculation A {
  let rows = [Candidate { value: 5 }, Candidate { value: 7 }]
  let first = Accept(5)
  let kept = relation.filter(rows, candidate.value == 7)
  let last = Accept(7)
  result = kept.length
 }
}"""))
    options = dict(state_causality="full")
    inline = run_ir(program, cwd=tmp_path, limits=CAP, **OPTIONS, **options)
    saved = save(tmp_path, program, **options)
    assert saved.ok and saved.calculation_results == {"A": 1}
    assert restore_trace_file(tmp_path / "extended.jsonl", saved.metadata) == inline.metadata


def test_live_native_dependency_data_remains_metered(tmp_path):
    program = lower_program(parse(loop(500)))
    opts = {"max_managed_bytes": 200000, "max_output_bytes": 20000}
    result = save(tmp_path, program, limits=opts)
    assert result.ok
    peak = result.metadata["runtime_metrics"]["peak_managed_bytes"]
    assert 32000 < peak < result.metadata["trace_file"]["bytes"] // 5
    opts["max_managed_bytes"] = peak - 1
    assert save(tmp_path, program, "short", limits=opts).error_code == "RT-BUDGET-003"
    assert not (tmp_path / "short.partial").exists() and not (tmp_path / "short").exists()
    opts["max_managed_bytes"] = peak
    assert save(tmp_path, program, "exact", limits=opts).ok
