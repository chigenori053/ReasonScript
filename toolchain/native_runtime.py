"""Resolve packaged and development native ReasonUnit Runtime executables."""

from __future__ import annotations

from pathlib import Path

from toolchain.runtime_platform import native_executable


def native_reasonunit_runtime_name() -> str:
    return native_executable("reasonunit-runtime-native")


def native_reasonunit_runtime_candidates(
    distribution_root: Path | None = None,
) -> tuple[Path, ...]:
    """Return candidates below the executing ReasonScript distribution.

    A caller's project root must never be supplied here. The optional argument
    exists only for explicit distribution-layout tests.
    """
    distribution_root = (
        distribution_root.resolve()
        if distribution_root is not None
        else Path(__file__).resolve().parents[1]
    )
    name = native_reasonunit_runtime_name()
    return (
        distribution_root / "bin" / name,
        distribution_root / "ReasonRuntime" / "target" / "release" / name,
        distribution_root / "ReasonRuntime" / "target" / "debug" / name,
    )


def resolve_native_reasonunit_runtime(
    distribution_root: Path | None = None,
) -> Path:
    for candidate in native_reasonunit_runtime_candidates(distribution_root):
        if candidate.is_file():
            return candidate
    searched = ", ".join(
        str(candidate)
        for candidate in native_reasonunit_runtime_candidates(distribution_root)
    )
    raise FileNotFoundError(
        "RUO-N1-029 native ReasonUnit Runtime executable is missing; "
        f"searched: {searched}"
    )
