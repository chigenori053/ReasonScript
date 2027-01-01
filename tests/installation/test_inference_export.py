"""The CPU workspace is independently resolvable, even with all features."""

import json
import subprocess
import tomllib
from pathlib import Path

import pytest

from scripts.export_inference import RUNTIME, EXCLUDED, export


def test_isolated_source_closure(tmp_path):
    root = tmp_path / "cpu source"
    export(root)
    rustc = subprocess.check_output(["rustc", "-vV"], text=True)
    host = next(line[6:] for line in rustc.splitlines() if line.startswith("host: "))
    metadata = json.loads(
        subprocess.check_output(
            [
                "cargo",
                "metadata",
                "--locked",
                "--offline",
                "--format-version",
                "1",
                "--all-features",
                "--filter-platform",
                host,
            ],
            cwd=root,
        )
    )
    names = {package["name"] for package in metadata["packages"]}
    assert not names.intersection(EXCLUDED)
    assert {
        "reasonscript-tensor-core",
        "reasonscript-reasoning-core",
        "reasonscript-native-reasonunit-runtime",
        "reasonscript-computation-ir",
        "reasonscript-computation-runtime-cli",
    } <= names
    for package in metadata["packages"]:
        if package["source"] is None:
            assert (
                Path(package["manifest_path"]).resolve().is_relative_to(root.resolve())
            )
            assert not {"gpu", "vision"}.intersection(package["features"])
    assert not (root / "crates/tensor-gpu").exists()
    assert not (root / "crates/vision-core").exists()
    assert not (root / "crates/geometry-core").exists()
    assert not list(root.rglob("vision_native.rs"))
    assert (root / "crates/computation-ir/src/vision_dispatch.rs").read_bytes() == (
        RUNTIME / "crates/computation-ir/src/vision_unavailable.rs"
    ).read_bytes()
    with pytest.raises(FileExistsError):
        export(root)


def test_default_vm_and_full_host_feature_selection():
    for crate, required in (("computation-ir", False), ("runtime-cli", True)):
        manifest = RUNTIME / "crates" / crate / "Cargo.toml"
        package = tomllib.loads(manifest.read_text(encoding="utf-8"))["package"]["name"]
        tree = subprocess.check_output(
            [
                "cargo",
                "tree",
                "--locked",
                "--offline",
                "-p",
                package,
                "--prefix",
                "none",
            ],
            cwd=RUNTIME,
            text=True,
        )
        assert ("reasonscript-vision-runtime " in tree) is required
        assert "reasonscript-geometry-runtime " not in tree
