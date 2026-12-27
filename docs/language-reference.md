# ReasonScript language reference

This is the canonical human-readable reference for the source language shipped
with ReasonScript v0.5.6.10 (language core `0.7`). It documents accepted `.rsn`
syntax and observable execution behavior, not compiler implementation phases.

> **Language Identity & Disambiguation**: ReasonScript is an independent reasoning-first programming language designed for AI workflows, state-space exploration, and formal reasoning. It is **not affiliated with, derived from, or compatible with ReScript, Reason, or ReasonML**. Functions are declared using the standard `fn` keyword (`fn name(params) -> ReturnType { ... }`), and source files use the `.rsn` extension.

## Program structure

A source unit contains an optional package declaration followed by one or more
modules. `model` is accepted as a source-level synonym for `module`; both lower
to the same semantics.

```reasonscript
package demo

module Geometry {
  // declarations
}

model Planning {
  import Geometry
}
```

Names start with a letter or underscore and continue with letters, digits, or
underscores. Imports use dotted module names and may have a local alias:

```reasonscript
import tools.geometry
import tools.statistics as stats
```

`//` starts a line comment outside a string. Braces delimit blocks. Statements
normally end at a newline; a trailing `\` or an open parenthesis continues a
statement onto the next physical line. Semicolons are not statement
terminators. `world`, `system`, and `component` are reserved, not active
top-level declarations.

## A complete small program

```reasonscript
module Scores {
  struct Student {
    name: string
    score: int
  }

  enum Grade {
    Pass
    Fail
  }

  fn GradeFor(score: int) -> Grade {
    if score >= 60 {
      return Grade.Pass
    } else {
      return Grade.Fail
    }
  }

  calculation Result -> string {
    let student = Student { name: "Ada", score: 91 }
    match GradeFor(student.score) {
      Grade.Pass => result = student.name
      Grade.Fail => result = ""
    }
  }
}
```

A `calculation` is an executable named entry. Its `result =` statement is the
observable value reported by the runtime. A function returns with `return`.

## Types

Primitive types are `int`, `float`, `bool`, `string`, and `null`. The capitalized
forms `Int`, `Float`, `Bool`, `String`, and `Null` are also recognized in the
type model. Additional state kinds are `Concept`, `Object`, `Event`, `Action`,
`Attribute`, `Goal`, and `Constraint`.

Composite types are:

| Type | Example |
| --- | --- |
| Array | `[int]` |
| Tuple | `(string, int)` |
| Set | `set<string>` |
| Map | `map<string, int>` |
| Optional | `optional<int>` |
| User-defined | `Student`, `Grade` |
| Runtime object | `Tensor`, `ReasonObject` |

Type annotations are required on typed function parameters and may be used on
bindings, function results, and calculations:

```reasonscript
let attempts: int = 3
const ratio: float = 0.5

fn Clamp(value: int, minimum: int, maximum: int) -> int {
  // ...
}

calculation Answer -> int {
  result = 42
}
```

`int(value)` truncates a numeric value toward zero; `int` of an `int` is the
identity, and a `float` whose truncation is outside the 64-bit `int` range fails
with `RT-NUM-CONVERSION`. `float(value)` converts a numeric value to the nearest
floating-point value. A user-declared function with either name shadows the
built-in cast. See [Numeric semantics](#numeric-semantics).

## Literals and expressions

```reasonscript
42
-7
3.14
1.0e-6
true
false
"text"
'text'
null
none
some(42)
[1, 2, 3]
("Ada", 91)
Student { name: "Ada", score: 91 }
```

Multiline sets and maps are supported in binding, `return`, and `result`
positions:

```reasonscript
let tags: set<string> = set {
  "stable"
  "native"
}

