"""Run with REASONSCRIPT_TEST_GPU_HOST pointing at a GPU-enabled debug host."""
import io
import json
import os
from pathlib import Path
import sys

import pytest

from toolchain.__main__ import main
from toolchain.resident import Worker


@pytest.mark.parametrize("device", ["cpu", "gpu"])
def test_resident_worker_exits_cleanly(device, native_runtime_host, monkeypatch, capsys):
    host = native_runtime_host
    if device == "gpu":
        if not os.environ.get("REASONSCRIPT_TEST_GPU_HOST"):
            pytest.skip("requires a hardware GPU and REASONSCRIPT_TEST_GPU_HOST")
        host = Path(os.environ["REASONSCRIPT_TEST_GPU_HOST"])
    source = Path(__file__).resolve().parents[1] / "benchmarks" / "gpu_tensor.rsn"
    monkeypatch.setenv("REASONSCRIPT_RUNTIME_HOST", str(host.resolve()))
    monkeypatch.setenv("REASONSCRIPT_NUMERIC_MODE", "native-fast")
    monkeypatch.setattr(sys, "argv", ["reason", "run", str(source), "--device", device, "--resident"])
    monkeypatch.setattr(sys, "stdin", io.StringIO("run\nrun\nreset\nrun\nquit\n"))

    # A successful JSON response can precede an abort during native thread teardown.
    exits = []
    close = Worker.close

    def record_exit(worker):
        process = worker.process
        close(worker)
        if process is not None:
            assert Path(process.args[0]) == host.resolve()
            exits.append(process.returncode)

    monkeypatch.setattr(Worker, "close", record_exit)
    assert main() == 0
    assert exits == [0, 0]
    rows = list(map(json.loads, capsys.readouterr().out.splitlines()))
    assert rows[2] == {"ok": True, "reset": True}
    results = [row["runtime_result"] for row in rows if "runtime_result" in row]
    assert [result["result"] for result in results] == [31060] * 3
    if device == "gpu":
        metrics = [result["runtime_metrics"]["gpu"] for result in results]
        assert all(gpu["dispatches"] > 0 for gpu in metrics)
        assert [gpu["resident_reuse"] for gpu in metrics] == [False, True, False]
