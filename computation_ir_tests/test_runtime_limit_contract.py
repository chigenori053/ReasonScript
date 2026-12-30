"""Execution limits must agree at the manifest, CLI, wire and VM boundaries."""
import json
from pathlib import Path
import subprocess

import pytest
from jsonschema import Draft202012Validator

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import find_binary, run_ir
from frontend.language_surface import parse
from toolchain.manifest import Manifest, ManifestError
from toolchain.runtime_limits import SPECS, validate_limits

ROOT = Path(__file__).resolve().parents[1]
pytestmark = pytest.mark.skipif(find_binary() is None, reason="native host required")
SOURCE = """module Limits {
 calculation Answer {
  let x = 1
  result = x + 2
 }
}"""
PROGRAM = lower_program(parse(SOURCE))
LIMITS = Draft202012Validator(json.loads((ROOT / "schemas/runtime_request.schema.json").read_text())
                              ["properties"]["context"]["properties"]["limits"])


def project(root, settings):
    (root / "src").mkdir(exist_ok=True)
    (root / "src/main.rsn").write_text(SOURCE)
    (root / "reason.toml").write_text(
        '[package]\nname="demo"\nversion="1.0.0"\n[runtime]\n' + settings + '\n')


@pytest.mark.parametrize("key", ["max_vm_instruction", "max_expression_step", "max_gpu_dispatch"])
def test_unknown_limit_is_diagnosed_before_execution(tmp_path, key):
    project(tmp_path, f"{key}=1")
    assert not LIMITS.is_valid({key: 1})
    with pytest.raises(ManifestError, match=key):
        Manifest.load(tmp_path)
    with pytest.raises(ValueError, match=key):
        validate_limits({key: 1})
    result = run_ir(PROGRAM, limits={key: 1})
    assert result.error_code == "RTH-PROTO-004" and key in result.error_message


def test_integral_numbers_and_native_defaults(tmp_path):
    project(tmp_path, "max_expression_steps=10.0\ninline_elements=0")
    limits = dict(max_expression_steps=10.0, inline_elements=0)
    LIMITS.validate(limits)
    assert Manifest.load(tmp_path).limits == validate_limits(limits)
    expected = {key: rule.get("default") for key, rule in SPECS.items()}
    expected.update(max_expression_steps=10, inline_elements=0)
    report = run_ir(PROGRAM, limits=limits, report_limits=True)
    assert report.metadata["effective_limits"] == expected
    assert "effective_limits" not in run_ir(PROGRAM, limits=limits).metadata
    assert run_ir(PROGRAM, limits={"max_rank": -1}).error_code == "RTH-PROTO-004"
    assert run_ir(PROGRAM, limits={"max_expression_steps": 1.0}).error_code == "RT-BUDGET-005"


@pytest.mark.parametrize("route", [[], ["src/main.rsn"], ["src/main.rsn", "--runtime-only"],
                                    ["src/main.rsn", "--resident"]])
def test_cli_routes_share_tighter_limits(tmp_path, route):
    def run(*options):
        proc = subprocess.run([ROOT / "reason", "run", *route, "--json", *options], cwd=tmp_path,
                              input="run\nquit\n", text=True, capture_output=True, timeout=30)
        return json.loads(proc.stdout)

    project(tmp_path, "max_vm_instructions=1")
    failed = run("--limit", "max_vm_instructions=20")
    assert failed["diagnostics"][0]["code"] == "RT-BUDGET-001"
    project(tmp_path, "max_vm_instructions=20\nmax_execution_ms=5000\nmax_rank=3")
    result = run("--show-limits", "--max-execution-ms", "4000", "--limit=max_vm_instructions=10",
                 "--limit", "max_rank=5")
    applied = result["runtime_result"]["effective_limits"]
    assert applied["max_vm_instructions"] == 10
    assert applied["max_execution_ms"] == 4000
    assert applied["max_rank"] == 3


@pytest.mark.parametrize("options", [
    ["--limit", "max_vm_instruction=1"], ["--limit", "max_rank=-1"],
    ["--limit", "max_execution_ms=5", "--max-execution-ms", "10"],
    ["--limit", "inline_elements=0", "--limit", "inline_elements=1"],
])
def test_cli_rejects_unknown_invalid_or_ambiguous_overrides(tmp_path, options):
    project(tmp_path, "")
    proc = subprocess.run([ROOT / "reason", "run", *options], cwd=tmp_path, capture_output=True)
    assert proc.returncode == 2 and b"Traceback" not in proc.stderr


def test_profile_and_reporting_on_resume(tmp_path, monkeypatch):
    options = dict(cwd=tmp_path, limits={"max_vm_instructions": 2})
    monkeypatch.setenv("REASONSCRIPT_MICROBATCH_BYTES", "4096")
    pause = run_ir(PROGRAM, checkpoint=dict(output="saved", after_steps=1),
                   report_limits=True, **options)
    assert pause.metadata["effective_limits"]["max_vm_instructions"] == 2
    monkeypatch.setenv("REASONSCRIPT_MICROBATCH_BYTES", "8192")
    assert run_ir(PROGRAM, checkpoint=dict(resume="saved"), **options).error_code == "RT-CHECKPOINT-001"
    monkeypatch.setenv("REASONSCRIPT_MICROBATCH_BYTES", "4096")
    resumed = run_ir(PROGRAM, checkpoint=dict(resume="saved"), **options)
    assert resumed.calculation_results == {"Answer": 3}
