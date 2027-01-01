"""Export the native CPU inference host as an independent Cargo workspace."""

from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
RUNTIME = ROOT / "ReasonRuntime"
CRATES = (
    "runtime-cli",
    "computation-ir",
    "reason-object-core",
    "reasoning-core",
    "tensor-core",
)
VISUAL = {"reasonscript-geometry-runtime", "reasonscript-vision-runtime"}


EXCLUDED = VISUAL | {"reasonscript-tensor-gpu", "wgpu", "wgpu-core", "wgpu-hal"}


def cpu_manifest(source: str) -> str:
    """Remove optional backend edges even for an all-features build."""
    lines = []
    for line in source.splitlines():
        key = line.partition("=")[0].strip()
        if key in ("vision", "gpu", "reasonscript-vision-runtime", "reasonscript-tensor-gpu"):
            continue
        lines.append("default = []" if key == "default" else line)
    result = "\n".join(lines) + "\n"
    before = tomllib.loads(source)
    before["features"].pop("vision", None)
    before["features"].pop("gpu")
    before["dependencies"].pop("reasonscript-tensor-gpu", None)
    if "default" in before["features"]:
        before["features"]["default"] = []
    before["dependencies"].pop("reasonscript-vision-runtime", None)
    if tomllib.loads(result) != before:
        raise ValueError("unrecognized feature or dependency declaration")
    # The shared Rust sources retain unreachable GPU branches. Register
    # their cfg value for rustc without creating an activatable feature.
    return result + """
[lints.rust]
unexpected_cfgs = { level = "warn", check-cfg = ['cfg(feature, values("gpu"))'] }
"""


def stage(directory: Path) -> None:
    members = [f"crates/{name}" for name in CRATES]
    (directory / "Cargo.toml").write_text(
        '[workspace]\nresolver = "2"\nmembers = ' + json.dumps(members) + "\n",
        encoding="utf-8",
    )
    for name in ("LICENSE", "VERSION"):
        shutil.copyfile(ROOT / name, directory / name)
    for member in members:
        source, dest = RUNTIME / member, directory / member
        dest.mkdir(parents=True)
        manifest = (source / "Cargo.toml").read_text(encoding="utf-8")
        if source.name in ("runtime-cli", "computation-ir", "tensor-core"):
            manifest = cpu_manifest(manifest)
        (dest / "Cargo.toml").write_text(manifest, encoding="utf-8")
        for path in (source / "src").rglob("*.rs"):
            if source.name == "computation-ir" and path.name in (
                "vision_dispatch.rs",
                "vision_native.rs",
                "vision_unavailable.rs",
            ):
                continue
            target = dest / path.relative_to(source)
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, target)
        if source.name == "runtime-cli":
            schema = "runtime_request.schema.json"
            shutil.copyfile(ROOT / "schemas" / schema, dest / "src" / schema)
            limits = dest / "src/limits.rs"
            limits.write_text(limits.read_text(encoding="utf-8").replace(
                "../../../../schemas/" + schema, schema), encoding="utf-8")
        if source.name == "computation-ir":
            # Both distributions use the same VM and disabled-call diagnostic.
            shutil.copyfile(
                source / "src/vision_unavailable.rs", dest / "src/vision_dispatch.rs"
            )

    # Have Cargo prune the workspace lock without updating any retained package.
    original = RUNTIME / "Cargo.lock"
    lock = directory / "Cargo.lock"
    shutil.copyfile(original, lock)
    subprocess.run(
        ["cargo", "tree", "--offline", "--workspace", "--all-features"],
        cwd=directory,
        check=True,
        stdout=subprocess.DEVNULL,
    )

    def packages(path):
        return tomllib.loads(path.read_text(encoding="utf-8"))["package"]

    # Cargo also prunes optional transitive edges of retained packages.
    # Pin their identity and checksum independently of the edge list.
    def identity(pkg):
        return tuple(pkg.get(key) for key in ("name", "version", "source", "checksum"))

    pinned = {identity(pkg) for pkg in packages(original)}
    for package in packages(lock):
        if package["name"] in EXCLUDED or identity(package) not in pinned:
            raise ValueError(f"unexpected dependency: {package['name']}")


def export(destination: Path) -> None:
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.exists():
        raise FileExistsError(f"choose a new export directory: {destination}")
    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        root = Path(temp) / "inference"
        root.mkdir()
        stage(root)
        root.rename(destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    export(parser.parse_args().destination.resolve())
