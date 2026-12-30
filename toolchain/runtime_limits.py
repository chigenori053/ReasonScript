"""Shared native request limits for manifests, file runs and CLI overrides."""
from __future__ import annotations

import json
from pathlib import Path

try:
    import tomllib
except ImportError:
    import tomli as tomllib  # type: ignore[no-redef]

_SCHEMA = Path(__file__).resolve().parents[1] / "schemas/runtime_request.schema.json"
SPECS = json.loads(_SCHEMA.read_text(encoding="utf-8"))["properties"]["context"]["properties"]["limits"]["properties"]
RUNTIME_LIMITS = {key: rule["maximum"] for key, rule in SPECS.items()}


def validate_limits(values: dict) -> dict[str, int]:
    result = {}
    for key, value in values.items():
        if key not in SPECS:
            raise ValueError(f"unknown runtime limit: {key}")
        low, high = SPECS[key]["minimum"], SPECS[key]["maximum"]
        # JSON Schema integers include numbers with a zero fractional part.
        if isinstance(value, float) and value.is_integer():
            value = int(value)
        if type(value) is not int or not low <= value <= high:
            raise ValueError(f"runtime.{key} must be an integer in {low}..={high}")
        result[key] = value
    return result


def parse_overrides(items: list[str], timeout: int | None) -> dict[str, int]:
    values = {} if timeout is None else {"max_execution_ms": timeout}
    for item in items:
        key, _, n = item.partition("=")
        if not n.isascii() or not n.isdecimal() or len(n) > 20:
            raise ValueError("--limit requires NAME=INTEGER")
        if key in values:
            raise ValueError(f"duplicate runtime limit: {key}")
        values[key] = int(n)
    return validate_limits(values)


def resolve_limits(base: dict, overrides: dict | None = None) -> dict[str, int]:
    """Only tighten explicit project ceilings. Absent settings use host defaults."""
    result = validate_limits(base)
    for key, value in validate_limits(overrides or {}).items():
        result[key] = min(result.get(key, value), value)
    # Preserve registry order for the checkpoint request fingerprint.
    return {key: result[key] for key in SPECS if key in result}


def file_limits(source: Path, overrides: dict | None = None) -> dict[str, int]:
    # A file invocation keeps its own resource root and explicit capabilities.
    for parent in source.resolve().parents:
        path = parent / "reason.toml"
        if path.is_file():
            with path.open("rb") as stream:
                runtime = tomllib.load(stream).get("runtime", {})
            if not isinstance(runtime, dict):
                raise ValueError("[runtime] must be a table")
            runtime.pop("backend", None)
            return resolve_limits(runtime, overrides)
    return resolve_limits({}, overrides)
