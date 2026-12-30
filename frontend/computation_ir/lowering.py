"""Lower surface AST to reason-computation-ir/0.2 basic blocks.

Tuples, maps and sets use array storage. Type information selects the
operations that need shared collection routines before types are erased.
Unsupported expressions raise LoweringError.
"""

from __future__ import annotations

import json
import math
from pathlib import Path
from dataclasses import dataclass, field, fields, is_dataclass, replace
from typing import Any

from frontend.language_surface.nodes import (
    ArrayLiteralNode,
    MapLiteralNode,
    MapTypeNode,
    SetLiteralNode,
    SetTypeNode,
    TupleLiteralNode,
    TupleTypeNode,
    Visibility,
    AssignmentStatementNode,
    BinaryExpressionNode,
    BooleanLiteralNode,
    BreakStatementNode,
    CalculationNode,
    CallExpressionNode,
    ComparisonExpressionNode,
    ConstStatementNode,
    ContinueStatementNode,
    DefaultPatternNode,
    EnumDeclarationNode,
    EnumValuePatternNode,
    EnumVariantReferenceNode,
    ExpressionNode,
    ExpressionStatementNode,
    FieldAssignmentStatementNode,
    FloatLiteralNode,
    ForStatementNode,
    FunctionDeclarationNode,
    GoalNode,
    IdentifierNode,
    IdentifierPatternNode,
    IfStatementNode,
    IndexAccessNode,
    IndexAssignmentStatementNode,
    IntegerLiteralNode,
    LetStatementNode,
    LiteralPatternNode,
    LogicalExpressionNode,
    LoopStatementNode,
    MatchStatementNode,
    MemberAccessNode,
    NoneLiteralNode,
    NullLiteralNode,
    OptionalPatternNode,
    OptionalValuePatternNode,
    OrPatternNode,
    ParenthesizedExpressionNode,
    ProgramNode,
    QualifiedIdentifierNode,
    QualifiedPatternNode,
    RangePatternNode,
    ReasonGraphDeclarationNode,
    ResultStatementNode,
    ReasonObjectBindingNode,
    ReturnStatementNode,
    RuntimeCallExpressionNode,
    RuntimeCallKind,
    SomeExpressionNode,
    StateDeclarationNode,
    ConstraintNode,
    ExecutionPlanDeclarationNode,
    StringLiteralNode,
    StructBindingPatternNode,
    StructLiteralNode,
    StructPatternNode,
    UnaryExpressionNode,
    WhileStatementNode,
    WildcardPatternNode,
)
from frontend.relation.integration import predicate_binding, relation_call_name
from frontend.foundation.integration import foundation_call_name
from frontend.string.integration import string_call_name
from frontend.tensor.integration import tensor_call_name
from frontend.tensor.optimizers import optimizer_call_name
from frontend.vision.integration import vision_call_name
from frontend.console.integration import console_call_name

from .schema import SCHEMA

_SCALAR_CAST_NAMES = {"float", "int"}
_INT_MIN = -(2**63)
_INT_MAX = 2**63 - 1
_ASSERT_NAMES = {"assert", "assert_eq"}


class LoweringError(ValueError):
    def __init__(self, code: str, message: str):
        self.code = code
        super().__init__(f"{code}: {message}")


@dataclass(frozen=True)
class _Scope:
    """Compile-time name resolution passed down to every `_lower_expression` call.

    `functions` mirrors `integrated_computation_runtime.py`'s per-module
    `functions` dict (unqualified name -> canonical id, rebuilt per
    module so a local `fn float`/`fn int` can shadow the builtin cast).
    `enums` is flat and program-wide (enum names aren't module-qualified
    anywhere else in this runtime either, e.g. `StructLiteralNode.type_name`)
    -- it's how `_lower_expression` tells `Color.Red` (an enum variant
    reference) apart from `point.x` (a struct field access), both of which
    parse to the same `MemberAccessNode` shape.
    """

    functions: dict[str, str]
    enums: dict[str, frozenset[str]]
    bindings: frozenset[str] = frozenset()
    collection_types: dict[int, Any] = field(default_factory=dict)
    helpers: set[str] = field(default_factory=set)

    def call_helper(self, name, *args):
        target = f"__native.collections::{name}"
        self.helpers.add(f"fn.{target}")
        return {"op": "call_function", "native_collection": True, "name": target, "arguments": list(args)}


def _uses_collections(value):
    if isinstance(value, (TupleLiteralNode, MapLiteralNode, SetLiteralNode,
                          TupleTypeNode, MapTypeNode, SetTypeNode)):
        return True
    if is_dataclass(value):
        return any(_uses_collections(getattr(value, f.name)) for f in fields(value))
    if isinstance(value, dict):
        return any(map(_uses_collections, value.values()))
    return isinstance(value, (tuple, list)) and any(map(_uses_collections, value))


def _int(value):
    return {"op": "const", "kind": "int", "value": value}


