"""Workspace Foundation indexing for ReasonScript projects.

This module implements the reasonscript-workspace/1.0 project model.  It is
kept separate from the existing multi-package toolchain workspace graph so
legacy build/run/check behavior can remain unchanged.
"""

from __future__ import annotations

import hashlib
import json
import re
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any

try:
    import tomllib
except ImportError:  # pragma: no cover
    import tomli as tomllib  # type: ignore[no-redef]

from toolchain.artifacts import write_artifact_directory
from frontend.diagnostics import diagnostics_document
from frontend.diagnostics import diagnostics_summary as canonical_diagnostics_summary

WORKSPACE_SCHEMA = "reasonscript-workspace/1.0"
SUPPORTED_SOURCE_EXTENSIONS = {".rsn", ".rs", ".py", ".toml", ".md", ".json", ".yaml", ".yml"}
IGNORED_DIRECTORIES = {
    ".git",
    "target",
    "node_modules",
    "__pycache__",
    "dist",
    "build",
    ".venv",
    "venv",
}
CANONICAL_DIRECTORIES = ("src", "examples", "tests", "artifacts", "docs", "scripts", ".github")
SUPPORTED_LANGUAGES = {"0.5", "0.7"}
SUPPORTED_WORKSPACE_VERSION = "1.0"
GENERATED_ARTIFACTS = (
    "workspace.json",
    "project_summary.json",
    "symbol_index.json",
    "dependency_graph.json",
    "diagnostics.json",
    "diagnostics_summary.json",
    "artifact_manifest.json",
    "artifact_summary.json",
    "workspace_validation.json",
)


_SYMBOL_PATTERN = re.compile(
    r"^\s*(?:(?P<visibility>pub|export)\s+)?(?P<kind>module|model|fn|function|struct|enum|calculation|goal|state|constraint)\s+"
    r"(?P<name>[A-Za-z_][A-Za-z0-9_]*)\b"
)
_IMPORT_PATTERN = re.compile(r"^\s*(?:import|use)\s+(?P<target>[A-Za-z_][A-Za-z0-9_.]*)")
_RUNTIME_PATTERN = re.compile(r"\bruntime\.([A-Za-z_][A-Za-z0-9_]*)")
_IDENTIFIER_PATTERN = re.compile(r"\b[A-Z][A-Za-z0-9_]*\b")
_COMMENT_PATTERN = re.compile(r"//.*$")


@dataclass(frozen=True)
class WorkspaceDiagnostic:
    code: str
    message: str
    severity: str = "ERROR"
    file: str | None = None
    line: int | None = None
    column: int | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "code": self.code,
            "message": self.message,
            "severity": self.severity,
            "file": self.file,
            "line": self.line,
            "column": self.column,
        }


def build_workspace_index(start: str | Path) -> dict[str, Any]:
    root = Path(start).resolve()
    if root.is_file():
        root = root.parent
    repository = not (root / "reason.toml").is_file() and (root / "reason.index.toml").is_file()
    manifest, diagnostics = _load_project_manifest(root, "reason.index.toml" if repository else "reason.toml")
    files, directories = _discover_paths(root, repository=repository)
    diagnostics.extend(_validate_layout(root))
    if repository:
        symbols, dependencies, errors = _index_repository(root, files, manifest)
    else:
        imports = _package_imports(root) if manifest.get("_package_manifest") else {}
        symbols, dependencies, errors = _index_scope(root, files, imports)
    diagnostics.extend(errors)
    modules = [symbol for symbol in symbols if symbol["kind"] == "module"]
    diagnostic_document = diagnostics_document([diagnostic.to_dict() for diagnostic in diagnostics])
    artifacts = [{"path": f"artifacts/{name}", "kind": "generated"} for name in GENERATED_ARTIFACTS]
    project_info = {
        "name": manifest.get("name", ""),
        "version": manifest.get("version", ""),
        "language": manifest.get("language", ""),
        "workspace": manifest.get("workspace", ""),
        "authors": manifest.get("authors", []),
        "license": manifest.get("license", ""),
        "description": manifest.get("description", ""),
        "repository": manifest.get("repository", ""),
        "edition": manifest.get("edition", "2026"),
        "runtime": manifest.get("runtime", "default"),
    }
    return {
        "schema": WORKSPACE_SCHEMA,
        "project_info": project_info,
        "directories": directories,
        "files": files,
        "modules": modules,
        "symbols": symbols,
        "dependencies": dependencies,
        "artifacts": artifacts,
        "diagnostics": diagnostic_document["diagnostics"],
    }


