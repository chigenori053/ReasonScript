# Native compiler development

From the repository root, build the experimental frontend and inspect its output.

```sh
cargo build --locked --manifest-path ReasonRuntime/Cargo.toml -p reasonscript-compiler-core
ReasonRuntime/target/debug/reason-compiler tokens < examples/v0_5/002_single_calculation.rsn
ReasonRuntime/target/debug/reason-compiler lower < examples/v0_5/002_single_calculation.rsn
ReasonRuntime/target/debug/reason-compiler compile < examples/v0_5/002_single_calculation.rsn
```

The executable reads UTF-8 from stdin or explicit source files. Each invocation writes one JSON value to
stdout. Errors return a nonzero status with a diagnostic. Token offsets are
half-open byte ranges. Lines and columns count from one, and UTF-16 columns
count from zero.

Both IR commands accept modules and models. For example, save
this module as `demo.rsn` and pipe it into either command.

```rsn
module Demo {
  pub fn Above(x: int, limit: int) -> bool {
    if x > 0 {
      return Double(x) > limit
    }
    return false
  }
  fn Double(x: int) -> int { return x * 2 }
  calculation Answer -> bool {
    result = Above(21, 40)
  }
}
```

Give every parameter and function return a type. Available types include
`int`, `float`, `bool`, `string` and the composite types below. Only `pub fn` and `export fn` populate the input ABI. Calls
can use positional arguments, forward references and qualified
names. The native compiler checks argument counts and types even on qualified
calls, where the reference frontend can defer or omit those checks.
Unresolved calls are rejected.

Use one statement per line, or a single inline return as shown above. Use
`let` to declare a local and `name = expression` to update it. Parameters
and iteration variables are read-only. A block can update an outer local,
but names declared inside it do not escape.

Use Boolean tests with `if`, `elif` and `while`. Supply a final `else` or a
fallback statement so every function path returns and every calculation
ends in `result =`. Loops alone do not establish a guaranteed return.
`break` and `continue` target the innermost `while`, `loop` or `for`.

```rsn
module Scores {
  pub fn SumPositive(values: [int]) -> int {
    let total = 0
    for value in values {
      if value <= 0 {
        continue
      }
      total = total + value
    }
    return total
  }
  calculation Answer {
    result = SumPositive([3, -1, 4])
  }
}
```

## Composite values

```rsn
module Scoring {
  struct Point {
    x: int
    y: int
  }
  calculation Answer {
    let points: [Point] = [Point { x: 1, y: 3 }]
    points[0].y = 5
    let pair = (points[0].x, points[0].y)
    let scores: map<string, int> = map {
      "first": pair.0
      "second": pair.1
    }
    let keys: set<string> = set {
      "first"
      "second"
    }
    let total = 0
    for key in keys {
      total = total + scores[key]
    }
    result = total
  }
}
```

Use zero-based indexing for arrays, including nested arrays. Use `array.append(xs, x)`,
`array.prepend(xs, x)` or `array.concat(xs, ys)` to produce a new array. A
field or index assignment mutates the original value, including aliases made
with `let b = a`. Separate array and struct literals stay independent.
Use `(string, int)` for a tuple type and `pair.0` to read its first item.
All four collection kinds support `.length`.

Use one entry per line for map and set literals. Keys and set items must be
scalars. Iteration preserves declaration order. A map yields key/value tuples.
Index assignment updates an existing key. A missing key gives `RT-INDEX-002`.
Literal duplicates are diagnosed during compilation. Dynamic duplicates give
`RT-COLLECTION-001`. Direct map and set equality ignores entry order.

The reference compiler cannot lower tuple, map or set literals. These native
extensions use existing IR operations and private helper functions. The wire
representation of a tuple is an array, a set is an array of items, and a map
is an array of two-element arrays. For example, pass
`{"scores":[["first",1],["second",5]]}` to an entry with parameter
`scores: map<string, int>`. Map lookup is linear. Dynamic uniqueness checks
and unordered equality can take quadratic time and consume VM loop budget.
Use top-level map and set parameters for duplicate validation at entry.
Nested containers use structural array equality for their contents.