def lower_program(program: ProgramNode) -> dict[str, Any]:
    """Lower every function and calculation in every module to IR Functions.

    Returns a `reason-computation-ir/0.2` Program document (plain dict).
    Calculation bodies are lowered in module order, each into its own
    Function whose id is the calculation name (mirroring the scoping the
    AST evaluator already uses, e.g. `f"fn.{name}"` for user functions).
    """
    types = {}
    helpers = set()
    if _uses_collections(program):
        from frontend.language_surface.validation import collection_types
        program, types = collection_types(program)
    functions: list[dict[str, Any]] = []
    calculation_ids: list[str] = []
    reason_object_bindings: list[dict[str, Any]] = []
    reasoning_bindings: dict[str, str] = {}
    package_name = program.package.name if program.package is not None else None
    # Flat and program-wide (not per-module, unlike `declared_function_names`
    # below): mirrors how `RuntimeStruct.type_name`/`StructLiteralNode.type_name`
    # already treat declared type names as a single global namespace, so
    # `Color.Red` resolves the same way regardless of which module
    # references it.
    declared_enums: dict[str, frozenset[str]] = {
        item.name: frozenset(value.name for value in item.values)
        for module in program.modules
        for item in module.body
        if isinstance(item, EnumDeclarationNode)
    }
    for module in program.modules:
        reason_object_bindings.extend({
            "name": item.name,
            "source_path": item.source_path,
            "resource_root": item.resource_root,
            "load_mode": item.load_mode,
            "expected_object_id": item.expected_object_id,
        } for item in module.body if isinstance(item, ReasonObjectBindingNode))
        for item in module.body:
            if isinstance(item, (
                GoalNode,
                StateDeclarationNode,
                ConstraintNode,
                ReasonGraphDeclarationNode,
                ExecutionPlanDeclarationNode,
            )):
                reasoning_bindings[item.name] = item.name
        declared_function_nodes = tuple(
            item for item in module.body if isinstance(item, FunctionDeclarationNode)
        )
        # Scoped per module, mirroring integrated_computation_runtime.py's
        # `functions` dict, which is likewise rebuilt per module: a bare
        # `float`/`int` call only resolves to the builtin cast when it
        # isn't shadowed by a `fn float`/`fn int` declared in this module.
        module_namespace = f"{package_name}.{module.name}" if package_name else module.name
        declared_function_names = {
            item.name: f"{module_namespace}::{item.name}"
            for item in declared_function_nodes
        }
        scope = _Scope(declared_function_names, declared_enums, collection_types=types, helpers=helpers)
        for item in declared_function_nodes:
            functions.append(
                _lower_function(
                    f"fn.{declared_function_names[item.name]}",
                    item.parameters,
                    item.body,
                    scope,
                    public=item.visibility != Visibility.PRIVATE,
                )
            )
        for item in module.body:
            if isinstance(item, CalculationNode):
                functions.append(
                    _lower_function(item.name, (), item.body, scope)
                )
                calculation_ids.append(item.name)
    if helpers:
        library = json.loads(Path(__file__).with_name("collection_helpers.json").read_text(encoding="utf-8"))
        functions.extend(f for f in library if f["id"] in helpers)
    from .input_abi import input_contract
    return {
        "input_abi": input_contract(program),
        "schema": SCHEMA,
        "runtime_abi": "reasonscript-runtime/1.0",
        "package": program.package.name if program.package is not None else None,
        "calculations": calculation_ids,
        "functions": functions,
        "reason_object_bindings": reason_object_bindings,
        "reasoning_bindings": reasoning_bindings,
        "tensor_contract_version": "0.2",
    }


def _lower_function(
    function_id: str,
    parameters: tuple[Any, ...],
    body: tuple[Any, ...],
    scope: _Scope,
    *, public: bool = False,
) -> dict[str, Any]:
    names = set(scope.bindings) | {_parameter_name(parameter) for parameter in parameters}

    def collect(value: Any) -> None:
        if isinstance(value, (LetStatementNode, ConstStatementNode)):
            names.add(value.identifier)
        if isinstance(value, ForStatementNode):
            names.add(value.iterator)
        if is_dataclass(value):
            for member in fields(value):
                collect(getattr(value, member.name))
        elif isinstance(value, tuple):
            for item in value:
                collect(item)

    collect(body)
    scope = replace(scope, bindings=frozenset(names))
    trace_scope = (
        f"fn.{function_id.rsplit('::', 1)[-1]}"
        if function_id.startswith("fn.")
        else function_id
    )
    builder = _BlockBuilder(
        function_id,
        declared_functions=scope,
        trace_scope=trace_scope,
    )
    entry = builder.new_block("entry")
    builder.enter(entry)
    if public:
        for param in parameters:
            if isinstance(param, dict) and isinstance(param["type"], (MapTypeNode, SetTypeNode)):
                name = param["name"]
                check = "keys" if isinstance(param["type"], MapTypeNode) else "items"
                builder.emit({"op": "assign", "target": name,
                              "expr": scope.call_helper(check, {"op": "local", "name": name})})
    _lower_statements(body, builder, loop=None)
    if builder.current_terminator() is None:
        # Falling off the end without `result`/`return` is a distinct
        # outcome from either: for a calculation it's not an error (the
        # AST evaluator just never assigns anything to `calculations[name]`
        # in that case), but for a plain function it must become
        # RT-CALL-004. The IR itself can't tell which kind of Function
        # this is, so it reports this as a well-known trap code and lets
        # the interpreter's caller (calculation loop vs. call_function)
        # decide what it means.
        builder.terminate({
            "kind": "trap",
            "code": "IR-NO-VALUE",
            "message": f"{function_id} completed without result/return",
        })
    return {
        "id": function_id,
        "parameters": [_parameter_name(parameter) for parameter in parameters],
        "entry_block": entry,
        "blocks": builder.finish(),
    }