def workspace_summary(index: dict[str, Any]) -> dict[str, Any]:
    symbols = index.get("symbols", [])
    counts: dict[str, int] = {}
    for symbol in symbols if isinstance(symbols, list) else []:
        if isinstance(symbol, dict):
            kind = str(symbol.get("kind", ""))
            counts[kind] = counts.get(kind, 0) + 1
    dependencies = index.get("dependencies", {})
    edges = dependencies.get("edges", []) if isinstance(dependencies, dict) else []
    diagnostics = index.get("diagnostics", [])
    return {
        "schema": "reasonscript-project-summary/1.0",
        "project": index.get("project_info", {}).get("name", ""),
        "language": index.get("project_info", {}).get("language", ""),
        "workspace": index.get("project_info", {}).get("workspace", ""),
        "files": len(index.get("files", [])),
        "modules": counts.get("module", 0),
        "functions": counts.get("function", 0),
        "calculations": counts.get("calculation", 0),
        "symbols": len(symbols) if isinstance(symbols, list) else 0,
        "dependencies": len(edges) if isinstance(edges, list) else 0,
        "diagnostics": len(diagnostics) if isinstance(diagnostics, list) else 0,
    }


def stable_json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True) + "\n"


def write_workspace_artifacts(start: str | Path, out_dir: str | Path | None = None) -> dict[str, Any]:
    root = Path(start).resolve()
    if root.is_file():
        root = root.parent
    index = build_workspace_index(root)
    target = Path(out_dir).resolve() if out_dir is not None else root / "artifacts"
    summary = workspace_summary(index)
    diagnostic_document = {
        "version": "1.0",
        "schema": "reasonscript-diagnostics/1.0",
        "diagnostics": index["diagnostics"],
    }
    symbol_index = {
        "schema": "reasonscript-symbol-index/1.0",
        "symbols": index["symbols"],
        "diagnostics": [
            diagnostic for diagnostic in index["diagnostics"]
            if diagnostic.get("code") in {"WS-003", "WS-004"}
        ],
    }
    dependency_graph = index["dependencies"]
    validation = {
        "schema": "reasonscript-workspace-validation/1.0",
        "ok": not any(diagnostic.get("severity") == "ERROR" for diagnostic in index["diagnostics"]),
        "diagnostics": index["diagnostics"],
    }
    outputs = {
        "workspace.json": index,
        "project_summary.json": summary,
        "symbol_index.json": symbol_index,
        "dependency_graph.json": dependency_graph,
        "diagnostics.json": diagnostic_document,
        "diagnostics_summary.json": canonical_diagnostics_summary(diagnostic_document),
        "workspace_validation.json": validation,
    }
    if target.exists() and not target.is_dir():
        return {"out_dir": str(target), "artifacts": [], "index": index, "summary": summary}
    artifact_result = write_artifact_directory(
        target,
        outputs,
        generator="reason-workspace",
        language_version=str(index.get("project_info", {}).get("language") or "0.5"),
    )
    return {"out_dir": str(target), "artifacts": artifact_result["artifacts"], "index": index, "summary": summary}


