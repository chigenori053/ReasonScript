"""Replay portable request files from isolated work directories across hosts."""
import json
import os
from pathlib import Path
import subprocess

import pytest

from benchmarks.model_bundle import export
from benchmarks.model_suite import TRAINABLE, compile_model, execute, weights
from toolchain.runtime_platform import native_executable


@pytest.fixture(scope="module")
def bundle(tmp_path_factory):
    folder = tmp_path_factory.mktemp("portable models") / "requests"
    export(folder)
    return folder


@pytest.fixture(scope="module")
def hosts(native_runtime_host):
    if prefix := os.environ.get("REASONSCRIPT_CORE_INSTALL"):
        core = Path(prefix).resolve() / "bin" / native_executable("reason-runtime-host")
    else:
        root = Path(__file__).resolve().parents[1] / "ReasonRuntime"
        build = subprocess.run([
            "cargo", "build", "--locked", "--offline", "--target-dir", "target/core-test",
            "-p", "reasonscript-computation-runtime-cli", "--no-default-features",
            "--message-format=json-render-diagnostics",
        ], cwd=root, check=True, stdout=subprocess.PIPE, text=True)
        core, = (Path(row["executable"]) for row in map(json.loads, build.stdout.splitlines())
                 if row.get("executable") and row["target"]["name"] == "reason-runtime-host")
    assert core.is_file() and not core.samefile(native_runtime_host)
    return native_runtime_host.resolve(), core


def replay(host, directory, request):
    env = {"PATH": "", **{k: os.environ[k] for k in ("SystemRoot", "TEMP", "TMP") if k in os.environ}}
    proc = subprocess.run([host, request], cwd=directory, env=env,
                          capture_output=True, timeout=30)
    assert proc.returncode == 0, (proc.stdout, proc.stderr)
    response = json.loads(proc.stdout)
    assert response["ok"] and response["execution_mode"] == "rust"
    result, = response["calculation_results"].values()
    return result


@pytest.mark.parametrize("name", TRAINABLE)
def test_cross_runtime_training(name, bundle, hosts, tmp_path):
    ir = compile_model(name)
    initial, _ = execute(ir, tmp_path, "Fit", dict(steps=0, resume=False))
    expected, _ = execute(ir, tmp_path, "Fit", dict(steps=32, resume=False))
    assert 0 <= expected[0] < initial[0]
    assert expected[1] <= 0.01 if name == "linear" else expected[1] >= 0.70
    prediction = (tmp_path / "prediction.rstensor").read_bytes()
    saved = weights(tmp_path)
    assert prediction and saved
    for index, host in enumerate(hosts):
        other = hosts[1 - index]
        directory = tmp_path / str(index)
        directory.mkdir()

        def run(binary, mode):
            output = directory / "prediction.rstensor"
            output.unlink(missing_ok=True)
            scores = replay(binary, directory, bundle / f"{name}-{mode}.json")
            assert scores == expected
            assert output.read_bytes() == prediction and weights(directory) == saved

        run(host, "train")
        run(other, "reload")
        directory = tmp_path / f"split-{index}"
        directory.mkdir()
        half = replay(host, directory, bundle / f"{name}-half.json")
        assert expected[0] < half[0] < initial[0]
        run(other, "resume")


def test_graph_and_assessments(bundle, hosts, tmp_path):
    full, core = hosts
    graph = bundle / "graph.json"
    summary = replay(core, tmp_path, graph)
    assert summary == replay(full, tmp_path, graph)
    assert summary["fields"]["proof_path"] == ["ab", "bc"]
    assert summary["fields"]["status"] == "VERIFIED"
    replay(full, tmp_path, bundle / "mlp-train.json")
    for case, status in (("verified", "VERIFIED"), ("unknown", "UNKNOWN"),
                         ("conflict", "CONTRADICTED")):
        for name in ("semantic", "hybrid"):
            request = bundle / f"{name}-{case}.json"
            result = replay(core, tmp_path, request)
            assert result == replay(full, tmp_path, request)
            if name == "hybrid":
                assert result["fields"]["probability_zero"] > 0.9
                result = result["fields"]["decision"]
            assert result["fields"]["status"] == status


def test_gpu_unavailable(bundle, hosts, tmp_path):
    request = json.loads((bundle / "graph.json").read_text())
    request["context"]["numeric_mode"] = "native-fast"
    proc = subprocess.run([hosts[1]], input=json.dumps(request).encode(), cwd=tmp_path,
                          env={**os.environ, "REASONSCRIPT_GPU": "1"},
                          capture_output=True, timeout=30)
    response = json.loads(proc.stdout)
    assert not response["ok"]
    assert response["diagnostics"][0]["code"] == "RT-GPU-001"
