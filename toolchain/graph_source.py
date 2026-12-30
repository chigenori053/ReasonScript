"""Recognize graph operations without loading the compiler or runtime."""

import re

# A reason_graph declaration or binding alone belongs to the regular grammar.
_OPERATION = re.compile(r"^\s*(?:query|transact)\s+[A-Za-z_]")


def is_graph_operation_source(source: str) -> bool:
    return any(_OPERATION.match(line) for line in source.splitlines())