def _parameter_name(parameter: Any) -> str:
    return parameter["name"] if isinstance(parameter, dict) else str(parameter)


@dataclass
class _LoopTargets:
    continue_target: str
    break_target: str
    trace_loop_id: str


@dataclass
class _BlockBuilder:
    function_id: str
    blocks: dict[str, dict[str, Any]] = field(default_factory=dict)
    order: list[str] = field(default_factory=list)
    counter: int = 0
    current_id: str | None = None
    declared_functions: _Scope = field(default_factory=lambda: _Scope({}, {}))
    trace_scope: str = ""

    def new_block(self, hint: str) -> str:
        self.counter += 1
        block_id = f"{self.function_id}.{hint}_{self.counter}"
        self.blocks[block_id] = {"id": block_id, "instructions": [], "terminator": None}
        self.order.append(block_id)
        return block_id

    def enter(self, block_id: str) -> None:
        self.current_id = block_id

    def current_terminator(self) -> Any:
        return self.blocks[self.current_id]["terminator"]

    def emit(self, instruction: dict[str, Any]) -> None:
        if self.current_terminator() is not None:
            return  # dead code after a terminator-producing statement
        self.blocks[self.current_id]["instructions"].append(instruction)

    def terminate(self, terminator: dict[str, Any]) -> None:
        if self.current_terminator() is not None:
            return
        self.blocks[self.current_id]["terminator"] = terminator

    def jump_to(self, block_id: str) -> None:
        self.terminate({"kind": "jump", "target": block_id})

    def finish(self) -> list[dict[str, Any]]:
        for block_id in self.order:
            if self.blocks[block_id]["terminator"] is None:
                # Unreachable/empty tail block (e.g. after an if/else
                # where every branch already terminated): give it a Trap
                # so the interpreter never falls off the end silently.
                self.blocks[block_id]["terminator"] = {
                    "kind": "trap",
                    "code": "IR-UNREACHABLE",
                    "message": "block has no terminator",
                }
        return [self.blocks[block_id] for block_id in self.order]


def _lower_statements(
    statements: tuple[Any, ...],
    builder: _BlockBuilder,
    *,
    loop: _LoopTargets | None,
) -> None:
    for statement in statements:
        if builder.current_terminator() is not None:
            return  # rest of this statement list is unreachable
        _lower_statement(statement, builder, loop=loop)


def _lower_statement(statement: Any, builder: _BlockBuilder, *, loop: _LoopTargets | None) -> None:
    declared_functions = builder.declared_functions
    if isinstance(statement, (LetStatementNode, ConstStatementNode)):
        builder.emit({
            "op": "assign",
            "target": statement.identifier,
            "expr": _lower_expression(statement.expression, declared_functions),
        })
        return
    if isinstance(statement, AssignmentStatementNode):
        builder.emit({
            "op": "assign",
            "target": statement.target,
            "expr": _lower_expression(statement.expression, declared_functions),
        })
        return
    if isinstance(statement, IndexAssignmentStatementNode):
        target = _unwrap(statement.target)
        if not isinstance(target, IndexAccessNode):
            raise LoweringError("IR-LOWER-001", "invalid index assignment target")
        place = _lower_expression(target, declared_functions)
        builder.emit({
            "op": "index_assign",
            "collection": place["collection"],
            "index": place["index"],
            "expr": _lower_expression(statement.expression, declared_functions),
        })
        return
    if isinstance(statement, FieldAssignmentStatementNode):
        target = _unwrap(statement.target)
        if not isinstance(target, MemberAccessNode):
            raise LoweringError("IR-LOWER-002", "invalid field assignment target")
        builder.emit({
            "op": "field_assign",
            "object": _lower_expression(target.object, declared_functions),
            "member": target.member,
            "expr": _lower_expression(statement.expression, declared_functions),
        })
        return
    if isinstance(statement, ResultStatementNode):
        builder.terminate({"kind": "result", "value": _lower_expression(statement.expression, declared_functions)})
        return
    if isinstance(statement, ReturnStatementNode):
        builder.terminate({"kind": "return", "value": _lower_expression(statement.expression, declared_functions)})
        return
    if isinstance(statement, ExpressionStatementNode):
        builder.emit({"op": "expr", "expr": _lower_expression(statement.expression, declared_functions)})
        return
    if isinstance(statement, BreakStatementNode):
        if loop is None:
            raise LoweringError("IR-LOWER-003", "break outside of a loop")
        builder.emit({"op": "trace_loop_end", "loop_id": loop.trace_loop_id, "break_triggered": True, "continue_triggered": False})
        builder.jump_to(loop.break_target)
        return
    if isinstance(statement, ContinueStatementNode):
        if loop is None:
            raise LoweringError("IR-LOWER-004", "continue outside of a loop")
        builder.emit({"op": "trace_loop_end", "loop_id": loop.trace_loop_id, "break_triggered": False, "continue_triggered": True})
        builder.jump_to(loop.continue_target)
        return
    if isinstance(statement, IfStatementNode):
        _lower_if(statement, builder, loop=loop)
        return
    if isinstance(statement, WhileStatementNode):
        _lower_while(statement, builder, loop=loop)
        return
    if isinstance(statement, LoopStatementNode):
        _lower_loop(statement, builder)
        return
    if isinstance(statement, ForStatementNode):
        _lower_for(statement, builder)
        return
    if isinstance(statement, MatchStatementNode):
        _lower_match(statement, builder, loop=loop)
        return
    raise LoweringError("IR-LOWER-005", f"unsupported statement: {type(statement).__name__}")


