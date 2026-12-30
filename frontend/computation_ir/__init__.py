"""reason-computation-ir/0.1 — lowering, interpreter, and schema (Phase 2)."""

# The native bridge can run validated cached IR without loading the parser.
def __getattr__(name):
    from importlib import import_module
    modules = {"IRExecutionError": "interpreter", "interpret_program": "interpreter",
               "LoweringError": "lowering", "lower_program": "lowering",
               "SCHEMA": "schema", "validate_program": "validation"}
    if name not in modules:
        raise AttributeError(name)
    value = getattr(import_module(f".{modules[name]}", __name__), name)
    globals()[name] = value
    return value


__all__ = [
    "SCHEMA",
    "IRExecutionError",
    "LoweringError",
    "interpret_program",
    "lower_program",
    "validate_program",
]