def _load_project_manifest(root: Path, filename: str = "reason.toml") -> tuple[dict[str, Any], list[WorkspaceDiagnostic]]:
    path = root / filename
    diagnostics: list[WorkspaceDiagnostic] = []
    if not path.is_file():
        return {}, [WorkspaceDiagnostic("WS-001", f"Missing project manifest: {path}", file=filename)]
    try:
        with path.open("rb") as handle:
            data = tomllib.load(handle)
    except tomllib.TOMLDecodeError as error:
        return {}, [WorkspaceDiagnostic("WS-002", f"Invalid manifest: {error}", file=filename)]

    if isinstance(data.get("package"), dict):
        package = data["package"]
        compiler = data.get("compiler", {}) if isinstance(data.get("compiler"), dict) else {}
        runtime = data.get("runtime", {}) if isinstance(data.get("runtime"), dict) else {}
        manifest = {
            "_package_manifest": True,
            "name": package.get("name"),
            "version": package.get("version"),
            "language": compiler.get("language", compiler.get("language_core", "0.5")),
            "workspace": data.get("workspace", {}).get("version", SUPPORTED_WORKSPACE_VERSION)
            if isinstance(data.get("workspace"), dict) else SUPPORTED_WORKSPACE_VERSION,
            "runtime": runtime.get("name", runtime.get("backend", "default")),
        }
    else:
        manifest = dict(data)

    required = ("name", "version", "language", "workspace")
    for field in required:
        if not isinstance(manifest.get(field), str) or not manifest.get(field):
            diagnostics.append(WorkspaceDiagnostic("WS-002", f"Invalid manifest: missing string field '{field}'", file=filename))
    language = manifest.get("language")
    workspace_version = manifest.get("workspace")
    if isinstance(language, str) and language not in SUPPORTED_LANGUAGES:
        diagnostics.append(WorkspaceDiagnostic("WS-006", f"Unsupported language version: {language}", file=filename))
    if isinstance(workspace_version, str) and workspace_version != SUPPORTED_WORKSPACE_VERSION:
        diagnostics.append(
            WorkspaceDiagnostic("WS-007", f"Workspace version mismatch: {workspace_version}", file=filename)
        )
    if manifest.get("authors") is None:
        manifest["authors"] = []
    return manifest, diagnostics


def _index_scope(root: Path, files: list[dict[str, Any]], imports: dict[str, dict[str, str]]):
    symbols = _index_symbols(root, files, set(imports))
    graph = _build_dependency_graph(root, files, symbols, imports)
    errors = _validate_duplicates(symbols) + _validate_dependencies(graph)
    return symbols, graph, errors


def _index_repository(root: Path, files: list[dict[str, Any]], manifest: dict[str, Any]):
    scopes, imports, diagnostics = _repository_scopes(root, files, manifest)
    symbols, edges, defined = [], [], set()
    for scope, sources in scopes.items():
        local, graph, errors = _index_scope(root, sources, imports)
        diagnostics.extend(errors)
        symbols.extend(local)
        # Qualify only after local resolution. Runtime calls share a single namespace.
        prefix = scope + "::"
        defined.update(prefix + name for name in graph["defined_nodes"])
        for edge in graph["edges"]:
            target = edge["target"] if edge["kind"] == "runtime" else prefix + edge["target"]
            edges.append(_dependency_edge(prefix + edge["source"], target, edge["kind"], edge["file"], edge["line"]))
    return symbols, _dependency_graph(edges, defined), diagnostics