let scores: map<string, int> = map {
  "Ada": 91
  "Lin": 88
}
```

Arrays, maps, and tuples support indexing where their type permits it. Structs
support field access. Assignments may update a mutable binding, field, or
index:

```reasonscript
value = value + 1
student.score = 100
values[0] = 100
```

### Operators

From highest to lowest precedence:

| Operators | Meaning |
| --- | --- |
| `-x`, `!x` | numeric negation, logical not |
| `*`, `/`, `%` | multiplication, true division, floor-compatible remainder |
| `+`, `-` | addition, subtraction |
| `==`, `!=`, `>`, `>=`, `<`, `<=` | comparison |
| `&&` | logical and |
| `||` | logical or |

Operators of equal precedence associate left to right. Parentheses override
precedence. `/` always produces a `float`, including for two integer operands.
`//` is a comment token and is not integer division. Arithmetic and ordering
comparisons accept any mix of `int` and `float` operands; see
[Numeric semantics](#numeric-semantics).

### Numeric semantics

`int` is a signed 64-bit integer. `float` is an IEEE-754 binary64 value that is
always finite: ReasonScript has no `NaN` or infinity values.

| Expression | Result |
| --- | --- |
| `int OP int` (`+`, `-`, `*`, `%`) | `int` |
| `float OP float`, `int OP float`, `float OP int` | `float` (the `int` operand is converted first) |
| any `/` | `float` |

- Integer arithmetic that leaves the 64-bit range fails with `RT-NUM-OVERFLOW`;
  it never wraps.
- A float operation whose result would exceed the finite range (for example
  `1.0e308 * 10.0` or `math.exp(1000.0)`) fails with `RT-NUM-OVERFLOW`. An
  operation that would produce `NaN` fails with `RT-NUM-NONFINITE`.
- Division or remainder by zero (`int` or `float`) fails with `RT-ARITH-001`.
- Underflow is defined: a result too small to represent becomes a subnormal
  value or a signed zero, as in IEEE-754 (`1.0e-300 * 1.0e-300` is `0.0`).
  `-0.0` is preserved and compares equal to `0.0`.
- `%` takes the sign of the divisor for both `int` and `float`.
- Float literals must be finite and integer literals must fit 64 bits
  (`EX-V001`).

Comparisons between `int` and `float` (`1 < 1.5`, `2.0 >= 2`, `3 == 3.0`)
compare exact mathematical values, so an `int` is never rounded before it is
compared. Other comparisons still require operands of the same type. Strings support
ordering (`<`, `<=`, `>`, `>=`) lexicographically by Unicode code point,
without locale-dependent collation.

`==` on floats is exact: `0.1 + 0.2 == 0.3` is `false`, because neither side is
exactly representable in binary floating point. Use
`math.approx_equal(a, b, tolerance)` for tolerance-based comparison; `==` never
applies a tolerance.

The canonical text of a `float` (used by `serialize.json`) is locale
independent: `0.0` and `-0.0` for zeros; the shortest round-trip digits in
positional notation, always with a `.`, for magnitudes in `[1e-7, 1e21)` (for
example `0.30000000000000004`, `2.0`); and the shortest round-trip scientific
form otherwise (for example `1e21`, `1.5e-8`).

Calls, member access, and indexing bind more tightly than these operators:

```reasonscript
Normalize(rows[0].score)
tensor.mean(values, 0, false)
tools.math::Average(values)
```

Qualified imported symbols use `::`. A dot denotes member access or a built-in
namespace call.

## Bindings and constants

`let` creates a local binding that may be assigned again. `const` creates an
immutable value. A module-level constant is visible throughout its module.

```reasonscript
const Threshold: int = 60

calculation Passed -> bool {
  let score = 91
  score = score + 1
  result = score >= Threshold
}
```

Use `export` for public structs, enums, constants, functions, and calculations.
`pub` is also accepted for modules, functions, and calculations. Export
modifiers are only valid at module scope.

## Structs and enums

```reasonscript
export struct Point {
  x: float
  y: float
}

export enum Direction {
  North
  East
  South
  West
}

const Origin = Point { x: 0.0, y: 0.0 }
```

Every struct field requires a type. Enum variants are referenced as
`Direction.North`.

## Functions and calculations

```reasonscript
fn DistanceSquared(x: float, y: float) -> float {
  return x * x + y * y
}

calculation Distance goal:Ready -> float {
  result = DistanceSquared(3.0, 4.0)
}
```

Functions may call functions and read visible constants. Recursion and loops
are bounded by runtime limits. Every reachable path of a non-void function must
return a compatible value. A calculation should produce one compatible
`result`; dependencies between calculations are resolved deterministically and
cycles are rejected.

A function with one statement may be written on one line:

```reasonscript
fn Double(value: int) -> int { return value * 2 }
```

## Control flow

### Conditions

```reasonscript
if score >= 90 {
  result = "A"
} elif score >= 80 {
  result = "B"
} else {
  result = "C"
}
```

Conditions must be Boolean. `else` is optional.

### Loops

```reasonscript
for item in values {
  total = total + item
}

while index < 10 {
  index = index + 1
}

loop {
  if done {
    break
  }
  continue
}
```

`break` and `continue` are valid only inside a loop. Runtime iteration and call
limits turn accidental infinite execution into a structured diagnostic.

### Pattern matching

```reasonscript
match value {
  0 => return "zero"
  1..9 => return "digit"
  10..<100 when enabled => return "two digits"
  some(item) => return "present"
  none => return "absent"
  default => return "other"
}
```

Supported patterns include literals, enum variants, identifiers, `_`,
`default`, inclusive ranges (`a..b`), upper-exclusive ranges (`a..<b`),
`some(pattern)`, `none`, struct patterns, and alternatives separated by `|`.
A `when` guard is evaluated after its pattern matches.

```reasonscript
match point {
  Point { x: 0, y } => return y
  Point { x, y: 0 } | Point { x: 0, y } => return 0
  default => return -1
}
```

Matches over closed types such as enums and optionals are checked for
exhaustiveness. `default` and `_` provide a fallback. Alternatives must bind a
compatible set of names.

## Reasoning declarations

The language also has declarative reasoning constructs:

```reasonscript
module Route {
  state Start
  state Finish
  goal Finish
  constraint Safe

  transition Move {
    Start -> Finish
    requires Safe
  }

  reason_graph Main {
    state Start
    state Finish
    transition Start -> Finish
  }

  execution_plan Direct {
    step Start -> Finish
  }
}
```

`concept`, `object`, `event`, `action`, and `attribute` introduce named
semantic entities. Relations are written as `Subject Relation Object`, where
the relation is one of `IsA`, `PartOf`, `Cause`, `Dependency`, `Constraint`,
`Temporal`, `Spatial`, or `Similar`.

Inside executable blocks, `require Name`, `goal Name`, and `reach Name` record
the corresponding reasoning intent.

## Built-in namespaces

ReasonScript exposes functionality through qualified calls rather than hidden
ambient behavior:

- `runtime.*` — input/output and reasoning operations.
- `tensor.*` — Tensor creation, shape, math, reduction, linear algebra,
  inference, autograd, random generation, conversion, and file I/O.
- `optimizer.*` — seeded training permutations, uniform samples and image augmentation, integer micro-batch sizing, weighted gradient accumulation, SGD, Momentum, Adam and AdamW updates, [AdamW checkpoints](standard-library.md#training-a-multilayer-cnn-and-resuming-adamw) and [shuffled training state](standard-library.md#resuming-a-shuffled-training-loop).
- `relation.*` — filtering, counting, sorting, and deduplication over arrays of
  structs.
- `array.builder()` — transient bulk array construction with `append` and `finish`.
- `reasoning.event` — semantic reasoning steps and evidence.
- `string.*` — string operations.
- `graph.summarize` — evidence-bound reachability, unknown-dependency union, and a verified witness without path enumeration.
- `complex.*` — bounded complex scalar/vector/matrix arithmetic and typed state transitions.
- `math.*` — scalar math (`abs`, `min`, `max`, `floor`, `ceil`, `round`,
  `sqrt`, `sin`, `cos`, `tan`, `log`, `exp`, `approx_equal`).
- `sequence.range` — bounded numeric sequences.
- `serialize.json` — canonical JSON text for data values.
- `artifact.write_text` — permission-checked UTF-8 file output.
- `vision.*` — deterministic Vision runtime integration.
- `geometry` — CLI-only spatial projection and geometric reasoning over Vision observations.
- `ruo.*` — ReasonUnit Object inspection, snapshots, queries, and transactions.

See the [standard library reference](standard-library.md) for the public
surface. File-reading and file-writing calls require explicit runtime
capabilities such as `--allow-read` and `--allow-write`.

## Execution and diagnostics

`reason check` parses, resolves, and type-checks source without running it.
`reason build` writes project build artifacts. `reason run` executes a source
file or previously built project with the native Rust host.

```sh
reason check program.rsn --json
reason run program.rsn --json
```

Diagnostics carry stable families such as parser, type, Tensor (`TSF`),
autograd (`AD`), optimizer (`OPT`), and runtime (`RT`) codes. Use JSON output in
tools and agents instead of parsing human-formatted text.

Execution is deterministic for the same source, inputs, capabilities, and
runtime configuration. Array and struct assignments preserve reference/alias
semantics. Tensor values are opaque handles; convert them explicitly with
`tensor.scalar` or `tensor.to_array` when a plain result is needed.

`reason run` records a native trace only when `--trace` is given; bare
`--trace` selects delta mode. Loop boundaries flush changed paths and
incremental state hashes; checkpoints periodically retain a full visible state.
Changes between loops and after the final loop are included in the journal.
`reason run --trace=full` selects the earlier loop-snapshot format. Semantic
reasoning steps are measured separately from loop iterations.

RU is a minimal Reason Unit, RUS a non-spatial Reason Unit Structure, and RUO
a three-dimensional Reason Unit Object. RUS and RUO are different structure
forms; execution-state revisions are separate. Use ordinary structs and the
[structural model](reasoning-structure.md) to construct and serialize them.

The native runtime request selects `context.reason_units`: `ru` records atomic
Reason Units, `rus` also constructs a non-spatial RUS from two or more units,
and `rus_with_state` additionally records separate execution snapshots and
unit/state/evidence bindings. Runtime events do not construct 3D RUO without
an explicit layout. Traces follow the versioned
[structural trace schema](../schemas/reason_structure_trace.schema.json).
The removed `ru_rus`/`ru_rus_ruo` modes and old trace representation are rejected.
The default `off` mode preserves calculation semantics.

Executable units use the separate `context.executable_reason_units` setting.
`count` collects lifecycle and cost metrics, while `full` also returns typed
unit, Evidence, and `PRODUCES` relation payloads in `reason_unit_trace`.
Candidate adoption and predicate verification are separate semantic units;
ordinary VM instructions are not. Explicit `reasoning.event` calls are adapted
to synthetic executable units without changing their existing behavior.

## Compatibility and known limits

- Named arguments are limited; `optimizer.*` and `relation.*` are positional
  only. Tensor named arguments, where accepted, must follow signature order.
- A trailing comma is not accepted in arrays, tuples, or calls.
- `//` cannot be used for integer division because it begins a comment.
- Runtime filesystem and resource limits are enforced even when source is
  statically valid.
- Some artifact and graph commands are CLI operations, not language syntax.

See [known limitations](releases/ReasonScript_v0_5_Known_Limitations.md) for
release-specific constraints.

## Reference map for implementers and agents

This document is the prose source-language contract. For exact machine-facing
interfaces, use:

- `frontend/language_surface/` — parser, nodes, name resolution, and validation.
- `schemas/` — JSON schemas for serialized interfaces.
- `contracts/tensor_function_manifest.json` — frozen Tensor call contract.
- `contracts/runtime_consolidation_manifest.json` — native runtime coverage.
- `examples/` and `fixtures/` — executable examples.
- `golden/` — expected observable behavior.

Do not infer current behavior from old release plans or implementation reports.

## Dynamic input entries

Public functions retain their parameter types in the compiled input ABI
`reasonscript-input/1.0`. They can be invoked with `reason run --entry Name
--inputs request.json` without generating source for each request:

```reasonscript
module Scoring {
  struct Request {
    score: float
    adjustments: [float]
  }
  pub fn Evaluate(request: Request) -> float {
    return request.score + request.adjustments[0]
  }
}
```

An input is `{"request":{"score":4.5,"adjustments":[2.0]}}`. Integers, finite
floats, strings, Booleans, arrays and recursively typed structs use ordinary JSON
values. Tuples use fixed-length arrays; optionals use null or their inner value.
Opaque handles and unsupported types are rejected. Struct fields and argument
names must match exactly. Input decoding constructs fresh values for each
execution; no Knowledge, Evidence, UNKNOWN or previous outcome is implicitly
retained. Reasoning records use these same declared struct/array types and still
pass through the application's existing verification functions.

Legacy functions with untyped parameters remain callable from source; they are
not exposed as dynamic input entries. Add parameter types to use the input ABI.

Typed input admission defaults to 100,000 scalar/container elements and depth
64. The native request may set `context.limits.max_input_elements` (1 through
10,000,000) and `max_input_bytes` (1 through 1,073,741,824). Both are optional;
omitting them preserves the existing element limit and absence of a byte cap.
The byte cap counts the compact JSON encoding of the `inputs` object, including
UTF-8 string bytes. Invalid limit settings return `RTH-PROTO-004`; inputs over
the selected bounds return `RTH-INPUT-001`, before typed VM values are allocated.
Depth, exact field names, primitive types and fresh-value isolation still apply.
The byte cap does not bound parsing the enclosing transport request or total
process memory; callers must retain their transport and process resource limits.
For example, `{"max_input_elements":5000000,"max_input_bytes":536870912}`
admits larger declared records without removing either bound.

Rust embedders can use `Vm::run_entry_with_limits` and
`input_abi::arguments_with_limits` with `input_abi::InputLimits`. Existing
`run_entry` and `arguments` signatures retain their default behavior.

The native host continues to accept supported legacy computation IR 0.1 and
current IR 0.2 for explicitly supplied programs, and rejects other schema names.
An explicit incompatible `runtime_abi` is rejected. New project builds include
`reasonscript-runtime/1.0` and a verified build record; legacy raw IR without the
ABI field remains a caller-supplied program, without source freshness guarantees.
