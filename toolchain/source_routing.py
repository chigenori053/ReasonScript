"""Classify a run request without importing the compiler or graph runtime."""
from itertools import islice
from pathlib import Path
from typing import Literal

from .graph_source import is_graph_operation_source


def source_route(
    path: Path, *, entry: str | None
) -> tuple[Literal["graph", "package", "standalone"], Path | None]:
    """Graph syntax takes precedence. Single-file calculations stay standalone."""
    try:
        source = path.read_text(encoding="utf-8")
    except OSError:
        # Leave diagnostics to the original command handler.
        source = ""
    if is_graph_operation_source(source):
        return "graph", None
    if path.is_file():
        root = next((p for p in path.parents if (p / "reason.toml").is_file()), None)
        if root is not None:
            if entry is not None or any(line.lstrip().startswith("import ") for line in source.splitlines()):
                return "package", root
            files = (root / "src").rglob("*.rsn")
            if len(list(islice(files, 2))) == 2:
                return "package", root
    return "standalone", None