def _lower_match(statement: MatchStatementNode, builder: _BlockBuilder, *, loop: _LoopTargets | None) -> None:
    declared_functions = builder.declared_functions
    if builder.current_terminator() is not None:
        return
    entry_block = builder.current_id
    assert entry_block is not None
    merge = builder.new_block("match_merge")
    subject = _lower_expression(statement.expression, declared_functions)
    arms: list[dict[str, Any]] = []
    for arm in statement.arms:
        arm_block = builder.new_block("match_arm")
        builder.enter(arm_block)
        _lower_statements(arm.body, builder, loop=loop)
        if builder.current_terminator() is None:
            builder.jump_to(merge)
        arms.append({
            "pattern": _lower_pattern(arm.pattern.pattern),
            "guard": (
                _lower_expression(arm.guard, declared_functions)
                if arm.guard is not None
                else None
            ),
            "target": arm_block,
        })
    # Every arm body above was lowered into its own fresh block while
    # `builder`'s current block kept moving forward; only now, with every
    # arm block built (and their bodies' own control flow -- including
    # nested match/if -- already resolved), do we come back and terminate
    # the block the match statement actually started in with the `match`
    # dispatch itself (mirroring `_lower_if`'s deferred `branch`
    # terminator, but for an N-way dispatch instead of 2-way).
    builder.enter(entry_block)
    builder.terminate({"kind": "match", "subject": subject, "arms": arms})
    builder.enter(merge)


def _lower_pattern(pattern: Any) -> dict[str, Any]:
    if isinstance(pattern, (WildcardPatternNode, DefaultPatternNode)):
        return {"kind": "wildcard"}
    if isinstance(pattern, IdentifierPatternNode):
        return {"kind": "binding", "name": pattern.name}
    if isinstance(pattern, StructBindingPatternNode):
        return {"kind": "binding", "name": pattern.binding}
    if isinstance(pattern, LiteralPatternNode):
        return {"kind": "literal", **_lower_pattern_literal(pattern.value)}
    if isinstance(pattern, RangePatternNode):
        return {
            "kind": "range",
            "lower": pattern.lower.value,
            "upper": pattern.upper.value,
            "lower_inclusive": pattern.lower_inclusive,
            "upper_inclusive": pattern.upper_inclusive,
        }
    if isinstance(pattern, EnumValuePatternNode):
        return {
            "kind": "enum_value",
            "enum_name": pattern.enum_name,
            "variant_name": pattern.value_name,
        }
    if isinstance(pattern, QualifiedPatternNode):
        return {
            "kind": "enum_value",
            "enum_name": pattern.namespace,
            "variant_name": pattern.identifier,
        }
    if isinstance(pattern, OptionalPatternNode):
        if pattern.kind == "Some":
            inner = (
                {"kind": "binding", "name": pattern.binding}
                if pattern.binding is not None
                else {"kind": "wildcard"}
            )
            return {"kind": "optional_some", "pattern": inner}
        return {"kind": "optional_none"}
    if isinstance(pattern, OptionalValuePatternNode):
        if pattern.kind == "Some":
            return {"kind": "optional_some", "pattern": _lower_pattern(pattern.pattern)}
        return {"kind": "optional_none"}
    if isinstance(pattern, StructPatternNode):
        return {
            "kind": "struct",
            "type_name": pattern.type_name,
            "fields": {
                field.field_name: _lower_pattern(field.pattern)
                for field in pattern.fields
            },
        }
    if isinstance(pattern, OrPatternNode):
        return {
            "kind": "or",
            "alternatives": [_lower_pattern(alternative) for alternative in pattern.alternatives],
        }
    raise LoweringError("IR-LOWER-012", f"unsupported pattern: {type(pattern).__name__}")


def _lower_pattern_literal(value: Any) -> dict[str, Any]:
    if isinstance(value, IntegerLiteralNode):
        return {"value_kind": "int", "value": value.value}
    if isinstance(value, FloatLiteralNode):
        return {"value_kind": "float", "value": value.value}
    if isinstance(value, BooleanLiteralNode):
        return {"value_kind": "bool", "value": value.value}
    if isinstance(value, StringLiteralNode):
        return {"value_kind": "string", "value": value.value}
    if isinstance(value, NullLiteralNode):
        return {"value_kind": "null", "value": None}
    raise LoweringError(
        "IR-LOWER-012", f"unsupported literal pattern value: {type(value).__name__}"
    )


