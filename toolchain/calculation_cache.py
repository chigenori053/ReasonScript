"""Validated standalone calculations. Cache only optimized JSON IR."""
from __future__ import annotations

import hashlib
import json
import os
import sys
import tempfile
from functools import lru_cache
from pathlib import Path

_LIMIT = 32 << 20


@lru_cache(maxsize=1)
def _compiler():
    from .compiled_ir import COLLECTION_LIBRARY
    root = Path(__file__).resolve().parents[1]
    digest = hashlib.sha256(sys.version.encode())
    for tree in ("frontend", "toolchain"):
        for path in sorted((root / tree).rglob("*.py")):
            digest.update(str(path.relative_to(root)).encode())
            digest.update(path.read_bytes())
    digest.update((root / COLLECTION_LIBRARY).read_bytes())
    return digest.digest()


def _path(source, mode):
    raw = os.environ.get("REASONSCRIPT_IR_CACHE_DIR")
    if not raw or not os.path.isabs(raw) or os.name != "posix":
        return None
    directory = Path(raw)
    try:
        directory.mkdir(parents=True, mode=0o700, exist_ok=True)
        info = directory.lstat()
        if directory.is_symlink() or info.st_uid != os.getuid() or info.st_mode & 0o077:
            return None
        key = hashlib.sha256(_compiler() + mode.encode() + b"\0" + source.encode()).hexdigest()
        return directory / (key + ".ir.json")
    except OSError:
        return None


def _read(path):
    try:
        if path.is_symlink() or not path.is_file() or path.stat().st_size > _LIMIT:
            return None
        with path.open("rb") as file:
            checksum, _, data = file.read(_LIMIT + 1).partition(b"\n")
        if hashlib.sha256(path.stem.encode() + data).hexdigest().encode() != checksum:
            return None
        document = json.loads(data)
        if isinstance(document, dict) and isinstance(document.get("functions"), list):
            return document
    except (OSError, ValueError, RecursionError):
        pass
    return None


def _save(path, ir):
    data = json.dumps(ir, separators=(",", ":")).encode()
    if len(data) + 65 > _LIMIT:
        return
    checksum = hashlib.sha256(path.stem.encode() + data).hexdigest().encode()
    tmp = None
    try:
        with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as f:
            tmp = Path(f.name)
            f.write(checksum + b"\n" + data)
        tmp.replace(path)
    except OSError:
        if tmp:
            tmp.unlink(missing_ok=True)


def compile_calculation(source, mode, previous=None):
    if previous and previous[:2] == (source, mode):
        return previous[2], "memory"
    path = _path(source, mode)
    if path and (doc := _read(path)) is not None:
        return doc, "disk"
    from frontend.language_surface.integration import compile_program
    from frontend.language_surface.nodes import CalculationNode
    from frontend.language_surface.parser import parse
    from frontend.computation_ir.compilation import compile_ir

    program = parse(source)
    if not any(isinstance(item, CalculationNode) for module in program.modules for item in module.body):
        raise ValueError("resident execution requires a calculation")
    compile_program(program)
    doc = compile_ir(program)
    if path:
        _save(path, doc)
    return doc, "miss"
