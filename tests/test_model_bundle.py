"""Replay portable request files from isolated work directories across hosts."""
import json
import os
from pathlib import Path
import subprocess

import jsonschema
import pytest

from benchmarks.model_bundle import export, requests
from benchmarks.model_suite import SOURCES, TRAINABLE, compile_model, execute, weights
from toolchain.runtime_platform import native_executable


def compile_request(compiler, folder, name, entry, inputs, *permissions):
    path = folder / "input data.json"
    path.write_text(json.dumps(inputs), encoding="utf-8")
    return subprocess.run([compiler, "request", SOURCES[name], "--entry", entry,
                           "--inputs", path, *permissions], cwd=folder,
                          capture_output=True, timeout=15)


@pytest.fixture(scope="module", params=["reference", "native"])
def bundle(tmp_path_factory, compiler, request):
    folder = tmp_path_factory.mktemp("portable models") / "requests"
    if request.param == "reference":
        export(folder)
        return folder
    folder.mkdir()
    schema = Path(__file__).resolve().parents[1] / "schemas/runtime_request.schema.json"
    validator = jsonschema.Draft202012Validator(json.loads(schema.read_text(encoding="utf-8")))
    for label, expected in requests():
        target = folder / f"{label}.json"
        caps = expected["context"]["capabilities"]
        flags = ["--allow-" + flag for flag in ("read", "write") if caps["filesystem_" + flag]]
        name = expected["request_id"].split("-")[0]
        proc = compile_request(compiler, folder, name, expected["entry"], expected["inputs"], *flags)
        assert proc.returncode == 0, proc.stdout
        actual = json.loads(proc.stdout)
        validator.validate(actual)
        assert actual["program"] == expected["program"]
        assert actual["context"]["capabilities"] == caps
        assert actual["inputs"] == expected["inputs"]
        target.write_bytes(proc.stdout)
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
    for label, expected in (("classify", "VERIFIED"), ("invalid", "INVALID"),
                            ("verify", True), ("tampered", False), ("derive", None)):
        request = bundle / f"graph-{label}.json"
        value = replay(core, tmp_path, request)
        assert value == replay(full, tmp_path, request)
        if label == "derive":
            assert value["fields"]["status"] == summary["fields"]["status"]
            assert value["fields"]["all_paths"] == [summary["fields"]["proof_path"]]
        else:
            assert value == expected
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


def test_native_request_permissions_and_inputs(compiler, hosts, tmp_path):
    for read in (True, False):
        proc = compile_request(compiler, tmp_path, "linear", "Linear::Fit",
                               dict(steps=1, resume=read))
        assert proc.returncode == 0
        request = json.loads(proc.stdout)
        assert not any(request["context"]["capabilities"].values())
        result = subprocess.run([hosts[1]], cwd=tmp_path, input=proc.stdout,
                                capture_output=True, timeout=15)
        assert json.loads(result.stdout)["diagnostics"][0]["code"] == "TIO-001"
        assert not list(tmp_path.glob("*.rstensor"))
    for entry, inputs in [("Fit", []), ("Fit", {}), ("Predict", {}), ("Unknown", {})]:
        proc = compile_request(compiler, tmp_path, "mlp", entry, inputs)
        assert proc.returncode != 0 and json.loads(proc.stdout)["code"] == "RTH-INPUT-001"
