"""Request-wide execution limits against the production Rust host."""
import json
from pathlib import Path
import subprocess

import pytest
from jsonschema import Draft202012Validator

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import find_binary, run_ir
from frontend.language_surface import parse
from toolchain.manifest import Manifest, ManifestError, RUNTIME_LIMITS

ROOT = Path(__file__).resolve().parents[1]
HOST = find_binary()
pytestmark = pytest.mark.skipif(HOST is None, reason="native host not built")


def lower(body):
    return lower_program(parse("module Budget {\n" + body + "\n}"))


CALLS = lower("""
 fn Inc(x: int) -> int { return x + 1 }
 pub fn Twice(x: int) -> int { return Inc(Inc(x)) }
 calculation A {
   result = Twice(40)
 }
 calculation B {
   result = Inc(A)
 }
""")

LOOPS = lower("""
 calculation Answer {
   let total = 0
   for i in [1, 2, 3] {
     for j in [1, 2, 3] {
       total = total + i * j
     }
   }
   result = total
 }
""")


@pytest.mark.parametrize("key", RUNTIME_LIMITS)
def test_admission_matches_schema_and_manifest(tmp_path, key):
    schema = json.loads((ROOT / "schemas/runtime_request.schema.json").read_text())
    validator = Draft202012Validator(schema["properties"]["context"]["properties"]["limits"])
    maximum = RUNTIME_LIMITS[key]
    minimum = validator.schema["properties"][key]["minimum"]
    for n in (minimum - 1, -1, maximum + 1, 2**64, True, 1.5, "5", None):
        assert not validator.is_valid({key: n})
        result = run_ir(CALLS, limits={key: n})
        assert result.error_code == "RTH-PROTO-004"
        assert key in result.error_message
    validator.validate({key: minimum})
    assert run_ir(CALLS, limits={key: minimum}).error_code != "RTH-PROTO-004"
    validator.validate({key: maximum})
    assert run_ir(CALLS, limits={key: maximum}).ok
    for n in (maximum, maximum + 1):
        (tmp_path / "reason.toml").write_text(
            f'[package]\nname="sample"\nversion="1.0.0"\n[runtime]\n{key}={n}\n')
        if n == maximum:
            assert getattr(Manifest.load(tmp_path), key) == n
        else:
            with pytest.raises(ManifestError, match=key):
                Manifest.load(tmp_path)


def test_depth_is_checked_before_execution():
    recursive = lower("""
 fn Again(n: int) -> int { return Again(n) }
 calculation Answer {
   result = Again(0)
 }
""")
    for n in (2**32, 2**32 + 1):
        assert run_ir(recursive, limits={"max_call_depth": n}).error_code == "RTH-PROTO-004"
    for n in (1, 128):
        assert run_ir(recursive, limits={"max_call_depth": n}).error_code == "RT-CALL-003"
    assert run_ir(recursive, limits={"max_vm_instructions": 5}).error_code == "RT-BUDGET-001"


@pytest.mark.parametrize("program,options", [
    (CALLS, {}), (CALLS, dict(entry="Twice", inputs={"x": 40})), (LOOPS, {}),
])
def test_exact_boundary_and_repeatability(program, options):
    legacy = run_ir(program, **options)
    assert legacy.ok
    assert "vm_instructions_charged" not in legacy.metadata["runtime_metrics"]
    def execute(n):
        return run_ir(program, limits={"max_vm_instructions": n}, **options)
    used = execute(10000).metadata["runtime_metrics"]["vm_instructions_charged"]
    if program is CALLS:
        assert used == (3 if options else 6)
    for _ in range(3):
        success = execute(used)
        assert success.calculation_results == legacy.calculation_results
        assert success.metadata["runtime_metrics"]["vm_instructions_charged"] == used
        failure = execute(used - 1)
        assert failure.error_code == "RT-BUDGET-001"
        assert failure.calculation_results is None
        assert str(used - 1) in failure.error_message