def _repository_scopes(root: Path, files: list[dict[str, Any]], manifest: dict[str, Any]):
    """Group by lexical path so shared source links retain their package identity."""
    diagnostics = []

    def directories(key: str) -> set[Path]:
        values = manifest.get(key, [])
        if not isinstance(values, list) or any(
            not isinstance(v, str) or not Path(v).parts or Path(v).is_absolute() or ".." in Path(v).parts
            for v in values
        ):
            diagnostics.append(WorkspaceDiagnostic("WS-002", f"Invalid relative directories: {key}", file="reason.index.toml"))
            return set()
        return {Path(v) for v in values}

    standalone, data = directories("standalone"), directories("data")
    scopes: dict[str, list[dict[str, Any]]] = {}
    packages = set()
    imports = {}
    for item in files:
        path = Path(item["path"])
        if path.name != "reason.toml" or data.intersection(path.parents):
            continue
        package = path.parent
        packages.add(package)
        member, errors = _load_project_manifest(root / package)
        for error in errors + _validate_layout(root / package):
            diagnostics.append(replace(error, file=(package / error.file).as_posix()))
        if member.get("_package_manifest"):
            for source, bindings in _package_imports(root / package).items():
                imports[(package / source).as_posix()] = bindings

    for item in files:
        if item["extension"] != ".rsn":
            continue
        path = Path(item["path"])
        if data.intersection(path.parents):
            continue
        package = next((parent for parent in path.parents if parent in packages), None)
        scope = package or (path if standalone.intersection(path.parents) else Path("."))
        scopes.setdefault(scope.as_posix(), []).append(item)
    return scopes, imports, diagnostics


