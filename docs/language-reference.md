# ReasonScript language reference

This is the canonical human-readable reference for the source language shipped
with ReasonScript v0.5.6.11 (language core `0.7`). It documents accepted `.rsn`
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

Use `scores["Ada"]` to read a map value and `scores["Ada"] = 95` to update
an existing key. An absent key raises `RT-INDEX-002` on either operation.
To add a new key, call `map.insert(scores, "Kai", 87)`. Use
`map.contains(scores, "Kai")` before a lookup when the key might be absent.
The [map and set operations](standard-library.md#maps-and-sets) return Bool.
Keys and set elements must be homogeneous primitives or enum variants.
A duplicate literal is a type error. Duplicates discovered during execution
raise `RT-COLLECTION-001`, including after constant folding.

For `let pair = ("Ada", 91)`, both `pair.1` and `pair[1]` return 91.
Tuple slots are read-only and require a zero-based integer literal in range.
Array indices may be computed at runtime. Sets have no index operation.

Arrays, sets, maps and tuples expose `.length`. Iteration visits arrays and
sets in element order and maps in insertion order, yielding a key/value tuple
per entry. A map or set loop takes a shallow snapshot at entry. Later
additions are excluded and removed elements remain in that traversal.
Replacing an existing map value is visible through the shared entry.
Comparing two maps or two sets with `==` or `!=` ignores insertion
order. Tuple comparisons preserve position.

Recompile existing programs to enable native storage. The Rust VM keeps
entries in insertion order and uses a hash index for lookup. With fixed-size
keys and values, lookup, membership tests and replacement take expected O(1)
time. With unshared storage, adding and removing entries take amortized
expected O(1) time. Removal releases the entry and leaves its slot vacant.
When at least half the slots are vacant, the VM compacts the rows in
insertion order and updates the index in O(n) time. Delta tracing also
updates positional hashes for rows after a removal by default. Construction, duplicate
checking and unordered equality take expected O(n) time. Hashing
strings and comparing composite values also depend on their size. Positive
and negative floating-point zero identify the same key.

The VM charges one instruction per native collection operation and one per
entry visited during construction or unordered comparison. A loop shares
dense row storage. If there are vacancies, the loop copies the live entries
into a dense snapshot and charges one instruction per copied entry. The first
structural edit while rows are shared copies the row storage. The VM charges
one instruction per physical slot for each copy or compaction before editing.
Updating an existing map value keeps its entry shared. The VM checks
cancellation and deadlines at each charge. Indexing typed inputs also costs
one instruction per entry. Checkpoints preserve ordered entries and aliases.
Resume rebuilds the index without repeating execution charges. Older IR
without the native marker continues to execute its original helper functions.

Structs support field access. Assignments may update a mutable binding,
field, or index:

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

With external cancellation and elapsed-time limits disabled, execution is
deterministic for the same source, inputs, capabilities and runtime configuration. Array and struct assignments preserve reference/alias
semantics. Tensor values are opaque handles; convert them explicitly with
`tensor.scalar` or `tensor.to_array` when a plain result is needed.

To suspend a native calculation and continue it in a fresh process, use
[execution checkpoints](reference/cli.md#execution-checkpoints). The VM
can pause at an instruction boundary in any active function. All frames,
shared values, completed operands and prior calculation results survive a
resume. Incremental checkpoints depend on their parent files. Periodic trace snapshots alone cannot resume execution.

Use `--trace` or `--trace-output` to record a native trace with `reason run`.
Bare `--trace` selects delta mode. Loop boundaries flush changed paths and
incremental state hashes; checkpoints periodically retain a full visible state.
Changes between loops and after the final loop are included in the journal.
`reason run --trace=full` selects the earlier loop-snapshot format. Semantic
reasoning steps are measured separately from loop iterations.

In delta and sampled modes, a successful native map or set insertion or
removal records edits to the affected row at each visible alias. A failed
membership change produces no collection edits. Appending or removing the
last row avoids hashing other rows. By default, a middle removal updates
positional hashes for the shifted suffix.

For repeated removals, use `--trace=delta --trace-state-hash keyed` or
`trace_config={"mode": "delta", "state_hash": "keyed"}` with tracing enabled.
The [keyed state hash](reference/cli.md#keyed-state-hashes) tracks keys and
their predecessors in iteration order. Removing a fixed-size row from a
native map or set takes constant hash work per visible alias, including
when other rows shift. A sequence of front removals takes linear hash work.
The default `positional` mode can take quadratic hash work in that case.

Within one traced function frame, aliases of a native map or set share
one live JSON representation, including its sparse index and map entries.
This also applies to collections reached through other maps, ordinary
arrays or struct fields. Equal but independently created collections
remain separate. Rebinding one variable leaves other references intact.
The final reference releases the shared trace storage. Suspended callers
keep their own frame state.

When a native map or set changes, the runtime processes its direct alias
paths in batches of up to 128. It traverses changed rows and encodes leaf
data once per batch. Each path still contributes its own SHA-256 digest
to the state hash. In `keyed` mode, paths through ordinary arrays can
require a separate check because a write can change how the enclosing
array is classified. For repeated writes, a frame can reuse the combined
contribution of a batch when the direct paths and encoded leaf match
exactly.

Edits to different rows of the same native map reuse the collection's
sorted alias paths, JSON Pointers and encoded hash prefixes. Each write
uses the current dense row index for edits and the selected positional
index or key for hashing. A frame retains the path lists and hash inputs
of up to four recently edited collections. When full, it evicts the
least recently used entry. Changing a binding or moving a parent row
invalidates affected paths. Each list has a storage limit and holds
at most 2,048 paths. Larger lists are rebuilt on demand. These caches are
omitted from execution checkpoints. Resuming produces the same edits and hashes.

The trace keeps JSON rows and alias paths in physical slots until the
VM compacts the collection. The first vacancy creates an index with one
block per 64 slots. Subsequent lookups between physical slots and visible
indices take O(log n) time. When at least half the slots are vacant,
compaction moves surviving rows and updates affected aliases. Trace
events and checkpoints always expose dense indices in insertion order.
Resuming rebuilds the index and sharing relationships from VM identities.
By default, state checkpoints expand all visible paths. For delta and
sampled traces, [shared checkpoints](reference/cli.md#share-collections-in-state-checkpoints)
store each native map or set once per checkpoint event. The trace byte
limit counts the selected representation. Link tables may increase size
when few aliases exist. Checkpoint timing, edit paths and state hashes
are unchanged.

With [incremental checkpoints](reference/cli.md#reuse-unchanged-collections-across-state-checkpoints),
unchanged collection bodies can refer to a previous checkpoint in the
same frame. Read events in order. Managed memory includes the base
fingerprints and lookup slots. State hashes still describe the expanded
visible state, independent of checkpoint storage.

[Row-delta checkpoints](reference/cli.md#save-changed-collection-rows)
can also reuse the surviving rows of a partially changed map or set.
Removal and replacement indices refer to the last durable checkpoint
in the same frame. Added rows follow surviving rows in insertion order.
Managed memory includes the per-collection edit journal. These storage
choices preserve the event's visible edits and hash semantics.

A write inside an ordinary array can rehash that array in keyed mode.
Initial bindings, compaction, periodic checkpoints and full snapshots
can visit the entire collection. A value with multiple visible aliases
produces edits at each alias in the same order as before.

With [shared changes](reference/cli.md#share-changes-across-aliases),
the VM stores one edit sequence for the visible paths of a single write.
Separate writes retain their order even when their values match. Expanding
the groups recovers the same absolute JSON Pointers and state hashes.
This option is independent of the checkpoint format.

When writes alternate between several maps or sets, use the
[event path dictionary](reference/cli.md#reuse-path-lists-across-collections).
It allows later edits to refer to an earlier list by number, even after
an intervening write to another collection. References expire at the
end of each event.

With [automatic change storage](reference/cli.md#select-change-storage-automatically),
the VM compares compact absolute edits and grouped edits on each event.
The smaller encoding determines the trace byte charge. A single trace
can contain both encodings. Expansion preserves edit order and state
hashes. The default change format remains `expanded`.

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

### Native trace storage

The default `context.trace.format` is `legacy`. The host streams the combined
trace and category arrays from the same events. Identical JSON payloads share
one request-local entry. Each Evidence occurrence keeps its own ID, kind,
subject, source unit and links. Hashes use expanded values.

Use `"trace": {"enabled": true, "format": "compact"}` to avoid transmitting
duplicate events and values. In Python, pass `trace_config={"format": "compact"}`
to `run_ir` and call
`frontend.computation_ir.rust_bridge.inflate_trace_metadata(result.metadata)`
before using legacy trace readers or exporting standalone structural traces.

In compact responses, `metadata.trace` is empty. Concatenate the arrays named
by `metadata.trace_storage.categories` in order to reconstruct it. Storage
version `reasonscript-trace-storage/1.0` uses zero-based indices into
`trace_storage.values` in these fields only:

- `reasoning_trace[i].evidence` for positions in `trace_storage.semantic_indices`
- `evidence[].value` in both `reason_structure_trace` and `reason_unit_trace`
- Non-null `reason_unit_trace.reason_units[].output`

Resolve these fields before concatenation. Indices are local to one response.
The trace byte limit counts expanded evidence in both formats and uses
the selected state checkpoint representation. The output
limit uses the selected wire format. Managed memory charges shared payloads
once along with their indices, so peak managed bytes and admission near a
memory limit can change. Small or unique payloads may cost more to index.

### External trace files

Set `context.trace` to `{"enabled": true, "mode": "delta", "output": "run.jsonl"}`
and grant `context.capabilities.filesystem_write`. Use a new slash-separated
path under `context.resource_root`. The host rejects absolute paths, empty,
`.` or `..` components and parent directories resolving outside the root.
Missing permission gives `TRACE-PERM-001`, invalid paths give `TRACE-PATH-001`
and file errors including name conflicts give `TRACE-IO-001`. An explicit
file request fails if saving fails.

The default event scope returns a `metadata.trace_file` descriptor with schema
`reasonscript-trace-jsonl/1.0`. Each UTF-8 line ends with LF and follows the
[record schema](../schemas/runtime_trace_record.schema.json). The one-based
`sequence` is emission order. The `category` names the former event array.
Each `event` contains expanded values even with compact response encoding.
Filter by category to recover each original array. Sampled mode holds back
up to 100 loop events until their selection is final. Other categories can
therefore appear before a pending sample. The combined legacy trace groups
categories in loop, tensor, vision, reasoning and complex order.

With `scope: "events"`, only these five event arrays move to disk. Separately enabled Reason Units,
Evidence records, state and causal projections remain in the response.
The VM releases emitted events. Sample buffers and active state still count
towards managed memory. Trace admission uses the same logical payload budget
as inline mode. Exhaustion publishes a prefix with `TRACE-BUDGET-001`.
The file includes extra JSON framing outside that budget. The response
limit covers the descriptor and excludes the file. Execution errors,
cancellation, deadline expiry and response size rejection prevent publication.

Read one record at a time in Python and finish iteration to check sequence,
length, count and checksum. The checksum includes line delimiters.

```python
from frontend.computation_ir.rust_bridge import iter_trace_file, run_ir

result = run_ir(ir, cwd=root, filesystem_write=True, trace_enabled=True,
                trace_config={"output": "run.jsonl"})
if result.ok:
    for row in iter_trace_file(root / "run.jsonl", result.metadata["trace_file"]):
        print(row["sequence"], row["category"])
```

#### Stream Reason Units, Evidence and causal analysis

Set `context.trace.scope` to `"all"` with `output` to store all enabled
projections in one file. Native callers select the projections independently.
For example, this Python request records structural and executable units and
evaluates native dependencies and counterfactuals.

```python
result = run_ir(
    ir, cwd=root, filesystem_write=True, trace_enabled=True,
    trace_config={"scope": "all", "output": "reasoning.jsonl",
                  "max_file_bytes": 268435456},
    reason_units="rus_with_state", executable_reason_units="full",
    causal_observation_source="native", causal_evaluation="full",
)
```

The descriptor uses `reasonscript-trace-jsonl/2.0`. The
[version 2 record schema](../schemas/runtime_trace_record_v2.schema.json)
adds categories named after arrays in the metadata. For example,
`reason_unit_trace.evidence` holds executable Evidence and
`causal_trace.relations` holds evaluated relations. Each row contains its
expanded values. References use the original IDs across batches.
The response retains summaries, hashes and diagnostics. The on-disk row
count includes every category.

Use `iter_trace_file` to read either version incrementally. For small files,
`restore_trace_file(root / "reasoning.jsonl", result.metadata)` from the same
Python module reconstructs the inline view in memory. The reader groups
events by category, restores the original ordering within each array and
derives RUS unit references from structural unit IDs.

The VM releases completed units and Evidence after resolving local links.
It keeps active units, the sampling window and rolling hash state.
Native evaluation and merging can retain observations. State causality
keeps transition data and reference IDs. Dependency graphs, counterfactual
results and state projections can require memory proportional to graph
size until final ordering and ID assignment. Ordered observations without
dependencies can emit temporal relations directly when no state relations
need merging. To record native observations without keeping a graph,
select `causal_observation_source="native"` and `causal_evaluation="off"`.

`trace.max_bytes` still governs the five event categories. Its warning
does not truncate reasoning or causal projections. Set the optional
`trace.max_file_bytes` to cap the complete UTF-8 file including framing
and line feeds. An exact fit succeeds. On overflow, `TRACE-BUDGET-002`
fails the request and discards the staged file. A file cap zeroes
counterfactual row timings for deterministic sizing. File publication
also requires the final response to fit `max_output_bytes`.

#### Disk-backed causal evaluation

The default `context.trace.graph` is `"memory"`. Select `"disk"` with
`scope: "all"` and a new output path to move causal indexing and evaluation
to a temporary SQLite database. The native host builds SQLite from bundled
sources. The program needs the existing filesystem write capability.
External, native and merged observation sources use the same graph option.

```python
result = run_ir(
    ir, cwd=root, filesystem_write=True, trace_enabled=True,
    trace_config={"scope": "all", "output": "analysis.jsonl",
                  "graph": "disk", "max_graph_bytes": 134217728},
    executable_reason_units="full", causal_observation_source="native",
    causal_evaluation="full", max_causal_depth=8, max_counterfactual_runs=64,
)
```

Each completed native batch updates the evidence producer and consumer
indexes. A late producer resolves waiting requirements and can change a
temporal pair into a dependency or conflict. External observations enter
in request order after native execution. Merge keeps the first observation
for a given ID and reports conflicts. Updates are scoped to a single request.

The host evaluates counterfactuals in sorted source and target order after
all evidence is available. It traverses confirmed direct causes up to the
configured depth and assigns final relation IDs after ordering. It writes
observations, interventions and relations to the version 2 file. Emission
order across categories can differ between stores. Use the category order
and the logical hashes to compare results. Timing metrics can vary.

The database is private to the request and lives beside the staged output.
`metadata.trace_file.graph` reports `storage`, logical database `bytes` and
`cache_bytes`. The latter reserves 256 KiB against `max_managed_bytes`.
The SQLite page cache target is independent of the graph size. Memory can
still grow with request JSON, individual observations, evidence for one
pair, the current traversal path and enabled state causality. SQLite
allocator overhead is outside the managed byte count.

Set `trace.max_graph_bytes` to limit database pages in disk mode.
The host rounds down to whole 4,096-byte pages including the database
schema and indexes. The limit is separate from `trace.max_file_bytes`
and excludes filesystem overhead. Database capacity exhaustion reports
`CAUSAL-STORAGE-002`. Other graph storage errors report `CAUSAL-STORAGE-001`.
The temporary database is discarded on success, cancellation, deadline
expiry or a handled error. A forced process exit can leave a
`.reason-graph-*` directory. Only the published JSON Lines file is intended
for later reading. Use `iter_trace_file` to keep reads incremental.

### Execution budgets

Set these optional positive integers under `[runtime]` in a project or in
`context.limits` of a native request. The [request schema](../schemas/runtime_request.schema.json)
defines the supported keys, bounds and defaults. Unknown limit names and
invalid request values fail with `RTH-PROTO-004` before VM execution.
JSON and TOML accept integral numbers such as `1.0` and normalize them
to integers. Use integer literals for large values to avoid rounding.

| Setting | Default | Maximum | When exceeded |
| --- | --- | --- | --- |
| `max_call_depth` | 128 | 128 | `RT-CALL-003` |
| `max_loop_iterations` | 10,000 visits per block per call | 2^63 − 1 | `RT-LOOP-001` |
| `max_execution_ms` | unset | 2^63 − 1 | `RT-DEADLINE-001` |
| `max_managed_bytes` | unset | 2^63 − 1 | `RT-BUDGET-003` |
| `max_vm_instructions` | unset | 2^63 − 1 | `RT-BUDGET-001` |
| `max_expression_depth` | unset | 2^63 − 1 | `RT-BUDGET-004` |
| `max_expression_steps` | unset | 2^63 − 1 | `RT-BUDGET-005` |
| `max_gpu_resident_bytes` | unset | 536,870,912 | `RT-BUDGET-006` |
| `max_gpu_dispatches` | unset | 2^63 − 1 | `RT-BUDGET-007` |
| `max_output_bytes` | unset | 2^63 − 1 | `RT-BUDGET-002` |

The same registry includes the nonnegative Tensor and library settings
`max_rank`, `max_elements`, `max_tensor_bytes`, `max_live_tensors`,
`max_shape_dimension`, `max_artifact_bytes`, `inline_elements`,
`max_autograd_nodes`, `max_saved_tensor_bytes`, `max_sequence_elements`
and `max_artifact_text_bytes`. These accept zero and must fit the host's
unsigned pointer size. Trace and causal controls remain in their own
request fields.

Set `context.report_limits` to `true` (Python `run_ir(report_limits=True)`)
to include `metadata.effective_limits` on success or pause. A null value
means that no explicit limit or default applies to that setting. Separate
backend ceilings still apply. The report counts toward the output budget.

The VM keeps suspended function calls on a heap-backed stack. The depth
limit counts calls below the root calculation or input entry. A caller resumes
after its callee returns, preserving argument order and in-flight operands.

The Rust VM evaluates expressions on an explicit heap stack. Each IR
expression starts at depth 1. Child operands and filter predicates increase
the depth by one. A callee starts its own expression stack. The step limit
counts entered IR nodes across all calls and calculations, including
constants, local reads and each evaluation of a row predicate. Short-circuited
operands cost nothing. Checkpoint resume preserves both counters and skips
charges for nodes already entered.

Setting either expression limit adds `expression_steps` and
`peak_expression_depth` to `runtime_metrics`. These counts reflect the IR
after optimization. VM instruction accounting stays independent. Source
parsing, JSON decoding and nested value processing have separate nesting
constraints.

GPU limits apply to a single execution across all functions and calculations.
They do not select a device. CPU work consumes neither limit. In automatic
mode the usual placement rules apply. Once GPU work is selected, exhausting
a configured budget stops the request, including in automatic mode.

- `max_gpu_resident_bytes` caps the live tensor buffers reported by
  `runtime_metrics.gpu.resident_bytes`. The VM checks the allocation size
  before obtaining storage. Shared handles count once, queued references
  keep buffers live and packed FP16 values include padding. The peak is
  `peak_resident_bytes`. This excludes kernel scratch, staging, uniforms,
  driver allocations and other processes. The existing 512 MiB backend
  ceiling still applies.
- `max_gpu_dispatches` counts compute dispatches after fusion, including
  graph replays and retries. A command buffer that would exceed the limit
  is discarded before submission. Check `runtime_metrics.gpu.dispatches`
  for consumption. Checkpoints preserve this count and the resident peak.
  The existing restriction on checkpointing live tensors still applies.

With either GPU limit set, the runtime isolates the device from the worker
cache and disables asynchronous submission, compiled loop replay, prefetch
and autotuning. A resident byte cap also disables the storage pool and
packed operand cache. These choices can increase startup and execution time.

Set `max_managed_bytes` to limit **live logical VM storage** across all
calculations in the request. Successful metered responses report
`runtime_metrics.peak_managed_bytes` and `peak_call_frames` (including the
root). For example, `max_managed_bytes = 67108864` sets a 64 MiB budget.
An exact fit succeeds. Storage stops counting when it leaves the live set.
A retained result or suspended caller keeps its values live.

- Each frame costs 256 bytes plus 8 per block visit counter. Each local,
  argument, temporary root, retained result or collection slot costs 32.
- Shared VM containers and strings count once by identity, with a 24-byte
  header, UTF-8 text and field names, and slots for elements or fields.
  A native map or set has a container header, a shared row storage header
  and 48 logical bytes per live index entry. Each physical slot costs 32
  bytes until compacted. Map entries use two-slot containers. Literal
  construction transfers evaluated operands into storage. A dense snapshot
  shares row storage until a structural edit requires a separate copy.
  Aliases share the index.
  Tensor storage uses element count times dtype width plus 24 bytes and
  8 per dimension, including tensors retained by autograd.
- Trace, console, reasoning records and object data contribute logical
  payload sizes. JSON records use compact serialized bytes. Distinct
  recorded snapshots each count even if they describe the same value.
  In delta and sampled modes, each frame counts one compact JSON body
  and a 24-byte header per distinct live native collection. A reference
  uses a JSON null placeholder in the parent, a 32-byte slot and the
  compact JSON size of the local path (an array of strings). Nested paths
  in shared bodies use a fixed-width internal root. Each sparse body also
  counts its index path, a 24-byte index header, 16 bytes per block of up
  to 64 physical slots and 32 bytes per vacant slot. Small collections with
  few aliases may require a larger budget due to reference metadata.

Checks run on frame entry, expression results and instruction boundaries.
Typed input admission checks minimum slot costs. Range creation and Tensor
shape checks also use the remaining budget before allocating large outputs.
During metered execution the VM updates a ledger on binding changes,
container writes, frame entry and exit, and changes to temporary roots.
It charges shared payloads on the first live reference and releases them
on the last. New or released collections may require walking their children.
Inserting a container can require checking for a back edge. If a write creates
a cycle, the VM uses a full reachability scan for the rest of that invocation.
Resume rebuilds the ledger from restored roots and preserves the prior peak.

The limit excludes the accounting tables, transport JSON, compiled IR,
allocator overhead, transient native kernel scratch space, device caches and
response serialization. Some operations construct a value before its size
can be checked. Keep external process and device memory limits in place.

The VM charges one unit before each executed IR instruction and each block
terminator (including branches, jumps, returns and results). All calculations,
calls and loops share one budget per request. An exact fit succeeds. The
`runtime_metrics.vm_instructions_charged` field appears on successful metered
runs. The existing `vm_instruction_count` excludes terminators. Counts depend
on the compiled IR. Metered runs disable GPU loop batching to check each step.
Tensor kernels and graph traversal retain their own resource limits.

The output cap covers compact UTF-8 JSON for the entire successful native
response, including metadata and both trace representations, excluding the
line delimiter. With this cap, host timing counters are zeroed and optional
timing profiles and ratios are suppressed to keep size checks reproducible.
The check occurs after execution and before writing the response. Error
envelopes are exempt. These budgets do not roll back earlier side effects or cap
process memory. Budget failures return null calculation results. A graph
summary can separately report `UNKNOWN` with its `resource_limit` flag.

`context.trace.max_bytes` limits recorded event bytes. Exhaustion produces
`TRACE-BUDGET-001` and stops recording while computation continues.

### Cooperative cancellation and execution deadlines

`max_execution_ms` starts a monotonic elapsed-time budget at the start of
each VM invocation. It includes typed input admission and all calculations,
nested calls and loops. Compilation, transport, host setup and response
construction are outside the interval. The first check at or beyond the
deadline returns `RT-DEADLINE-001`. Use an instruction budget for repeatable
work limits. The amount of work completed within a time limit varies by host.

An explicit cancellation returns `RT-CANCEL-001`. When both signals are
observed at a checkpoint, cancellation takes priority. The VM checks at
frame, instruction, terminator and expression boundaries, periodically in
typed input decoding, sequence generation and graph traversal, and before
returning a successful execution. A running native kernel, GPU batch or
blocking I/O operation may finish before the VM can stop. Enabling a deadline
disables compiled GPU loop batching. A stop cannot undo earlier side effects.

Both stop conditions produce a failed runtime envelope with null calculation
results. Neither is a graph `UNKNOWN` or a successful partial inference.
The resident worker can accept the next request. A signal arriving after
the final execution check may leave a successful result intact.

Rust callers can clone a `CancellationToken::default()`, pass one handle
to `vm.configure_execution_control(Some(token), Some(Duration::from_secs(2)))`
and call `cancel()` on the other from another thread. Either option can be
`None`. Each invocation restarts its timer. Replace the token before another
run because cancellation is permanent for that token. See the
[resident protocol](reference/cli.md#repeated-calculations) for external control.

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

## Running compiled CPU models

Use [reason-native](guides/native-cli.md) to check, compile or run a source
file and replay runtime requests in one process. Use `--allow-read` and
`--allow-write` for model I/O. Tensor paths must stay below the selected
resource root and cannot pass through symbolic links.

## Native graph compilation

The experimental Rust compiler accepts `graph.summarize(units, trusted,
entities, start, goal, depth, work_budget)`. The first two arguments are
arrays of records. The runtime validates the evidence fields. Supply an
integer array for entities and integers for the final four arguments.
The returned `GraphSummary` has a string `status`, string arrays
`dependencies` and `proof_path`, Booleans `admitted` and `resource_limit`,
and integer `work`. A budget stop returns `UNKNOWN` with `admitted` false
and `resource_limit` true. Check these flags before using a proof.

Use `relation.sort_by(rows, "subject", false)` for stable ascending order
or `true` for descending order. The field name must be a string literal.
The compiler preserves the record type, accepts `object` as a field name,
and supports numeric `int(...)` conversions for index calculations.
See the [knowledge graph example](../examples/inference_scale/main.rsn).

## Native Tensor compilation

The experimental Rust compiler accepts Tensor parameters, local bindings,
returns, arrays of gradients and local array builders with `append` and
`finish`. Its training subset contains the following qualified calls.

- Construction and storage use `tensor.create`, `tensor.zeros`, `tensor.full`,
  `tensor.save` and `tensor.load`.
- Sampling uses `tensor.random_normal`, `tensor.random_uniform` and
  `tensor.random_permutation` with explicit seed and stream for replay.
  Use `tensor.narrow` and `tensor.gather` for indexed batches.
- Conversion and indexing use `tensor.cast`, `tensor.to_array`,
  `tensor.transpose` and `tensor.argmax`. Inline arrays obey the runtime limit.
- Computation uses `tensor.add` (including broadcast bias), `tensor.exp`,
  `tensor.sqrt`, `tensor.abs`, `tensor.subtract`, `tensor.multiply`,
  `tensor.divide`, `tensor.negate`, `tensor.matmul`, `tensor.reshape`,
  `tensor.sum`, `tensor.mean`, `tensor.min`, `tensor.max`, `tensor.scalar`,
  `tensor.relu`, `tensor.log`, `tensor.softmax`, `tensor.conv2d` and `tensor.max_pool2d`.
- Training uses `tensor.parameter`, `tensor.grad`, `tensor.detach` and
  `optimizer.sgd`. Tensor handles stay internal to the VM. Pass ordinary
  JSON values into public functions and use files for saved parameters.

Run `reason-compiler compile FILE` for IR or
`reason-compiler request FILE --entry NAME --inputs FILE` for an execution
request. The latter accepts one source file and a named JSON input object.
Use an unambiguous public function name or a qualified name like `Mlp::Fit`.
The compiler checks argument names. The runtime checks values and input
limits. Network access is disabled. File access defaults to disabled and
can be granted independently with `--allow-read` and `--allow-write`.
Unsupported operations produce a compiler diagnostic without invoking
Python. See [model examples](guides/model-workloads.md#build-and-train-with-rust-alone).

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
values. Tuples use fixed-length arrays. Sets use arrays of elements and maps
use arrays of two-element arrays, for example `[["Ada", 91], ["Lin", 88]]`.
The same layouts apply to calculation results. Public functions check
uniqueness for map and set parameters, including nested collections. Optionals use null or their
inner value.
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

## Dense network operations on the native CPU

The native compiler accepts `tensor.linear(x, weight, bias)` with optional
bias and weights ordered by input then output, `tensor.norm(x, order)`
(default 2), `tensor.clip(x, low, high)`, `tensor.sigmoid(x)`,
`tensor.tanh(x)`, `tensor.gelu(x)` (tanh approximation) and
`tensor.leaky_relu(x, slope)`. Use floating tensors.
`tensor.dropout(x, probability, training, seed, stream)` uses inverted
dropout and replays its mask on the reverse pass. Inference is the identity.
`tensor.log_softmax(logits)` normalizes rows of a matrix.
`tensor.cross_entropy(logits, targets)` takes matching matrices of logits
and probability targets and returns the mean loss over rows.
Use nonnegative integer seeds and streams. The CPU extensions do not alter
the frozen Tensor v1 manifest.

Native optimizer calls also include `optimizer.momentum_velocity`,
`optimizer.momentum`, `optimizer.adam_moment1`, `optimizer.adam_moment2`,
`optimizer.adam` and `optimizer.adamw`. See the
[dense network guide](guides/native-cli.md#define-and-train-a-dense-network)
for declarative model definitions, training and inference.
