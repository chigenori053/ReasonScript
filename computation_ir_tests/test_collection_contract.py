"""Source-level collections must survive CLI dispatch and optimization."""
import json
from pathlib import Path
import subprocess

import pytest

from frontend.computation_ir import lower_program
from frontend.computation_ir.optimizer import optimize_program
from frontend.computation_ir.rust_bridge import run_ir
from frontend.language_surface import parse

ROOT = Path(__file__).resolve().parents[1]
SOURCE = """module Demo {
  calculation Answer {
    let scores: map<string, int> = map {
      "Ada": 91
      "Lin": 88
    }
    let tags: set<string> = set {
      "stable"
      "native"
    }
    let pair = ("Ada", 91)
    result = (scores[pair[0]], tags, pair[1])
  }
}
"""


def cli(tmp_path, *args):
    result = subprocess.run([ROOT / "reason", *args, "--json"], cwd=tmp_path,
                            text=True, capture_output=True, timeout=30)
    return result.returncode, json.loads(result.stdout)


def test_check_and_run_collections(tmp_path):
    path = tmp_path / "main.rsn"
    path.write_text(SOURCE)
    assert cli(tmp_path, "check", path)[0] == 0
    for options in [[], ["--runtime-only"]]:
        status, doc = cli(tmp_path, "run", path, *options)
        assert status == 0, doc.get("diagnostics")
        assert doc["runtime_result"]["calculations"] == {"Answer": [91, ["stable", "native"], 91]}
    path.write_text(SOURCE.replace("pair[1]", "pair[2]"))
    for command in ["check", "run"]:
        status, doc = cli(tmp_path, command, path)
        assert status != 0 and "CV5-2" in str(doc["diagnostics"])


def test_map_lookup_consumes_execution_budget():
    raw = lower_program(parse(SOURCE))
    for ir in (raw, optimize_program(raw)):
        def execute(limit):
            return run_ir(ir, limits={"max_vm_instructions": limit})

        used = execute(1000).metadata["runtime_metrics"]["vm_instructions_charged"]
        assert used > 4
        assert execute(used).ok
        assert execute(used - 1).error_code == "RT-BUDGET-001"


@pytest.mark.parametrize("body", [
    "let s = set {\n1 + 1\n2\n}\nresult = s.length",
    "let m = map {\n1 + 1: 1\n2: 3\n}\nresult = m.length",
])
def test_folded_duplicate_still_traps(body):
    raw = lower_program(parse("module Demo {\ncalculation Answer {\n" + body + "\n}\n}\n"))
    for ir in (raw, optimize_program(raw)):
        assert run_ir(ir).error_code == "RT-COLLECTION-001"
