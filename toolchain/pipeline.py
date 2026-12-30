"""Shared compilation pipeline used by build, run, check, and test commands."""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Any

from frontend.language_surface.integration import compile_program, project_program
from frontend.language_surface.namespace import NamespaceResolutionError, resolve_program
from frontend.language_surface.nodes import ProgramNode
from frontend.language_surface.parser import SurfaceSyntaxError, parse, parse_unresolved
from frontend.language_surface.validation import SurfaceValidationError


class PipelineError(Exception):
    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


@dataclass
class PipelineResult:
    source_path: Path
    surface_ast: Any
    reason_irs: tuple[dict[str, Any], ...]

    def metadata_for(self, ir: dict[str, Any]) -> dict[str, Any]:
        ir_metadata = ir.get("metadata", {})
        return {
            "package": ir.get("package", ir_metadata.get("package")),
            "module": ir.get("module", ir_metadata.get("module")),
            "runtime_calls": ir.get("runtime_calls", []),
            "reasoning_declarations": ir.get("reasoning_declarations", {}),
        }


def compile_source(source: str, path: Path) -> PipelineResult:
    """Run Source → Lexer → Parser → AST → Validation → Semantic AST → Reason IR."""
    try:
        program = parse(source)
    except SurfaceSyntaxError as e:
        raise PipelineError("SyntaxError", str(e)) from e

    try:
        reason_irs = compile_program(program)
    except (SurfaceValidationError, NamespaceResolutionError) as e:
        raise PipelineError("ValidationError", str(e)) from e
    except Exception as e:
        raise PipelineError("CompilerError", str(e)) from e

    return PipelineResult(
        source_path=path,
        surface_ast=program,
        reason_irs=reason_irs,
    )


def validate_source(source: str, _path: Path) -> None:
    """Run Lexer → Parser → Validation → Semantic Validation only (no IR)."""
    try:
        program = parse(source)
    except SurfaceSyntaxError as e:
        raise PipelineError("SyntaxError", str(e)) from e

    try:
        project_program(program)
    except (SurfaceValidationError, NamespaceResolutionError) as e:
        raise PipelineError("ValidationError", str(e)) from e
    except Exception as e:
        raise PipelineError("CompilerError", str(e)) from e


def compile_package_sources(sources: list[tuple[str, Path]]) -> PipelineResult:
    """Compile every source in a package as one closed module graph."""
    program = _package_program(sources)
    try:
        reason_irs = compile_program(program)
    except (SurfaceValidationError, NamespaceResolutionError) as e:
        raise PipelineError("ValidationError", str(e)) from e
    except Exception as e:
        raise PipelineError("CompilerError", str(e)) from e
    return PipelineResult(sources[0][1], program, reason_irs)


def validate_package_sources(sources: list[tuple[str, Path]]) -> None:
    """Validate every source in a package against the complete module graph."""
    program = _package_program(sources)
    try:
        project_program(program)
    except (SurfaceValidationError, NamespaceResolutionError) as e:
        raise PipelineError("ValidationError", str(e)) from e
    except Exception as e:
        raise PipelineError("CompilerError", str(e)) from e


def parse_package_sources(sources: list[tuple[str, Path]]) -> ProgramNode:
    """Merge sources under the package name declared in the language."""
    if not sources:
        raise PipelineError("SyntaxError", "package has no source files")
    try:
        units = [parse_unresolved(source) for source, _path in sources]
        packages = {unit.package.name for unit in units if unit.package is not None}
        if len(packages) > 1:
            raise PipelineError(
                "SyntaxError", "PV-2 package declaration conflicts across source files"
            )
        package = next((unit.package for unit in units if unit.package is not None), None)
        return ProgramNode(
            tuple(module for unit in units for module in unit.modules), package
        )
    except SurfaceSyntaxError as e:
        raise PipelineError("SyntaxError", str(e)) from e
    except (SurfaceValidationError, NamespaceResolutionError) as e:
        raise PipelineError("ValidationError", str(e)) from e


def _package_program(sources: list[tuple[str, Path]]) -> ProgramNode:
    from frontend.language_surface.validation import validate

    try:
        program, _ = resolve_program(parse_package_sources(sources))
        validate(program)
    except (SurfaceValidationError, NamespaceResolutionError) as error:
        raise PipelineError("ValidationError", str(error)) from error
    return program
