"""Exercise the relocated executable, without the development toolchain on PATH."""
import json
import os
from pathlib import Path
import shutil
import subprocess

import jsonschema
import pytest

from benchmarks.model_bundle import requests
from benchmarks.model_suite import SOURCES, TRAINABLE
from scripts.package_native import EXE, ROOT, package, verify


@pytest.fixture(scope="module")
def native(tmp_path_factory):
    scratch = tmp_path_factory.mktemp("native")
    archive = os.environ.get("REASONSCRIPT_NATIVE_ARCHIVE") or package(scratch)
    shutil.unpack_archive(archive, scratch)
    folder = (scratch / "reasonscript-native").rename(scratch / "移動 test")
    verify(folder)
    return folder / "bin" / EXE


def call(binary, cwd, *args, status=0):
    env = {k: os.environ[k] for k in ("SystemRoot", "TMP", "TEMP") if k in os.environ}
    p = subprocess.run([binary, *args], env=dict(env, PATH=""), cwd=cwd,
                       capture_output=True, timeout=40)
    assert p.returncode == status and not p.stderr, (p.returncode, p.stdout[:500], p.stderr)
    return json.loads(p.stdout) if p.stdout else None


def test_package(native, tmp_path):
    root = native.parents[1]
    manifest = json.loads((root / "manifest.json").read_text())
    assert manifest["files"] == sorted(p.relative_to(root).as_posix()
                                       for p in root.rglob("*") if p.is_file())
    clone = shutil.copytree(root, tmp_path / "bad")
    (clone / "VERSION").write_text("corrupt")
    with pytest.raises(ValueError, match="checksum"):
        verify(clone)
    single = shutil.copy2(native, tmp_path / EXE)
    assert set(call(single, tmp_path, "doctor")["self_tests"].values()) == {"PASS"}
    caps = call(single, tmp_path, "capabilities")
    assert caps["backend"] == "cpu" and not caps["gpu"] and not caps["vision"]
    assert caps["versions"] == call(single, tmp_path, "version")
    assert manifest["runtime_abi"] == caps["versions"]["runtime_abi"]
    assert len(caps["commands"]) == 9
    for command in caps["commands"]:
        assert command in call(single, tmp_path, command, "--help", "--json")["help"]


def test_envelopes(native, tmp_path):
    source = tmp_path / "計算 test.rsn"
    source.write_text("module Sample {\n calculation Answer {\n  result = 40 + 2\n }\n}\n")
    assert call(native, tmp_path, "check", source)["ok"]
    ir = call(native, tmp_path, "compile", source)
    direct = call(native, tmp_path, "run", source)
    assert direct["calculation_results"] == {"Answer": 42}
    assert list(tmp_path.iterdir()) == [source]
    assert call(native, tmp_path, "request", source, "--out", "saved.json") is None
    req = json.loads((tmp_path / "saved.json").read_text())
    jsonschema.validate(req, json.loads((ROOT / "schemas/runtime_request.schema.json").read_text()))
    assert ir == req["program"]
    assert call(native, tmp_path, "execute", "saved.json")["calculation_results"] == {"Answer": 42}
    assert call(native, tmp_path, "run", "missing", status=4)["diagnostics"]
    for expr in ("1 +", "1 + true", "graph.unsupported()"):
        source.write_text(f"module Sample {{\n calculation Answer {{\n  result = {expr}\n }}\n}}\n")
        diagnostic = call(native, tmp_path, "check", source, "--json", status=2)["diagnostics"][0]
        assert diagnostic["line"] == 3 and diagnostic["column"] > 0