def _lower_if(statement: IfStatementNode, builder: _BlockBuilder, *, loop: _LoopTargets | None) -> None:
    declared_functions = builder.declared_functions
    merge = builder.new_block("if_merge")
    branches = [(statement.condition, statement.body)]
    branches.extend((branch.condition, branch.body) for branch in statement.elif_branches)

    def lower_chain(index: int) -> None:
        if index >= len(branches):
            # `builder`'s current block is already the block the previous
            # branch's `else` edge points to (either `next_block` from the
            # last iteration, or the entry block if there were no
            # elif/else at all) -- lower the else body directly into it
            # rather than creating a fresh, never-entered block.
            if statement.else_branch is not None:
                _lower_statements(statement.else_branch.body, builder, loop=loop)
                if builder.current_terminator() is None:
                    builder.jump_to(merge)
            else:
                builder.jump_to(merge)
            return
        condition, body = branches[index]
        then_block = builder.new_block("then")
        next_block = builder.new_block("elif_check") if index + 1 < len(branches) or statement.else_branch is not None else merge
        builder.terminate({
            "kind": "branch",
            "condition": _lower_expression(condition, declared_functions),
            "then": then_block,
            "else": next_block,
        })
        builder.enter(then_block)
        _lower_statements(body, builder, loop=loop)
        if builder.current_terminator() is None:
            builder.jump_to(merge)
        if next_block != merge:
            builder.enter(next_block)
            lower_chain(index + 1)

    entry_needs_jump = builder.current_terminator() is not None
    if entry_needs_jump:
        return
    lower_chain(0)
    builder.enter(merge)


def _lower_while(statement: WhileStatementNode, builder: _BlockBuilder, *, loop: _LoopTargets | None) -> None:
    declared_functions = builder.declared_functions
    cond_block = builder.new_block("while_cond")
    body_block = builder.new_block("while_body")
    after_block = builder.new_block("while_after")
    loop_id = f"{builder.trace_scope}.while"
    trace_counter = f"__trace_iteration_{builder.counter}__"
    builder.emit({"op": "assign", "target": trace_counter, "expr": {"op": "const", "kind": "int", "value": 0}})
    builder.jump_to(cond_block)
    builder.enter(cond_block)
    builder.terminate({
        "kind": "branch",
        "condition": _lower_expression(statement.condition, declared_functions),
        "then": body_block,
        "else": after_block,
    })
    builder.enter(body_block)
    builder.emit({"op": "trace_loop_start", "loop_id": loop_id, "counter": trace_counter})
    _lower_statements(
        statement.body,
        builder,
        loop=_LoopTargets(cond_block, after_block, loop_id),
    )
    if builder.current_terminator() is None:
        builder.emit({"op": "trace_loop_end", "loop_id": loop_id, "break_triggered": False, "continue_triggered": False})
        builder.jump_to(cond_block)
    builder.enter(after_block)


def _lower_loop(statement: LoopStatementNode, builder: _BlockBuilder) -> None:
    body_block = builder.new_block("loop_body")
    after_block = builder.new_block("loop_after")
    loop_id = f"{builder.trace_scope}.loop"
    trace_counter = f"__trace_iteration_{builder.counter}__"
    builder.emit({"op": "assign", "target": trace_counter, "expr": {"op": "const", "kind": "int", "value": 0}})
    builder.jump_to(body_block)
    builder.enter(body_block)
    builder.emit({"op": "trace_loop_start", "loop_id": loop_id, "counter": trace_counter})
    previous_scope = builder.trace_scope
    builder.trace_scope = loop_id
    try:
        _lower_statements(
            statement.body,
            builder,
            loop=_LoopTargets(body_block, after_block, loop_id),
        )
    finally:
        builder.trace_scope = previous_scope
    if builder.current_terminator() is None:
        builder.emit({"op": "trace_loop_end", "loop_id": loop_id, "break_triggered": False, "continue_triggered": False})
        builder.jump_to(body_block)
    builder.enter(after_block)