@pytest.mark.parametrize("mode", ["delta", "full", "sampled"])
def test_trace_overflow_is_observational(mode):
    result = run_ir(LOOPS, trace_enabled=True, trace_config={"mode": mode, "max_bytes": 0},
                    limits={"max_vm_instructions": 10000})
    assert result.calculation_results == {"Answer": 36}
    assert result.metadata["trace"] == []
    assert result.metadata["runtime_metrics"]["trace_bytes"] == 0
    assert [d["code"] for d in result.metadata["trace_diagnostics"]] == ["TRACE-BUDGET-001"]


def test_worker_output_boundary_and_recovery():
    program = lower('calculation Answer {\n result = "未知"\n}')
    schema = json.loads((ROOT / "schemas/runtime_result.schema.json").read_text())
    with subprocess.Popen([HOST, "--serve"], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as host:
        def exchange(**limits):
            req = dict(schema="reasonscript-runtime-request/1.0", operation="execute",
                       request_id="test", program=program, context=dict(resource_root=".",
                       capabilities={}, limits=limits, trace={"enabled": False},
                       numeric_mode="compat-reference"))
            host.stdin.write(json.dumps(req).encode() + b"\n")
            host.stdin.flush()
            data = host.stdout.readline().rstrip(b"\n")
            payload = json.loads(data)
            Draft202012Validator(schema).validate(payload)
            return data, payload
        baseline, success = exchange(max_vm_instructions=1, max_output_bytes=1000000)
        assert success["ok"]
        _, failed = exchange(max_vm_instructions=1, max_output_bytes=len(baseline)-1)
        assert failed["diagnostics"][0]["code"] == "RT-BUDGET-002"
        assert failed["calculation_results"] is None
        assert exchange(max_vm_instructions=1, max_output_bytes=len(baseline))[0] == baseline
        host.stdin.close()


@pytest.mark.parametrize("key,code", [("max_vm_instructions", "RT-BUDGET-001"),
                                       ("max_expression_steps", "RT-BUDGET-005"),
                                       ("max_expression_depth", "RT-BUDGET-004"),
                                       ("max_output_bytes", "RT-BUDGET-002"),
                                       ("max_managed_bytes", "RT-BUDGET-003")])
def test_project_run(tmp_path, key, code):
    (tmp_path / "src").mkdir()
    (tmp_path / "src/main.rsn").write_text("""module Budget {
 calculation A {
   result = 1
 }
 calculation B {
   result = A + 1
 }
}
""")
    (tmp_path / "reason.toml").write_text(
        f'[package]\nname="sample"\nversion="1.0.0"\n[runtime]\n{key}=1\n')
    proc = subprocess.run([ROOT / "reason", "run", "--json"], cwd=tmp_path,
                          capture_output=True, text=True, timeout=30)
    assert proc.returncode != 0
    assert json.loads(proc.stdout)["diagnostics"][0]["code"] == code


def test_legacy_ir_and_current_abi():
    legacy = dict(CALLS, schema="reason-computation-ir/0.1")
    del legacy["runtime_abi"], legacy["input_abi"]
    for program in (legacy, CALLS):
        assert run_ir(program, limits={"max_vm_instructions": 6}).calculation_results == {
            "A": 42, "B": 43}
    assert not run_ir(dict(CALLS, runtime_abi="incompatible")).ok


def test_empty_loop_terminators_consume_budget():
    program = lower("""
 calculation Spin {
   loop {
     continue
   }
   result = 0
 }
""")
    assert run_ir(program, limits={"max_vm_instructions": 20}).error_code == "RT-BUDGET-001"
    assert run_ir(program, limits={"max_loop_iterations": 2}).error_code == "RT-LOOP-001"


def metered(program, limit=10_000_000, **options):
    return run_ir(program, limits={"max_managed_bytes": limit}, **options)


def peak(program, **options):
    result = metered(program, **options)
    assert result.ok, result.error_message
    return result.metadata["runtime_metrics"]["peak_managed_bytes"]


def test_suspended_callers_and_return_order():
    program = lower("""
 fn Sum(n: int) -> int {
   if n == 0 {
     return 0
   }
   return n + Sum(n - 1)
 }
 calculation Answer {
   result = Sum(127)
 }
""")
    expected = peak(program)
    for _ in range(3):
        result = metered(program, expected)
        assert result.calculation_results == {"Answer": 8128}
        assert result.metadata["runtime_metrics"]["peak_call_frames"] == 129
        assert result.metadata["runtime_metrics"]["peak_managed_bytes"] == expected
        stopped = metered(program, expected - 1)
        assert stopped.error_code == "RT-BUDGET-003"
        assert stopped.calculation_results is None


def test_argument_side_effects_are_not_repeated():
    program = lower("""
 fn Next(a: [int]) -> int {
   let alias = a
   alias[0] = a[0] + 1
   return a[0]
 }
 fn Pair(a: int, b: int) -> int { return 10 * a + b }
 calculation Answer {
   let a = [0]
   result = Pair(Next(a), Next(a)) + a[0]
 }
""")
    assert metered(program).calculation_results == {"Answer": 14}


def test_aliases_and_released_function_storage():
    def arrays(second):
        return lower(f"""
 calculation Answer {{
   let a = sequence.range(0, 1000, 1)
   let b = {second}
   result = a.length + b.length
 }}
""")
    shared = arrays("a")
    copied = arrays("sequence.range(0, 1000, 1)")
    budget = peak(shared)
    assert peak(copied) >= budget + 32000
    assert metered(copied, budget).error_code == "RT-BUDGET-003"
    assert metered(shared, budget).calculation_results == {"Answer": 2000}
    repeated = lower("""
 fn Allocate(n: int) -> int {
   let items = sequence.range(0, n, 1)
   return items.length
 }
 calculation Answer {
   let n = 0
   while n < 50000 {
     n = n + Allocate(1000)
   }
   result = n
 }
""")
    assert metered(repeated, 35000).calculation_results == {"Answer": 50000}


@pytest.mark.parametrize("body", [
    "let t = tensor.zeros([2048], \"f32\")\n result = tensor.size(t)",
    "let a = sequence.range(0, 256, 1)\n result = a.length",
    "let a = array.builder()\n for i in sequence.range(0, 20, 1) {\n a.append([i,i])\n }\n result = a.finish().length",
])
def test_live_storage_exact_boundary(body):
    program = lower("calculation Answer {\n " + body + "\n}")
    required = peak(program)
    assert required > 1024
    assert metered(program, required).ok
    assert metered(program, required - 1).error_code == "RT-BUDGET-003"
    assert metered(program, 1024).error_code == "RT-BUDGET-003"


def test_trace_and_typed_inputs_share_the_budget():
    baseline = peak(LOOPS)
    assert peak(LOOPS, trace_enabled=True) > baseline
    assert metered(LOOPS, baseline, trace_enabled=True).error_code == "RT-BUDGET-003"
    program = lower(" pub fn Len(items: [int]) -> int { return items.length }")
    assert metered(program, 2048, entry="Len", inputs={"items": [1]*100}).error_code == "RT-BUDGET-003"
    assert metered(program, 2048, entry="Len", inputs={"items": [1]}).ok


def test_independent_limits_and_worker_recovery():
    with subprocess.Popen([HOST, "--serve"], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as host:
        def exchange(**limits):
            request = dict(schema="reasonscript-runtime-request/1.0", operation="execute",
                           request_id="budget", program=CALLS, context=dict(resource_root=".",
                           capabilities={}, limits=limits, trace={"enabled": False},
                           numeric_mode="compat-reference"))
            host.stdin.write(json.dumps(request).encode() + b"\n")
            host.stdin.flush()
            return json.loads(host.stdout.readline())
        failed = exchange(max_managed_bytes=600, max_vm_instructions=100)
        assert failed["diagnostics"][0]["code"] == "RT-BUDGET-003"
        assert failed["calculation_results"] is None
        assert exchange(max_managed_bytes=10000, max_vm_instructions=2)["diagnostics"][0]["code"] == "RT-BUDGET-001"
        assert exchange(max_managed_bytes=10000, max_vm_instructions=6)["calculation_results"] == {"A": 42, "B": 43}
        assert "peak_managed_bytes" not in exchange()["metadata"]["runtime_metrics"]
        host.stdin.close()


def test_recorded_evidence_and_console_are_charged():
    program = lower("""
 calculation Answer {
   for n in [1, 2, 3, 4] {
     Console.log("hello")
     reasoning.event("HYPOTHESIS_VERIFIED", n, true)
   }
   result = 42
 }
""")
    plain = peak(program)
    recorded = peak(program, reason_units="rus_with_state", executable_reason_units="full")
    assert recorded > plain
    assert metered(program, plain, reason_units="rus_with_state",
                   executable_reason_units="full").error_code == "RT-BUDGET-003"
    assert metered(program, recorded, reason_units="rus_with_state",
                   executable_reason_units="full").calculation_results == {"Answer": 42}
    silent = lower("""
 calculation Answer {
   for n in [1, 2, 3, 4] {
     reasoning.event("HYPOTHESIS_VERIFIED", n, true)
   }
   result = 42
 }
""")
    assert peak(silent) < plain


def test_prior_results_and_temporaries_share_storage():
    program = lower("""
 calculation A {
   result = sequence.range(0, 100, 1)
 }
 calculation B {
   result = sequence.range(0, 100, 1)
 }
""")
    assert peak(program) > 6400
    assert metered(program, 5000).error_code == "RT-BUDGET-003"
    assert metered(program, 8000).ok


@pytest.mark.parametrize("mode", ["off", "full", "delta", "sampled"])
def test_incremental_accounting_matches_reference_at_every_check(monkeypatch, mode, tmp_path):
    program = lower("""
 struct Box { values: [int] }
 fn Grow(input: Box, n: int) -> int {
  let box = input
  let old = box.values
  box.values = sequence.range(0, n, 1)
  let i = 0
  while i < 2 {
   box.values[i] = 100 + n
   i = i + 1
  }
  print(n)
  reasoning.event("HYPOTHESIS_VERIFIED", n, "計測")
  return old.length + box.values.length
 }
 calculation Answer {
  let box = Box { values: [1, 2] }
  let alias = box
  let log = array.builder()
  for n in [10, 5, 30, 8] {
   let size = Grow(alias, n)
   log.append([size, n])
  }
  result = log.finish().length + box.values.length
 }
""")
    opts = dict(cwd=tmp_path, trace_config={"mode": mode}, trace_enabled=mode != "off",
                reason_units="rus_with_state", executable_reason_units="full",
                state_causality="full")
    monkeypatch.delenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", raising=False)
    normal = metered(program, **opts)
    assert normal.calculation_results == {"Answer": 12}, normal.error_message
    expected = normal.metadata["runtime_metrics"]["peak_managed_bytes"]
    monkeypatch.setenv("REASONSCRIPT_VERIFY_MANAGED_BYTES", "1")
    exact = metered(program, expected, **opts)
    assert exact.ok and exact.metadata["runtime_metrics"]["peak_managed_bytes"] == expected
    assert metered(program, expected - 1, **opts).error_code == "RT-BUDGET-003"
    paused = metered(program, expected, checkpoint={"output": "resume", "after_steps": 20}, **opts)
    assert paused.metadata["checkpoint"]["frames"] == 2
    restored = metered(program, expected, checkpoint={"resume": "resume"}, **opts)
    assert restored.calculation_results == normal.calculation_results
    assert restored.metadata["runtime_metrics"]["peak_managed_bytes"] == expected
    assert restored.console_output == normal.console_output