def test_policy(native, tmp_path):
    root = tmp_path / "保存 先"
    root.mkdir()
    args = [SOURCES["linear"], "--entry", "Fit", "--inputs", "data.json"]
    data = tmp_path / "data.json"
    for bad in ("{", "{}", "[]"):
        data.write_text(bad)
        assert call(native, tmp_path, "run", *args, status=2)["diagnostics"]
    data.write_text('{"steps":"bad","resume":false}')
    assert call(native, tmp_path, "run", *args, status=3)["diagnostics"]
    data.write_text('{"steps":1,"resume":false}')
    for entry in ("Predict", "Missing"):
        call(native, tmp_path, "run", SOURCES["mlp"], "--entry", entry, status=2)
    for flags in ([], ["--allow-read"]):
        call(native, tmp_path, "run", *args, *flags, status=3)
    req = call(native, tmp_path, "request", *args, "--allow-write")
    req["context"]["resource_root"] = str(tmp_path)
    req["context"]["limits"]["max_vm_instructions"] = 1000000
    (tmp_path / "req").write_text(json.dumps(req))
    call(native, tmp_path, "execute", "req", status=2)
    replay = ["execute", "req", "--resource-root", root, "--allow-write"]
    (tmp_path / "limit").write_text('{"max_vm_instructions":1}')
    call(native, tmp_path, *replay, "--limits", "limit", status=3)
    assert not list(root.iterdir())
    assert call(native, tmp_path, *replay)["ok"]
    assert (root / "linear.rstensor").exists() and not list(tmp_path.glob("*.rstensor"))
    data.write_text('{"steps":0,"resume":true}')
    call(native, tmp_path, "run", *args, "--resource-root", root, "--allow-write", status=3)


def test_paths(native, tmp_path):
    root = tmp_path / "work"
    root.mkdir()
    source = tmp_path / "save.rsn"
    def reject(path):
        source.write_text(SOURCES["linear"].read_text().replace("linear.rstensor", path))
        inputs = native.parents[1] / "inputs/train.json"
        result = call(native, tmp_path, "run", source, "--entry", "Fit", "--inputs", inputs,
                      "--allow-write", "--resource-root", root, status=3)
        assert result["diagnostics"][0]["code"] == "TIO-002"
        assert not (tmp_path / "escape.rstensor").exists()
    reject("../escape.rstensor")
    try:
        (root / "link").symlink_to(tmp_path, target_is_directory=True)
    except OSError as exc:
        if os.name == "nt" and exc.winerror == 1314:
            subprocess.run(["cmd", "/c", "mklink", "/J", root / "link", tmp_path], check=True)
        else:
            raise
    reject("link/escape.rstensor")


def test_all_models(native, compiler, native_runtime_host, tmp_path):
    # Run the same source, inputs and permissions via the two original commands.
    old, new = tmp_path / "old", tmp_path / "new"
    old.mkdir()
    new.mkdir()
    for label, case in requests():
        model = case["request_id"].split("-")[0]
        source = native.parents[1] / "examples" / f"{model}.rsn"
        inputs = tmp_path / "inputs.json"
        inputs.write_text(json.dumps(case["inputs"]))
        flags = ["--allow-" + key for key in ("read", "write")
                 if case["context"]["capabilities"]["filesystem_" + key]]
        args = [source, "--entry", case["entry"], "--inputs", inputs, *flags]
        request = call(compiler, old, "request", *args)
        (old / "req").write_text(json.dumps(request))
        expected = call(native_runtime_host, old, "req")
        actual = call(native, new, "run", *args)
        assert actual["calculation_results"] == expected["calculation_results"], label
        for f in old.glob("*.rstensor"):
            assert f.read_bytes() == (new / f.name).read_bytes(), label
        if model in TRAINABLE and label.endswith("-half"):
            # Exchange the two independently produced checkpoints.
            for f in old.glob("*.rstensor"):
                if f.name != "prediction.rstensor":
                    other = new / f.name
                    a, b = f.read_bytes(), other.read_bytes()
                    f.write_bytes(b)
                    other.write_bytes(a)
        if label.endswith("-train"):
            continuous = {f.name: f.read_bytes() for f in new.glob("*.rstensor")}
        if label.endswith("-resume"):
            assert continuous == {f.name: f.read_bytes() for f in new.glob("*.rstensor")}