def _lower_for(statement: ForStatementNode, builder: _BlockBuilder) -> None:
    declared_functions = builder.declared_functions
    values_local = f"__for_values_{builder.counter + 1}__"
    index_local = f"__for_index_{builder.counter + 1}__"
    sequence = _lower_expression(statement.iterable, declared_functions)
    if isinstance(declared_functions.collection_types.get(id(statement.iterable)), (MapTypeNode, SetTypeNode)):
        sequence = declared_functions.call_helper("rows", sequence)
    builder.emit({"op": "assign", "target": values_local, "expr": sequence})
    builder.emit({"op": "assign", "target": index_local, "expr": {"op": "const", "kind": "int", "value": 0}})

    cond_block = builder.new_block("for_cond")
    body_block = builder.new_block("for_body")
    increment_block = builder.new_block("for_increment")
    after_block = builder.new_block("for_after")
    loop_id = f"{builder.trace_scope}.for.{statement.iterator}"
    trace_counter = f"__trace_iteration_{builder.counter}__"
    builder.emit({"op": "assign", "target": trace_counter, "expr": {"op": "const", "kind": "int", "value": 0}})

    builder.jump_to(cond_block)
    builder.enter(cond_block)
    length_expr = {"op": "member", "object": {"op": "local", "name": values_local}, "member": "length"}
    condition = {
        "op": "comparison",
        "operator": "LessThan",
        "left": {"op": "local", "name": index_local},
        "right": length_expr,
    }
    builder.terminate({"kind": "branch", "condition": condition, "then": body_block, "else": after_block})

    builder.enter(body_block)
    builder.emit({
        "op": "assign",
        "target": statement.iterator,
        "expr": {
            "op": "index",
            "collection": {"op": "local", "name": values_local},
            "index": {"op": "local", "name": index_local},
        },
    })
    builder.emit({"op": "trace_loop_start", "loop_id": loop_id, "counter": trace_counter})
    previous_scope = builder.trace_scope
    builder.trace_scope = loop_id
    try:
        _lower_statements(
            statement.body,
            builder,
            loop=_LoopTargets(increment_block, after_block, loop_id),
        )
    finally:
        builder.trace_scope = previous_scope
    if builder.current_terminator() is None:
        builder.emit({"op": "trace_loop_end", "loop_id": loop_id, "break_triggered": False, "continue_triggered": False})
        builder.jump_to(increment_block)

    builder.enter(increment_block)
    builder.emit({
        "op": "assign",
        "target": index_local,
        "expr": {
            "op": "binary",
            "operator": "Add",
            "left": {"op": "local", "name": index_local},
            "right": {"op": "const", "kind": "int", "value": 1},
        },
    })
    builder.jump_to(cond_block)
    builder.enter(after_block)


def _unwrap(value: Any) -> Any:
    return value.expression if isinstance(value, ExpressionNode) else value


def _lower_expression(value: Any, declared_functions: _Scope) -> dict[str, Any]:
    value = _unwrap(value)
    source_span = getattr(value, "_source_location", None)

    def spanned(node: dict[str, Any]) -> dict[str, Any]:
        if source_span is not None:
            node["source_span"] = source_span
        return node

    if isinstance(value, IntegerLiteralNode):
        if not _INT_MIN <= value.value <= _INT_MAX:
            raise LoweringError("EX-V001", "IntegerLiteralNode.value must fit int64")
        return spanned({"op": "const", "kind": "int", "value": value.value})
    if isinstance(value, FloatLiteralNode):
        if not math.isfinite(value.value):
            raise LoweringError("EX-V001", "FloatLiteralNode.value is invalid")
        return spanned({"op": "const", "kind": "float", "value": value.value})
    if isinstance(value, BooleanLiteralNode):
        return spanned({"op": "const", "kind": "bool", "value": value.value})
    if isinstance(value, StringLiteralNode):
        return spanned({"op": "const", "kind": "string", "value": value.value})
    if isinstance(value, NullLiteralNode):
        return spanned({"op": "const", "kind": "null", "value": None})
    if isinstance(value, NoneLiteralNode):
        return spanned({"op": "optional_none"})
    if isinstance(value, SomeExpressionNode):
        return spanned({
            "op": "optional_some",
            "value": _lower_expression(value.value, declared_functions),
        })
    if isinstance(value, EnumVariantReferenceNode):
        return spanned({
            "op": "enum_value",
            "enum_name": value.enum_name,
            "variant_name": value.variant_name,
        })
    if isinstance(value, IdentifierNode):
        return spanned({"op": "local", "name": value.name})
    if isinstance(value, (SetLiteralNode, MapLiteralNode)):
        if isinstance(value, MapLiteralNode):
            elements = [{"op": "array", "elements": [_lower_expression(entry.key, declared_functions),
                                                     _lower_expression(entry.value, declared_functions)]}
                        for entry in value.entries]
            check = "keys"
        else:
            elements = [_lower_expression(item, declared_functions) for item in value.elements]
            check = "items"
        array = {"op": "array", "elements": elements}
        return spanned(declared_functions.call_helper(check, array))
    if isinstance(value, (ArrayLiteralNode, TupleLiteralNode)):
        return spanned({"op": "array", "elements": [_lower_expression(item, declared_functions) for item in value.elements]})
    if isinstance(value, StructLiteralNode):
        return spanned({
            "op": "struct",
            "type_name": value.type_name,
            "fields": {field.name: _lower_expression(field.expression, declared_functions) for field in value.fields},
        })
    if isinstance(value, ParenthesizedExpressionNode):
        return _lower_expression(value.expression, declared_functions)
    if isinstance(value, UnaryExpressionNode):
        return spanned({
            "op": "unary",
            "operator": value.operator.value,
            "operand": _lower_expression(value.operand, declared_functions),
        })
    if isinstance(value, BinaryExpressionNode):
        return spanned({
            "op": "binary",
            "operator": value.operator.value,
            "left": _lower_expression(value.left, declared_functions),
            "right": _lower_expression(value.right, declared_functions),
        })
    if isinstance(value, ComparisonExpressionNode):
        if isinstance(declared_functions.collection_types.get(id(value.left)), (MapTypeNode, SetTypeNode)):
            same = declared_functions.call_helper("same", _lower_expression(value.left, declared_functions),
                                                  _lower_expression(value.right, declared_functions))
            if value.operator.value == "NotEqual":
                return spanned({"op": "unary", "operator": "Not", "operand": same})
            return spanned(same)
        return spanned({
            "op": "comparison",
            "operator": value.operator.value,
            "left": _lower_expression(value.left, declared_functions),
            "right": _lower_expression(value.right, declared_functions),
        })
    if isinstance(value, LogicalExpressionNode):
        return spanned({
            "op": "logical",
            "operator": value.operator.value,
            "left": _lower_expression(value.left, declared_functions),
            "right": _lower_expression(value.right, declared_functions),
        })
    if isinstance(value, IndexAccessNode):
        collection = _lower_expression(value.collection, declared_functions)
        index = _lower_expression(value.index, declared_functions)
        if isinstance(declared_functions.collection_types.get(id(value.collection)), MapTypeNode):
            collection = declared_functions.call_helper("pair", collection, index)
            index = _int(1)
        return spanned({"op": "index", "collection": collection, "index": index})
    if isinstance(value, MemberAccessNode):
        if value.member.isdigit() and isinstance(declared_functions.collection_types.get(id(value.object)), TupleTypeNode):
            return spanned({"op": "index", "collection": _lower_expression(value.object, declared_functions),
                            "index": _int(int(value.member))})
        if (
            isinstance(value.object, IdentifierNode)
            and value.object.name in declared_functions.enums
        ):
            enum_name = value.object.name
            if value.member not in declared_functions.enums[enum_name]:
                raise LoweringError(
                    "IR-LOWER-013", f"unknown enum variant: {enum_name}.{value.member}"
                )
            return spanned({
                "op": "enum_value",
                "enum_name": enum_name,
                "variant_name": value.member,
            })
        return spanned({
            "op": "member",
            "object": _lower_expression(value.object, declared_functions),
            "member": value.member,
        })
    if isinstance(value, RuntimeCallExpressionNode):
        if value.kind == RuntimeCallKind.PRINT:
            return spanned({
                "op": "call_console",
                "function_id": "Console.log",
                "arguments": [
                    _lower_expression(argument, declared_functions)
                    for argument in value.arguments
                ],
            })
        function_id = {
            RuntimeCallKind.SEARCH: "runtime.search",
            RuntimeCallKind.SIMULATION: "runtime.simulate",
            RuntimeCallKind.PREDICTION: "runtime.predict",
            RuntimeCallKind.PLANNING: "runtime.plan",
        }.get(value.kind)
        if function_id is None:
            raise LoweringError(
                "IR-LOWER-006", f"unsupported Runtime call: {value.method}"
            )
        return spanned({
            "op": "call_reasoning",
            "function_id": function_id,
            "arguments": [
                _lower_expression(argument, declared_functions)
                for argument in value.arguments
            ],
        })
    if isinstance(value, CallExpressionNode):
        return spanned(_lower_call(value, declared_functions))
    raise LoweringError("IR-LOWER-006", f"unsupported expression: {type(value).__name__}")


