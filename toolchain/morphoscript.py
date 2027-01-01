"""Opt-in process boundary for the standalone MorphoScript visual tools."""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path
from typing import Any

from toolchain.runtime_platform import native_executable


def invoke(tool: str, args: list[str], root: Path) -> dict[str, Any] | None:
    directory = os.environ.get("MORPHOSCRIPT_BIN_DIR")
    if directory is None:
        return None
    try:
        if not Path(directory).is_absolute():
            raise ValueError("MORPHOSCRIPT_BIN_DIR must be an absolute path")
        binary = Path(directory) / native_executable("morpho-" + tool)
        result = subprocess.run(
            [str(binary), *args],
            cwd=root,
            capture_output=True,
            encoding="utf-8",
            timeout=30,
        )
        data = json.loads(result.stdout)
        if not isinstance(data, dict) or data.get("ok") is not (result.returncode == 0):
            raise ValueError("invalid runtime response or exit status")
        if data["ok"]:
            if tool == "vision":
                if (
                    data.get("profile") != "reasonscript-vision-runtime/0.1"
                    or data.get("exit_status") != 0
                ):
                    raise ValueError("incompatible Vision response")
            else:
                field, key, expected = {
                    "observe": (
                        "observation",
                        "schema_version",
                        "reasonscript-visual-observation/1.0",
                    ),
                    "run": ("mirp", "schema", "mra-mirp-graph-fragment/0.1"),
                    "rus": (
                        "mirp_delta",
                        "schema",
                        "reasonscript-geometry-mirp-delta/1.0",
                    ),
                }[args[0]]
                if (
                    not isinstance(data.get(field), dict)
                    or data[field].get(key) != expected
                ):
                    raise ValueError("incompatible Geometry response")
        elif tool == "vision":
            data["exit_status"] = result.returncode
        return data
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        return {
            "ok": False,
            "exit_status": 1,
            "diagnostics": [{"code": "MORPHO-001", "message": str(error)}],
        }
