"""End-to-end cooperative interruption of the production scheduler."""
import json
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest
from jsonschema import Draft202012Validator

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import find_binary, run_ir
from frontend.language_surface import parse
from toolchain.resident import Worker

ROOT = Path(__file__).resolve().parents[1]
HOST = find_binary()
pytestmark = pytest.mark.skipif(HOST is None, reason="native host not built")

# Each inner call gets its own block-visit counters.
BUSY = """
 fn Inner(n: int) -> int {
   let j = 0
   while j < n {
     j = j + 1
   }
   return j
 }
 fn Work(n: int) -> int {
   let i = 0
   while i < n {
     let count = Inner(n)
     i = i + (count - n) + 1
   }
   return i
 }
 pub fn Start(n: int) -> int { return Work(n) }
"""
PROGRAM = lower_program(parse("module Control {\n" + BUSY + """
 calculation First {
   result = 42
 }
 calculation Answer {
   result = Start(9000)
 }
}
"""))
MARKER = "module Control {\n" + BUSY + """
 calculation Answer {
   let started = artifact.write_text("started.txt", "running")
   let n = Start(9000)
   let finished = artifact.write_text("finished.txt", "done")
   result = n
 }
}
"""
FAST = lower_program(parse("module Quick {\n calculation A {\n result = 42\n }\n}"))


def wait_started(root):
    end = time.monotonic() + 8
    while not (root / "started.txt").exists():
        assert time.monotonic() < end, "did not reach the first side effect"
        time.sleep(0.005)


@pytest.mark.parametrize("entry", [False, True])
def test_deadline_stops_execution_without_partial_results(entry):
    options = dict(entry="Start", inputs={"n": 9000}) if entry else {}
    stopped = run_ir(PROGRAM, limits={"max_execution_ms": 5}, **options)
    assert stopped.error_code == "RT-DEADLINE-001"
    assert stopped.calculation_results is None
    assert stopped.metadata["trace"] == []
    assert not stopped.console_output


def test_existing_budgets_keep_their_own_diagnostics():
    for key, code in [("max_vm_instructions", "RT-BUDGET-001"),
                      ("max_managed_bytes", "RT-BUDGET-003"),
                      ("max_call_depth", "RT-CALL-003"),
                      ("max_loop_iterations", "RT-LOOP-001")]:
        assert run_ir(PROGRAM, limits={"max_execution_ms": 30000, key: 1}).error_code == code


def test_cancel_active_exchange_and_reuse_same_process(tmp_path):
    worker = Worker()
    try:
        assert not worker.cancel()
        with ThreadPoolExecutor(max_workers=1) as pool:
            future = pool.submit(run_ir, lower_program(parse(MARKER)), cwd=tmp_path,
                                 worker=worker, limits={"max_execution_ms": 10000})
            wait_started(tmp_path)
            process = worker.process
            assert worker.cancel()
            assert not worker.cancel()
            result = future.result(timeout=5)
        assert result.error_code == "RT-CANCEL-001"
        assert result.calculation_results is None
        assert not (tmp_path / "finished.txt").exists()
        timed = run_ir(PROGRAM, worker=worker, cwd=tmp_path, limits={"max_execution_ms": 3})
        assert timed.error_code == "RT-DEADLINE-001"
        assert run_ir(FAST, worker=worker, cwd=tmp_path).calculation_results == {"A": 42}
        assert worker.process is process and process.poll() is None
    finally:
        worker.close()


def test_wire_id_scope_and_single_reply():
    def execute(request_id, program, ms):
        return dict(schema="reasonscript-runtime-request/1.0", request_id=request_id,
                    operation="execute", program=program, context=dict(
                        resource_root=".", capabilities={}, limits={"max_execution_ms": ms},
                        trace={"enabled": False}, numeric_mode="compat-reference"))

    def cancel(request_id):
        return {"schema": "reasonscript-runtime-cancel/1.0", "request_id": request_id}

    schema = json.loads((ROOT / "schemas/runtime_cancel.schema.json").read_text())
    Draft202012Validator(schema).validate(cancel("b"))
    messages = [
        cancel("a"), execute("a", PROGRAM, 100), cancel("wrong"),
        execute("b", PROGRAM, 10000), cancel("b"), cancel("b"),
        execute("c", FAST, 10000), cancel("b"),
    ]
    proc = subprocess.run([HOST, "--serve"], text=True, capture_output=True,
                          input="".join(json.dumps(m) + "\n" for m in messages),
                          timeout=8, check=True)
    rows = list(map(json.loads, proc.stdout.splitlines()))
    assert [r["request_id"] for r in rows] == ["a", "b", "c"]
    assert rows[0]["diagnostics"][0]["code"] == "RT-DEADLINE-001"
    assert rows[1]["diagnostics"][0]["code"] == "RT-CANCEL-001"
    assert rows[2]["calculation_results"] == {"A": 42}


def test_resident_cancel_command(tmp_path):
    source = tmp_path / "main.rsn"
    source.write_text(MARKER)
    with subprocess.Popen([ROOT / "reason", "run", source, "--allow-write", "--resident"],
                          cwd=tmp_path, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, text=True) as cli:
        try:
            cli.stdin.write("run\n")
            cli.stdin.flush()
            wait_started(tmp_path)
            out, err = cli.communicate("cancel\nreset\nquit\n", timeout=8)
        finally:
            if cli.poll() is None:
                cli.kill()
    assert cli.returncode == 0, err
    stopped, reset = map(json.loads, out.splitlines())
    assert stopped["diagnostics"][0]["code"] == "RT-CANCEL-001"
    assert reset == {"ok": True, "reset": True}
    assert not (tmp_path / "finished.txt").exists()


@pytest.mark.parametrize("deadline", [[], ["--max-execution-ms=20000"]])
def test_project_deadline(tmp_path, deadline):
    (tmp_path / "src").mkdir()
    (tmp_path / "src/main.rsn").write_text("module Control {\n" + BUSY + """
 calculation Answer {
   result = Start(9000)
 }
}
""")
    (tmp_path / "reason.toml").write_text(
        '[package]\nname="sample"\nversion="1.0.0"\n[runtime]\nmax_execution_ms=5\n')
    proc = subprocess.run([ROOT / "reason", "run", "--json", *deadline], cwd=tmp_path,
                          capture_output=True, text=True, timeout=15)
    assert proc.returncode != 0
    assert json.loads(proc.stdout)["diagnostics"][0]["code"] == "RT-DEADLINE-001"


@pytest.mark.parametrize("resident", [False, True])
def test_cli_deadline_without_manifest(tmp_path, resident):
    source = tmp_path / "main.rsn"
    source.write_text("module Control {\n" + BUSY + """
 calculation Answer {
   result = Start(9000)
 }
}
""")
    proc = subprocess.run(
        [ROOT / "reason", "run", "--max-execution-ms", "5", source,
         "--resident" if resident else "--json"],
        cwd=tmp_path, capture_output=True, text=True, timeout=10,
        input="run\nquit\n" if resident else None,
    )
    assert (proc.returncode == 0) == resident, proc.stderr
    assert json.loads(proc.stdout)["diagnostics"][0]["code"] == "RT-DEADLINE-001"


@pytest.mark.parametrize("value", ["0", "-1", "1.5", str(2**63), "invalid"])
def test_cli_refuses_invalid_deadline(value):
    proc = subprocess.run([ROOT / "reason", "run", "--max-execution-ms", value],
                          capture_output=True, text=True, timeout=5)
    assert proc.returncode == 2
    assert "--max-execution-ms" in proc.stderr
