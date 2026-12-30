"""Shared argument reading for the existing lightweight CLI wrappers."""
from collections.abc import Collection, Iterator
from pathlib import Path


def option_value(args: list[str], option: str) -> str | None:
    if option not in args:
        return None
    index = args.index(option)
    return args[index + 1] if index + 1 < len(args) else None


def positional_args(args: list[str], value_options: Collection[str], *, flag_prefix: str = "--") -> Iterator[str]:
    tokens = iter(args)
    for arg in tokens:
        if arg in value_options:
            next(tokens, None)
        elif not arg.startswith(flag_prefix):
            yield arg


def path_arg(args: list[str], default: Path, *, value_options=("--out",)) -> Path:
    value = next(positional_args(args, value_options), None)
    return default if value is None else Path(value)


def execution_ms(value: str) -> int:
    from toolchain.manifest import RUNTIME_LIMITS

    if value.isascii() and value.isdecimal() and len(value) <= 19:
        milliseconds = int(value)
        if 1 <= milliseconds <= RUNTIME_LIMITS["max_execution_ms"]:
            return milliseconds
    raise ValueError("--max-execution-ms requires a positive integer up to 2^63-1")