Expressions support ASCII names, decimal numbers, booleans, unescaped strings,
parentheses, unary negation, logical operators, comparisons, `+`, `-`, `*`, `/`
and `%`. Put calculations before other calculations that read them at runtime.
Graph syntax and general multiline expressions
remain outside this subset. Type annotations are limited to 24 levels.

## Linking modules and files

Pass source files as positional arguments to lower or compile a package.
The Rust API accepts the same ordered units through `compile_sources`.
No Python process, manifest lookup or automatic directory scan is involved.
Supply every required source explicitly. The stdin form accepts multiple
modules in one source. The tokens command still reads one source from stdin.

For example, save these two files and run the following command.

```sh
ReasonRuntime/target/debug/reason-compiler compile app.rsn math.rsn
```

`app.rsn`

```rsn
model App {
  import demo.Math as m
  calculation Answer {
    result = m::Twice(21)
  }
}
```

`math.rsn`

```rsn
package demo
module Math {
  pub fn Twice(x: int) -> int { return x * 2 }
}
```

The result is 42. A package declaration in any unit applies to every module.
Multiple declarations must agree. The public entry is `demo.Math::Twice`.
A direct call can also use `demo::Math::Twice(21)`. An unaliased module
import exposes public names. Select a single symbol with
`import demo.Math.Twice as Double`. Imports never expose private declarations.
For an unpackaged source, the reference frontend permits unknown dotted
external imports. Calls still require an available definition.

The package pipeline omits single-source call spans from merged IR.
File diagnostics from tokens carry a zero-based `source_index` in addition
to the line and column. Functions can share a short name across modules.
Calculation IDs and type names must be unique within the program.
The opaque Tensor signature is accepted for pass-through functions.
Its JSON input remains unsupported, as in the existing ABI.

The native compiler resolves bare imported function calls to their defining
IDs and imported calculation aliases to the original calculation names.
This avoids unresolved runtime names in reference IR. Qualified calculation
reads are supported even when the reference lowerer rejects them. If a
calculation depends on another module's later calculation, the native compiler
orders execution by dependency with input order as the tie breaker.
Otherwise it preserves the reference order.

## Optional values, enums and match

Use an explicit type for `none`, such as `let value: optional<int> = none`.
Construct populated values with `some(42)` and qualify enum values with their
type, such as `Color.Red`. Try compiling `examples/v0_5/009_optional_match.rsn`.

```rsn
module Demo {
  enum Color {
    Red
    Blue
  }
  fn Score(value: optional<Color>) -> int {
    match value {
      some(color) => {
        match color {
          Color.Red => return 1
          Color.Blue => return 2
        }
      }
      none => return 0
    }
  }
  calculation Answer {
    result = Score(some(Color.Blue))
  }
}
```

Arms support literals, numeric ranges (`1..4` or `1..<4`), struct patterns,
alternatives with the same bindings, and a final `_` or `default`. Bindings
are local to the arm and its optional `when` guard. Guarded arms do not count
toward coverage. Pattern nesting is limited to 24 levels. For public entries,
pass JSON null for an absent optional and the underlying input for a present
one. The existing input ABI does not accept enum parameters from JSON.

## Output and limits

`lower` mirrors the reference's unoptimized IR, including unreachable merge
blocks when all arms exit. Use `compile` before IR validation and execution.
It removes unreachable blocks, simplifies constant branches, inlines eligible
single-block functions, reuses local expressions and moves safe loop-invariant
conditions out of loops. Control flow nesting is limited to 32 levels.
Recursive calls remain calls. Source expressions
allow up to 64 operands and unary or grouping prefixes in total. Inlining
has a separate limit of 8,192 node visits per template or expression and
96 levels of expansion. Exceeding a limit reports `NATIVE-LIMIT`.

Neither command runs Python, executes the program or creates a trusted build
record. Use `reason build` for regular projects.

Run the unit and differential checks with the existing Rust host available.

```sh
cargo test --locked --manifest-path ReasonRuntime/Cargo.toml -p reasonscript-compiler-core
python3 -m pytest -q tests/test_native_compiler.py
```
