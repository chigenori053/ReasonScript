"""Cargo output locations for source distribution and test builds."""
from pathlib import Path


def distribution_build(cargo: str, root: Path, manifest: str = "Cargo.toml") -> list[str]:
    runtime = root / "ReasonRuntime"
    return [
        cargo, "build", "--offline", "--release",
        "--manifest-path", str(runtime / manifest),
        "--target-dir", str(distribution_target(root)),
    ]


def distribution_target(root: Path) -> Path:
    # A default-feature build must never replace the developer's GPU host.
    return root / "ReasonRuntime" / "target" / "distribution"
