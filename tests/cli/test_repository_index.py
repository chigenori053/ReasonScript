from pathlib import Path

from toolchain.workspace_foundation import build_workspace_index

MANIFEST = 'name="demo"\nversion="1"\nlanguage="0.7"\nworkspace="1.0"\n'


def test_repository_scope_boundaries(tmp_path):
    def write(name, body):
        path = tmp_path / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body, encoding="utf-8")

    write("reason.index.toml", MANIFEST + 'standalone=["samples"]\ndata=["samples/bad"]')
    for prefix in ("samples/a", "b"):
        write(f"{prefix}/reason.toml", MANIFEST)
        write(f"{prefix}/main.rsn", "module Main\nimport Other")
        write(f"{prefix}/other.rsn", "module Other")
    write("samples/1.rsn", "module Main")
    (tmp_path / "samples/2.rsn").symlink_to("1.rsn")
    write("samples/bad/broken.rsn", "module M\nmodule M")
    write("copy/.git", "gitdir: ../.git/worktrees/copy")
    write("copy/main.rsn", "import Missing")
    index = build_workspace_index(tmp_path)
    assert index["diagnostics"] == []
    assert len(index["modules"]) == 6
    assert {e["target"] for e in index["dependencies"]["edges"]} == {"samples/a::Other", "b::Other"}
    files = {f["path"] for f in index["files"]}
    assert "samples/bad/broken.rsn" in files and "copy/main.rsn" not in files

    write("b/other.rsn", "module Other\nimport Main")
    assert "WS-005" in {e["code"] for e in build_workspace_index(tmp_path)["diagnostics"]}

    write("b/other.rsn", "module Main")
    write("samples/1.rsn", "module M\nmodule M")
    write("samples/a/reason.toml", "[")
    errors = build_workspace_index(tmp_path)["diagnostics"]
    assert {"WS-002", "WS-003", "WS-004", "WS-009"} <= {e["code"] for e in errors}
    assert any(e["location"]["file"] == "samples/a/reason.toml" for e in errors)
    assert any(e["location"]["file"] == "samples/1.rsn" for e in errors)


def test_invalid_index_config_and_package_precedence(tmp_path):
    (tmp_path / "reason.index.toml").write_text(MANIFEST + 'data=[".."]')
    assert build_workspace_index(tmp_path)["diagnostics"][0]["code"] == "WS-002"
    (tmp_path / "reason.toml").write_text(MANIFEST)
    assert not build_workspace_index(tmp_path)["diagnostics"]


def test_repository_workspace():
    index = build_workspace_index(Path(__file__).resolve().parents[2])
    assert index["diagnostics"] == []
    assert any(m["file"].startswith("hello_world/") for m in index["modules"])
