"""Shared OS boundary for runtime lookup, installation and packaging.

Keep this module independent of the updater and compiler. Native bridges
also use it before the full CLI and installer have been imported.
"""

from __future__ import annotations

import os
import platform
from pathlib import Path


def platform_id(system: str | None = None) -> str:
    name = (platform.system() if system is None else system).lower()
    return {"darwin": "macos", "win32": "windows"}.get(name, name)


def architecture_id(machine: str | None = None) -> str:
    machine = (platform.machine() if machine is None else machine).lower()
    return {"amd64": "x86_64", "x64": "x86_64", "aarch64": "arm64"}.get(
        machine, machine
    )


def native_executable(stem: str, target: str | None = None) -> str:
    """Use the package target when supplied, otherwise the executing OS."""
    windows = os.name == "nt" if target is None else target == "windows"
    return stem + ".exe" if windows else stem


def install_root(target: str | None = None) -> Path:
    configured = os.environ.get("REASONSCRIPT_HOME")
    if configured:
        return Path(configured).expanduser().resolve()
    if (target or platform_id()) == "windows":
        return Path(os.environ.get("LOCALAPPDATA", Path.home())) / "ReasonScript"
    return Path.home() / ".reasonscript"
