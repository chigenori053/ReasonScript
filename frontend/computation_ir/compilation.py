"""Shared AST to optimized IR conversion. Callers own validation and publication."""
from __future__ import annotations

from typing import TYPE_CHECKING, Any

from .lowering import lower_program
from .optimizer import optimize_program

if TYPE_CHECKING:
    from frontend.language_surface.nodes import ProgramNode


def compile_ir(program: ProgramNode) -> dict[str, Any]:
    return optimize_program(lower_program(program))
