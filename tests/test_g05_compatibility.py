"""Cross-check workspace, graph, diagnostics and native host boundaries."""
from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess

from frontend import diagnostics
from toolchain import diagnostics as legacy
from toolchain.__main__ import _dispatch
from toolchain.distribution_validation import _valid_host_safety
from toolchain.workspace_foundation import build_workspace_index


def test_qualified_import_uses_compiler_namespace(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    (tmp_path / "reason.toml").write_text('[package]\nname="cross-run"\nversion="0.1.0"\n')
    src = tmp_path / "src"
    src.mkdir()
    (src / "model.rsn").write_text(
        "package crossrun\npub module model {\n pub fn Score(value: int) -> int {\n"
        "  return value * 2\n }\n}\n"
    )
    main = src / "main.rsn"
    main.write_text("module Train {\n import crossrun.model\n calculation Main {\n"
                    "  result = model::Score(21)\n }\n}\n")
    assert _dispatch(["check"]) == 0
    index = build_workspace_index(tmp_path)
    assert not index["diagnostics"]
    assert {m["name"] for m in index["modules"]} == {"model", "Train"}
    imports = [e for e in index["dependencies"]["edges"] if e["kind"] == "import"]
    assert [(e["source"], e["target"]) for e in imports] == [("Train", "model")]
    main.write_text(main.read_text().replace("import crossrun.model", "import crossrun.missing"))
    assert _dispatch(["check"]) != 0
    issues = build_workspace_index(tmp_path)["diagnostics"]
    assert any(i["code"] == "WS-009" and "crossrun.missing" in i["message"] for i in issues)


def test_graph_check_keeps_cli_schema_and_run_permissions(tmp_path, capsys):
    path = tmp_path / "probe.rsn"
    source = 'module Graph {\n reason_graph g from "absent.rgraph";\n query g summary;\n}\n'
    path.write_text(source)
    assert _dispatch(["check", str(path), "--json"]) == 0
    result = json.loads(capsys.readouterr().out)
    assert result["schema_version"] == "reasonscript-cli-check/0.1"
    assert result["diagnostics"] == []
    assert _dispatch(["run", "--json", str(path)]) == 1
    assert "RGO-LANG-004" in json.loads(capsys.readouterr().out)["error"]
    path.write_text(source.replace("query g", "query missing"))
    assert _dispatch(["check", str(path), "--diagnostic-format", "json"]) == 1
    doc = json.loads(capsys.readouterr().out)
    assert not diagnostics.validate_diagnostics_document(doc)
    assert doc["diagnostics"][0]["code"] == "RGO-LANG-003"
    path.write_text(source.replace(" query g summary;\n", ""))
    assert _dispatch(["check", str(path), "--json"]) == 0


def test_legacy_diagnostics_share_types_registry_and_legacy_mapping():
    assert legacy.Diagnostic is diagnostics.Diagnostic
    assert legacy.DEFAULT_REGISTRY is diagnostics.DEFAULT_REGISTRY
    inputs = [{"code": "UNKNOWN-987", "message": "sample", "file": "main.rsn"}]
    doc = legacy.diagnostics_document(inputs)
    assert doc == diagnostics.diagnostics_document(inputs)
    assert doc["diagnostics"][0]["metadata"]["legacy_code"] == "UNKNOWN-987"


def test_host_scope_validation_accepts_legacy_and_rejects_inconsistent_data():
    assert _valid_host_safety({"unsafe_blocks": 0})
    assert not _valid_host_safety({"unsafe_blocks": False})
    assert not _valid_host_safety({"unsafe_blocks": 0, "gpu_enabled": True})
    assert not _valid_host_safety(dict(unsafe_scope=["runtime-cli", "computation-ir"],
                                       unsafe_blocks=0, gpu_enabled=True, gpu_unsafe_sites=[]))


def test_gpu_host_declaration_matches_compiler_lints():
    runtime = Path(__file__).resolve().parents[1] / "ReasonRuntime"
    target = runtime / "target/ci-gpu"

    def cargo(command, *args):
        result = subprocess.run(
            ["cargo", command, "--locked", "--offline", "--target-dir", str(target), *args],
            cwd=runtime, text=True, capture_output=True,
        )
        assert result.returncode == 0, result.stderr
        return result.stdout

    cargo("build", "--bin", "reason-runtime-host", "--features", "gpu")
    host = target / "debug" / ("reason-runtime-host.exe" if os.name == "nt" else "reason-runtime-host")
    report = json.loads(subprocess.check_output([host, "verify-native"], text=True))
    assert report["gpu_enabled"] is True and _valid_host_safety(report)
    output = cargo("rustc", "-p", "reasonscript-tensor-gpu", "--lib",
                   "--message-format=json", "--", "--force-warn=unsafe-code")
    sites = []
    for line in output.splitlines():
        message = json.loads(line).get("message", {})
        if (message.get("code") or {}).get("code") == "unsafe_code":
            span = next(s for s in message["spans"] if s["is_primary"])
            sites.append(Path(span["file_name"]).as_posix().split("crates/")[-1])
    assert sorted(sites) == sorted(report["gpu_unsafe_sites"])
