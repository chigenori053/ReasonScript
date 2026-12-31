"""External visual tools are selected explicitly, never from PATH."""

import json
import subprocess
from pathlib import Path

import pytest

from toolchain import geometry_runtime_cmd, morphoscript, vision_runtime_cmd


@pytest.mark.parametrize("tool", ["vision", "geometry"])
def test_missing_explicit_tool_does_not_fall_back(tool, tmp_path, monkeypatch, capsys):
    monkeypatch.setenv("MORPHOSCRIPT_BIN_DIR", str(tmp_path))
    if tool == "geometry":
        code = geometry_runtime_cmd.run(["run", "source.json", "--json"], tmp_path)
    else:
        code = vision_runtime_cmd.run(["verify-native", "--json"], tmp_path)
    assert code == 1
    assert json.loads(capsys.readouterr().out)["diagnostics"][0]["code"] == "MORPHO-001"


def test_external_geometry_preserves_arguments_and_checks_version(
    tmp_path, monkeypatch, capsys
):
    monkeypatch.setenv("MORPHOSCRIPT_BIN_DIR", str(tmp_path))
    payload = {
        "ok": True,
        "mirp_delta": {"schema": "reasonscript-geometry-mirp-delta/1.0"},
    }

    def run(argv, **kwargs):
        assert Path(argv[0]).parent == tmp_path
        assert Path(argv[0]).stem == "morpho-geometry"
        assert argv[1:] == [
            "rus",
            str(tmp_path / "a b.json"),
            str(tmp_path / "steps.json"),
        ]
        return subprocess.CompletedProcess(argv, 0, json.dumps(payload))

    monkeypatch.setattr(subprocess, "run", run)
    args = ["rus", "a b.json", "steps.json", "--json"]
    assert geometry_runtime_cmd.run(args, tmp_path) == 0
    assert json.loads(capsys.readouterr().out) == payload
    payload["mirp_delta"]["schema"] = "unsupported"
    assert geometry_runtime_cmd.run(args, tmp_path) == 1
    assert json.loads(capsys.readouterr().out)["diagnostics"][0]["code"] == "MORPHO-001"


def test_no_implicit_launch(tmp_path, monkeypatch):
    monkeypatch.delenv("MORPHOSCRIPT_BIN_DIR", raising=False)
    assert morphoscript.invoke("vision", ["verify-native"], tmp_path) is None
    monkeypatch.setenv("MORPHOSCRIPT_BIN_DIR", ".")
    assert not morphoscript.invoke("vision", ["verify-native"], tmp_path)["ok"]