def _lower_call(value: CallExpressionNode, declared_functions: _Scope) -> dict[str, Any]:
    from frontend.language_surface.validation import collection_operation
    operation = collection_operation(value)
    if operation:
        return {"op": "call_function", "native_collection": True,
                "name": f"__native.collections::{operation}",
                "arguments": [_lower_expression(arg, declared_functions) for arg in value.arguments]}
    if (
        isinstance(value.callee, MemberAccessNode)
        and isinstance(value.callee.object, IdentifierNode)
        and value.callee.object.name == "ruo"
    ):
        return {
            "op": "call_ruo",
            "function_id": f"ruo.{value.callee.member}",
            "arguments": [_lower_expression(argument, declared_functions) for argument in value.arguments],
        }
    vision_function = vision_call_name(value)
    if vision_function is not None:
        return {
            "op": "call_vision",
            "function_id": vision_function,
            "arguments": [_lower_expression(argument, declared_functions) for argument in value.arguments],
        }
    tensor_function = tensor_call_name(value)
    if tensor_function is not None:
        return {
            "op": "call_tensor",
            "function_id": tensor_function,
            "arguments": [_lower_expression(argument, declared_functions) for argument in value.arguments],
        }
    optimizer_function = optimizer_call_name(value)
    if optimizer_function is not None:
        return {
            "op": "call_optimizer",
            "function_id": optimizer_function,
            "arguments": [_lower_expression(argument, declared_functions) for argument in value.arguments],
        }
    relation_function = relation_call_name(value)
    if relation_function is not None:
        if relation_function == "relation.filter":
            if len(value.arguments) != 2:
                raise LoweringError("REL-PRED-001", "relation.filter expects two arguments")
            return {
                "op": "relation_filter",
                "source": _lower_expression(value.arguments[0], declared_functions),
                "binding": predicate_binding(value.arguments[1], declared_functions.bindings),
                "predicate": _lower_expression(value.arguments[1], declared_functions),
            }
        return {
            "op": "call_relation",
            "function_id": relation_function,
            "arguments": [_lower_expression(argument, declared_functions) for argument in value.arguments],
        }
    foundation_function = foundation_call_name(value)
    if foundation_function is not None:
        return {
            "op": "call_foundation",
            "function_id": foundation_function,
            "arguments": [_lower_expression(argument, declared_functions) for argument in value.arguments],
        }
    string_function = string_call_name(value)
    if string_function is not None:
        return {
            "op": "call_string",
            "function_id": string_function,
            "arguments": [_lower_expression(argument, declared_functions) for argument in value.arguments],
        }
    console_function = console_call_name(value)
    if console_function is not None:
        fn_id = "Console.log" if console_function == "print" else console_function
        return {
            "op": "call_console",
            "function_id": fn_id,
            "arguments": [_lower_expression(argument, declared_functions) for argument in value.arguments],
        }
    if isinstance(value.callee, MemberAccessNode):
        callee = value.callee
        if isinstance(callee.object, IdentifierNode) and callee.object.name == "reasoning":
            return {
                "op": "call_semantic_event",
                "function_id": f"reasoning.{callee.member}",
                "arguments": [_lower_expression(argument, declared_functions) for argument in value.arguments],
            }
        if isinstance(callee.object, IdentifierNode) and callee.object.name == "array" and callee.member == "builder":
            return {"op": "array_builder"}
        if callee.member in {"append", "finish"} and not (
            isinstance(callee.object, IdentifierNode) and callee.object.name == "array"
        ):
            return {
                "op": "call_array_builder",
                "method": callee.member,
                "builder": _lower_expression(callee.object, declared_functions),
                "arguments": [_lower_expression(argument, declared_functions) for argument in value.arguments],
            }
    if (
        isinstance(value.callee, MemberAccessNode)
        and isinstance(value.callee.object, IdentifierNode)
        and value.callee.object.name == "array"
        and value.callee.member == "append"
    ):
        if len(value.arguments) != 2:
            raise LoweringError("IR-LOWER-007", "array.append expects two arguments")
        return {
            "op": "call_array_append",
            "collection": _lower_expression(value.arguments[0], declared_functions),
            "item": _lower_expression(value.arguments[1], declared_functions),
        }
    if (
        isinstance(value.callee, MemberAccessNode)
        and isinstance(value.callee.object, IdentifierNode)
        and value.callee.object.name == "array"
        and value.callee.member == "prepend"
    ):
        if len(value.arguments) != 2:
            raise LoweringError("IR-LOWER-007", "array.prepend expects two arguments")
        return {
            "op": "call_array_prepend",
            "collection": _lower_expression(value.arguments[0], declared_functions),
            "item": _lower_expression(value.arguments[1], declared_functions),
        }
    if (
        isinstance(value.callee, MemberAccessNode)
        and isinstance(value.callee.object, IdentifierNode)
        and value.callee.object.name == "array"
        and value.callee.member == "concat"
    ):
        if len(value.arguments) != 2:
            raise LoweringError("IR-LOWER-014", "array.concat expects two arguments")
        return {
            "op": "call_array_concat",
            "left": _lower_expression(value.arguments[0], declared_functions),
            "right": _lower_expression(value.arguments[1], declared_functions),
        }
    if (
        isinstance(value.callee, IdentifierNode)
        and value.callee.name in _SCALAR_CAST_NAMES
        and value.callee.name not in declared_functions.functions
    ):
        if len(value.arguments) != 1:
            raise LoweringError("IR-LOWER-008", f"{value.callee.name}() expects exactly one argument")
        return {
            "op": "call_cast",
            "name": value.callee.name,
            "argument": _lower_expression(value.arguments[0], declared_functions),
        }
    if (
        isinstance(value.callee, IdentifierNode)
        and value.callee.name in _ASSERT_NAMES
        and value.callee.name not in declared_functions.functions
    ):
        if value.callee.name == "assert":
            if len(value.arguments) != 1:
                raise LoweringError("IR-LOWER-015", "assert() expects exactly one argument")
            return {
                "op": "assert",
                "condition": _lower_expression(value.arguments[0], declared_functions),
            }
        if len(value.arguments) != 2:
            raise LoweringError("IR-LOWER-015", "assert_eq() expects exactly two arguments")
        return {
            "op": "assert_eq",
            "actual": _lower_expression(value.arguments[0], declared_functions),
            "expected": _lower_expression(value.arguments[1], declared_functions),
        }
    if isinstance(value.callee, IdentifierNode):
        return {
            "op": "call_function",
            "name": declared_functions.functions.get(value.callee.name, value.callee.name),
            "arguments": [_lower_expression(argument, declared_functions) for argument in value.arguments],
        }
    if isinstance(value.callee, QualifiedIdentifierNode):
        return {
            "op": "call_function",
            "name": value.callee.resolved_name
            or "::".join((*value.callee.path, value.callee.symbol)),
            "arguments": [_lower_expression(argument, declared_functions) for argument in value.arguments],
        }
    raise LoweringError("IR-LOWER-009", "unsupported call target")