def _discover_paths(root: Path, *, repository: bool = False) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Use the same traversal and exclusions for directory and file indexes."""
    files: list[dict[str, Any]] = []
    directories: list[dict[str, Any]] = []
    pending = [root] if root.is_dir() else []
    while pending:
        for path in pending.pop().iterdir():
            if path.is_dir():
                if path.name in IGNORED_DIRECTORIES:
                    continue
                if repository and (path.is_symlink() or (path / ".git").exists()):
                    continue
                relative = _relative_path(root, path)
                directories.append({"path": relative, "kind": _directory_kind(relative)})
                pending.append(path)
            elif path.suffix.lower() in SUPPORTED_SOURCE_EXTENSIONS and path.is_file():
                relative = _relative_path(root, path)
                files.append({
                    "path": relative,
                    "extension": path.suffix.lower(),
                    "kind": _file_kind(relative),
                    "bytes": path.stat().st_size,
                })
    files.sort(key=lambda item: item["path"])
    directories.sort(key=lambda item: item["path"])
    return files, directories


def _index_symbols(
    root: Path, files: list[dict[str, Any]], package_files: set[str]
) -> list[dict[str, Any]]:
    symbols: list[dict[str, Any]] = []
    for file_info in files:
        relative = str(file_info["path"])
        if Path(relative).suffix.lower() != ".rsn":
            continue
        path = root / relative
        current_module = Path(relative).stem
        for line_number, raw_line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
            line = _COMMENT_PATTERN.sub("", raw_line)
            match = _SYMBOL_PATTERN.match(line)
            if match is None or (match.group("visibility") and relative not in package_files):
                continue
            kind = "function" if match.group("kind") in {"fn", "function"} else match.group("kind")
            name = match.group("name")
            if kind == "model" and relative in package_files:
                kind = "module"
            if kind == "module":
                current_module = name
            column = match.start("name") + 1
            symbols.append({
                "id": _stable_id(kind, relative, name, line_number, column),
                "name": name,
                "kind": kind,
                "module": current_module,
                "file": relative,
                "line": line_number,
                "column": column,
                "visibility": "public",
            })
    return sorted(symbols, key=lambda item: (item["file"], item["line"], item["column"], item["kind"], item["name"]))


def _package_imports(root: Path) -> dict[str, dict[str, str]]:
    """Resolve qualified imports only inside the selected package source set."""
    from .manifest import Manifest, ManifestError
    from frontend.language_surface.namespace import NamespaceResolutionError, resolve_imports
    from .pipeline import PipelineError, parse_package_sources
    from .source_selection import SourceSelectionError, package_sources

    try:
        paths = package_sources(root, Manifest.load(root))
        program = parse_package_sources([(p.read_text(encoding="utf-8"), p) for p in paths])
        _, namespaces = resolve_imports(program, strict=False)
    except (ManifestError, SourceSelectionError, PipelineError, NamespaceResolutionError,
            OSError, tomllib.TOMLDecodeError):
        # Legacy layouts and incomplete sources must still be indexable.
        return {}
    imports = {}
    for namespace in namespaces.values():
        for binding in namespace.imports:
            target = ".".join(binding.node.path)
            # Keep the full unresolved name for WS-009. Never accept a
            # missing member solely because its package prefix exists.
            imports[target] = target if binding.external else namespaces[binding.namespace].module.name
    return {_relative_path(root, path): imports for path in paths}


def _build_dependency_graph(
    root: Path, files: list[dict[str, Any]], symbols: list[dict[str, Any]],
    package_imports: dict[str, dict[str, str]],
) -> dict[str, Any]:
    symbol_names = {symbol["name"] for symbol in symbols}
    symbol_by_name = {symbol["name"]: symbol for symbol in symbols}
    source_by_file = {symbol["file"]: symbol["name"] for symbol in symbols if symbol["kind"] == "module"}
    edges: list[dict[str, Any]] = []
    for file_info in files:
        relative = str(file_info["path"])
        if Path(relative).suffix.lower() != ".rsn":
            continue
        source = source_by_file.get(relative, relative)
        path = root / relative
        for line_number, raw_line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
            line = _COMMENT_PATTERN.sub("", raw_line)
            declaration = _SYMBOL_PATTERN.match(line)
            if relative in package_imports and declaration and declaration.group("kind") in {"module", "model"}:
                source = declaration.group("name")
            import_match = _IMPORT_PATTERN.match(line)
            if import_match is not None:
                name = import_match.group("target")
                target = package_imports.get(relative, {}).get(name, name.split(".")[0])
                edges.append(_dependency_edge(source, target, "import", relative, line_number))
            for runtime_match in _RUNTIME_PATTERN.finditer(line):
                edges.append(_dependency_edge(source, f"runtime.{runtime_match.group(1)}", "runtime", relative, line_number))
            for target in sorted(set(_IDENTIFIER_PATTERN.findall(line)) & symbol_names):
                if target == source:
                    continue
                target_symbol = symbol_by_name[target]
                if target_symbol["file"] == relative and target_symbol["line"] == line_number:
                    continue
                kind = "calculation" if target_symbol["kind"] == "calculation" else "module"
                edges.append(_dependency_edge(source, target, kind, relative, line_number))
    defined = {symbol["name"] for symbol in symbols} | set(source_by_file.values())
    return _dependency_graph(edges, defined)


def _dependency_graph(edges: list[dict[str, Any]], defined: set[str]) -> dict[str, Any]:
    unique = {(edge["source"], edge["target"], edge["kind"], edge["file"], edge["line"]): edge for edge in edges}
    graph_edges = sorted(unique.values(), key=lambda item: (item["source"], item["target"], item["kind"], item["file"], item["line"]))
    cycles = _find_cycles(graph_edges)
    return {
        "schema": "reasonscript-dependency-graph/1.0",
        "defined_nodes": sorted(defined),
        "nodes": sorted({edge["source"] for edge in graph_edges} | {edge["target"] for edge in graph_edges}),
        "edges": graph_edges,
        "cycles": cycles,
    }


def _dependency_edge(source: str, target: str, kind: str, file: str, line: int) -> dict[str, Any]:
    return {
        "id": _stable_id("dependency", source, target, kind, file, line),
        "source": source,
        "target": target,
        "kind": kind,
        "file": file,
        "line": line,
    }


def _find_cycles(edges: list[dict[str, Any]]) -> list[list[str]]:
    graph: dict[str, set[str]] = {}
    for edge in edges:
        graph.setdefault(str(edge["source"]), set()).add(str(edge["target"]))
        graph.setdefault(str(edge["target"]), set())
    cycles: set[tuple[str, ...]] = set()
    for start in sorted(graph):
        _visit_cycle(start, start, graph, [], cycles)
    return [list(cycle) for cycle in sorted(cycles)]


def _visit_cycle(
    start: str,
    current: str,
    graph: dict[str, set[str]],
    path: list[str],
    cycles: set[tuple[str, ...]],
) -> None:
    if current in path:
        return
    path = [*path, current]
    for target in sorted(graph[current]):
        if target == start:
            cycles.add(_canonical_cycle([*path, start]))
        elif target in graph and len(path) < len(graph):
            _visit_cycle(start, target, graph, path, cycles)


def _canonical_cycle(cycle: list[str]) -> tuple[str, ...]:
    body = cycle[:-1]
    rotations = [tuple(body[index:] + body[:index] + [body[index]]) for index in range(len(body))]
    return min(rotations)


def _validate_layout(root: Path) -> list[WorkspaceDiagnostic]:
    diagnostics: list[WorkspaceDiagnostic] = []
    for name in CANONICAL_DIRECTORIES:
        path = root / name
        if path.exists() and not path.is_dir():
            code = "WS-010" if name == "artifacts" else "WS-008"
            diagnostics.append(WorkspaceDiagnostic(code, f"Invalid project layout: {name} must be a directory", file=name))
    return diagnostics


def _validate_duplicates(symbols: list[dict[str, Any]]) -> list[WorkspaceDiagnostic]:
    diagnostics: list[WorkspaceDiagnostic] = []
    modules: dict[str, dict[str, Any]] = {}
    all_symbols: dict[tuple[str, str, str], dict[str, Any]] = {}
    for symbol in symbols:
        if symbol["kind"] == "module":
            previous = modules.get(symbol["name"])
            if previous is not None:
                diagnostics.append(_duplicate_diagnostic("WS-003", "Duplicate module", symbol, previous))
            modules[symbol["name"]] = symbol
        key = (str(symbol.get("module", "")), symbol["kind"], symbol["name"])
        previous = all_symbols.get(key)
        if previous is not None:
            diagnostics.append(_duplicate_diagnostic("WS-004", "Duplicate symbol", symbol, previous))
        all_symbols[key] = symbol
    return diagnostics


def _duplicate_diagnostic(code: str, label: str, symbol: dict[str, Any], previous: dict[str, Any]) -> WorkspaceDiagnostic:
    return WorkspaceDiagnostic(
        code,
        f"{label}: {symbol['name']} also declared at {previous['file']}:{previous['line']}",
        file=str(symbol["file"]),
        line=int(symbol["line"]),
        column=int(symbol["column"]),
    )


def _validate_dependencies(dependencies: dict[str, Any]) -> list[WorkspaceDiagnostic]:
    diagnostics: list[WorkspaceDiagnostic] = []
    nodes = set(dependencies.get("defined_nodes", []))
    for edge in dependencies.get("edges", []):
        target = edge.get("target")
        if isinstance(target, str) and target.startswith("runtime."):
            continue
        if target not in nodes:
            diagnostics.append(
                WorkspaceDiagnostic(
                    "WS-009",
                    f"Broken source reference: {target}",
                    file=edge.get("file"),
                    line=edge.get("line"),
                )
            )
    for cycle in dependencies.get("cycles", []):
        diagnostics.append(WorkspaceDiagnostic("WS-005", f"Circular dependency: {' -> '.join(cycle)}", file="workspace"))
    return diagnostics


def _directory_kind(relative: str) -> str:
    first = relative.split("/", 1)[0]
    if first in CANONICAL_DIRECTORIES:
        return first.lstrip(".")
    return "unknown"


def _file_kind(relative: str) -> str:
    first = relative.split("/", 1)[0]
    if first == "examples":
        return "example"
    if first == "tests":
        return "test"
    if first == "docs":
        return "documentation"
    if first == "artifacts":
        return "artifact"
    if first == "scripts":
        return "script"
    if first == "src":
        return "source"
    return "manifest" if relative == "reason.toml" else "source"


def _relative_path(root: Path, path: Path) -> str:
    # Index the entry in this workspace, even when a shared source is symlinked.
    return path.absolute().relative_to(root.resolve()).as_posix()


def _stable_id(*parts: object) -> str:
    payload = "\x1f".join(str(part) for part in parts)
    return hashlib.sha256(payload.encode("utf-8")).hexdigest()[:16]
