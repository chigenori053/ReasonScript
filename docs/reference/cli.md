# ReasonScript CLI reference

Run `reason help` for the installed command surface. Add `--json` when a
command is consumed by an agent, script, or CI job.

## Canonical CI

```sh
./reason ci --json
```

Runs the canonical v0.5 validation pipeline.

## Checking packages and graph operations

Run `reason workspace PATH` at the project root to index a package. Its import
edges use the compiler's namespace resolver, including a package declared in
another source file. For example, `import crossrun.model` points to module
`model`. Unresolved imports retain the full path in WS-009. Incomplete
sources can still be indexed using the legacy scanner. Use `reason check`
for full validation.

For a repository containing independent projects, place a `reason.index.toml`
at the directory passed to `workspace`, `scan`, `summary` or `index`. Use the
flat string fields `name`, `version`, `language` and `workspace` as in the
repository root example. A local `reason.toml` takes precedence. This index
configuration does not affect build or run discovery.

- `data` lists relative directories of fixtures or generated files. These stay
  in the inventory without contributing declarations or imports.
- Each nested `reason.toml` outside data starts a package scope. In the
  `standalone` directories each remaining source has its own scope. All other
  sources share the root scope. Both directory lists default to empty.
- Dependency nodes use `relative/path::Name` (root `.::Name`) except runtime
  calls. Nested Git checkouts and directory symlinks are skipped. Linked
  source files are indexed at their local path.

Use `reason check probe.rsn --json` for a graph query or transaction. It checks
bindings and operations without opening the graph or writing a transaction.
Use `--diagnostic-format json` for the standard diagnostics document. Execution
requires `reason run probe.rsn --allow-read` and transactions also need
`--allow-write`. A graph declaration or binding alone follows the regular
language grammar.

## Inspecting a native host

Run `reason-runtime-host verify-native` on the exact executable being deployed.
For scoped reports, `unsafe_blocks` covers the crates listed in `unsafe_scope`.
The host and VM forbid unsafe Rust at compile time. A GPU build reports
`gpu_enabled` and lists first-party GPU exceptions in `gpu_unsafe_sites`,
one file per block. Third-party crates and drivers are outside this check.
Earlier hosts omit the scope and GPU fields.

## Native SVG plots

```sh
./reason visualization plot examples/visualization/plot.json --output /tmp/plot.svg --json
```

`plot` reads a `reasonscript-plot/0.1` JSON specification and writes a
deterministic SVG file. It supports numeric line, scatter, and bar series;
rectangles, circles, and text annotations; and rectangular heatmaps with a
color scale and optional row/column labels. An example with all three layers
is in `examples/visualization/plot.json`. Colors use `#RRGGBB`, and coordinates
are in data units. Axis bounds are inferred unless `x_axis.min/max` or
`y_axis.min/max` are supplied. The output directory must already exist.

This is the first native plotting surface. The existing Python visualization
reference implementation remains available for its broader chart set and
optional Matplotlib renderer; PNG export and a ReasonScript language API for
these native plots are not yet provided.

## Source and Project Validation

```sh
./reason check <source.rsn>
./reason check <source.rsn> --diagnostic-format json
./reason check
./reason check --diagnostic-format json
```

Validates a ReasonScript source file or the current package workspace without building runtime artifacts.

- `--diagnostic-format text` (default): Emits human-readable diagnostics.
- `--diagnostic-format json`: Emits deterministic JSON document adhering to `reasonscript-diagnostics/1.0`.

## Program and Project Execution (`reason run`)

### English
Executes a standalone source file or a package project.

```sh
# Standalone source file execution
./reason run <source.rsn>
./reason run <source.rsn> --json

# Project execution (from project directory)
./reason run
./reason run <entry>
./reason run --entry <entry>
./reason run --package <pkg> --json
```

Use `--device cpu`, `--device auto` or `--device gpu` to select Tensor
execution. The default remains CPU. The latter two select `native-fast`
unless `REASONSCRIPT_NUMERIC_MODE` is already set. Explicit
`compat-reference` keeps automatic execution on CPU and rejects forced GPU
execution. `REASONSCRIPT_GPU=0|auto|1` provides the equivalent host selection
with numeric mode configured separately. The CLI device flag takes precedence.
For GPU execution, `REASONSCRIPT_GPU_MIXED=1` enables native FP16 products
with FP32 accumulation and dynamic loss scaling where supported, with a
packed-input fallback. `REASONSCRIPT_GPU_TIMING=1` enables per-dispatch
timestamp queries on supported adapters. Both default to off. Disable
graph reuse with `REASONSCRIPT_GPU_GRAPH=0`, inter-step pipelining with
`REASONSCRIPT_GPU_PIPELINE=0`, or all asynchronous submission with `REASONSCRIPT_GPU_ASYNC=0`.
Set `REASONSCRIPT_GPU_AUTOTUNE=1` to benchmark convolution tile sizes
on first use of eligible mixed-precision shapes. Set
`REASONSCRIPT_GPU_TUNE_DIR` to an absolute directory for reuse across runs.
Profiling creates all pipelines up front. Normal runs compile WGSL entry
points and Metal convolution variants on demand. `initialization_us`
measures device setup before the first dispatch.
On supported Apple GPUs `REASONSCRIPT_GPU_SIMD=0` disables SIMD-group
products. `REASONSCRIPT_GPU_PACK_CACHE=0` disables cached matrix
conversions. With native mixed precision, `REASONSCRIPT_GPU_ACTIVATIONS_F16=1`
packs ReLU and pooling outputs. `REASONSCRIPT_MICROBATCH_BYTES` sets the
workspace budget for `optimizer.microbatch_size`.
Set `REASONSCRIPT_GPU_STORAGE_F16=1` with native mixed precision
for compact dataset storage. Independently, `REASONSCRIPT_TENSOR_SAVE_F16=1`
writes f32 tensor files in the optional lossy binary16 format.
See [GPU setup and supported operations](../standard-library.md#experimental-gpu-computation).

- **On-Demand Build**: If runtime artifacts are not built yet, `reason run` automatically triggers `reason build` to lower the source into computation IR before execution.
- **Deterministic Entry Resolution**:
  - If no entry is specified:
    1. If the project contains exactly one calculation, it is selected automatically.
    2. If multiple calculations exist and one is named `Main` or `main`, it is prioritized.
    3. If multiple calculations exist without a `Main`, execution stops with `AmbiguousEntry` listing all available candidates.
  - If an explicit `<entry>` is specified and not found, execution halts with `UnknownEntry` displaying available calculation candidates.
- **Exit Codes**:
  - `0`: Successful execution.
  - `1`: User/CLI error, ambiguous entry, missing source, or unknown entry.
  - `2`: Build failure, IR compilation failure, or runtime panic/exception.

### 日本語 (Japanese)
単一ソースファイルまたはパッケージプロジェクトを実行します。

```sh
# 単一ソースファイルの直接実行
./reason run <source.rsn>
./reason run <source.rsn> --json

# プロジェクト実行（プロジェクト直下で実行）
./reason run
./reason run <entry>
./reason run --entry <entry>
./reason run --package <pkg> --json
```

- **オンデマンドビルド**: ビルド成果物が未生成の場合、`reason run` は自動的に `reason build` を実行して IR を生成した後に実行します。
- **決定論的エントリ解決**:
  - エントリが未指定の場合:
    1. プロジェクト内に calculation が 1 つのみの場合はそれを自動実行します。
    2. 複数の calculation が存在し `Main` または `main` がある場合はそれを優先実行します。
    3. それ以外の複数 calculation が存在し一意に定まらない場合は、暗黙選択を行わず候補一覧を表示して `AmbiguousEntry` エラーで停止します。
  - 明示的に `<entry>` を指定して見つからない場合は、候補一覧を表示して `UnknownEntry` エラーとなります。
- **プロセス終了コード (Exit Codes)**:
  - `0`: 正常終了。
  - `1`: ユーザー入力エラー、エントリの曖昧性、ソース不在、未知のエントリ。
  - `2`: ビルド失敗、IR コンパイル失敗、実行時エラー。



## Native execution traces

```sh
./reason run program.rsn --json --trace
./reason run program.rsn --json --trace=delta
./reason run program.rsn --json --trace=full
./reason run program.rsn --json --trace=sampled
./reason run program.rsn --allow-write --trace-output run.jsonl --json
./reason run program.rsn --trace=delta --trace-checkpoint-interval 100 --trace-max-bytes 104857600
```

Tracing is optional. Both bare `--trace` and `--trace-output PATH` select
delta by default. Recording a trace can take far longer than the computation itself on
loop-heavy programs, so enable it only when you need the journal. Delta records
changed paths instead of complete before/after states for every iteration. Full mode retains
the previous `previous_state` / `updated_state` loop-snapshot interface. Sampled
mode retains the first 100 events, every 100th event, and the final 100 events;
gaps are intentional and are not a complete replay log. Off records no trace
payloads.

The default checkpoint interval is 1,000 events, and the first event in each
function frame includes a checkpoint. An interval of `0` disables subsequent
periodic checkpoints. Checkpoints represent the resulting visible state of the
event. Delta paths are JSON Pointers and changes use ordered `add`, `remove`, or
`replace` operations. Add an empty container before its children. Remove its
children before removing the empty container. Apply array edits in order
using dense indices. Removing the first map entry emits removals at
`/m/0/1`, `/m/0/0`, then
`/m/0`. The last removal shifts later entries automatically. A set removal
at `/s/0` needs one edit. Internal vacant slots never appear in paths.
A `state_finalize` event flushes writes after the last loop.
`frame_id` identifies each function frame, and `parent_event_id` connects its
previous recorded event. Hashes describe visible serialized values, including
opaque handle representations, rather than opaque Tensor/builder payloads.

The default positional mode uses `sha256-xor-leaves/1`. Hash compact JSON
`[path_segments, value]`
for every scalar and container marker, XOR those 32-byte hashes, then SHA-256 the
accumulator. Object markers are `{"object":true}` and Array markers are
`{"array_length":N}`. Root bindings are separate paths; there is no outer root
object marker. This allows a write to update the hash without rescanning a
large unrelated Array. Hashes are deterministic state fingerprints, not
authentication tokens.

The default trace budget is 104,857,600 bytes across retained state, Tensor,
Vision, complex and reasoning event payloads, measured as compact JSON. If exceeded,
recording stops with warning `TRACE-BUDGET-001` in `trace_diagnostics`; execution
continues. Outer CLI/result envelopes may repeat those payloads and are not
included in the budget. The native request accepts these settings in
`context.trace` (`mode`, `state_hash`, `checkpoint_interval`, `checkpoint_format`,
`change_format`, `max_bytes`). An explicit mode
takes precedence over the legacy `enabled` flag.

### Share changes across aliases

```sh
./reason run program.rsn --trace=delta --trace-change-format shared \
  --trace-checkpoint-format row-delta --json
```

Use `--trace-change-format shared` when one write is visible through
many aliases. Delta and sampled traces support it with any checkpoint
format. The native setting is `context.trace.change_format`. The default
`expanded` emits the usual `changes` array. With sharing enabled, events
without repeated paths still use `changes`. Events containing alias groups
use `shared_changes` with schema `reasonscript-state-changes/1.0`.

Read `shared_changes.groups` in order. An entry can be a normal absolute
edit or a group like this one.

```json
{"paths":["/a","/b"],"edits":[{"operation":"remove","path":"/0","old":7,"new":null}]}
```

For each prefix in order, apply all edits in order. Concatenate the prefix
and relative JSON Pointer directly, keeping existing escapes. An empty
suffix targets the prefix itself. A group with `"paths":"previous"` uses
the most recent explicit list in this event. Never carry paths into the
next event. Changes remain independent of checkpoint history and sampling.

For map value writes, the runtime can share the collection paths across
different rows. For example, a group with paths `["/a","/b"]` and edit
path `/0/1` updates the first row's value at both aliases. A subsequent
group with `"paths":"previous"` and edit path `/2/1` updates the third
row. Older traces can include the row and value in the prefix instead.
Both encodings use the same concatenation rule.

Python readers can call `expand_state_changes(event)` from
`frontend.computation_ir.rust_bridge` for a detached list of absolute edits.
The default limits are 1,000,000 edits and 104,857,600 compact UTF-8 JSON
bytes per expanded list. Adjust `max_changes` and `max_bytes` for larger
trusted events. `iter_resolved_state_events` also expands shared changes,
using `max_changes` and `max_change_bytes`. Raw JSONL readers preserve the
wire format. Trace budgets count the selected representation.

### Reuse path lists across collections

```sh
./reason run program.rsn --trace=delta --trace-change-format dictionary --json
```

Use `context.trace.change_format = "dictionary"` to reduce repeated paths
when writes alternate between aliased maps or sets. It supports delta
and sampled tracing, including JSONL output and all checkpoint formats.
Events without alias groups retain `changes`.

Grouped events use `shared_changes` with schema
`reasonscript-state-changes/3.0`. Read the groups in order using the
[version 1 edit rules](#share-changes-across-aliases) with the following
rules for `paths`.

* Start each event with an empty dictionary. Number the first four
  explicit lists containing 2 through 2,048 paths from 0 through 3 in
  order of appearance. Larger lists and additional lists apply directly
  to their group and occupy no slot.
* An integer selects an already numbered list. For example, after lists
  `["/a","/b"]` and `["/x","/y"]`, a group with `"paths":0` and edit path
  `/2/1` updates `/a/2/1` and `/b/2/1`. Never reorder groups or replace
  a numbered list within the event.
* Reject unknown indices, forward references and the version 1 string
  `"previous"`. Discard all slots before reading the next event.

Use `expand_state_changes` or `iter_resolved_state_events` to resolve
the indices. Expansion limits count the absolute edits. The trace byte
budget counts the encoded groups. Existing readers that only understand
versions 1 and 2 can continue to use `shared` or `auto`.

### Select change storage automatically

```sh
./reason run program.rsn --trace=delta --trace-change-format auto \
  --trace-checkpoint-format row-delta --json
```

Set `context.trace.change_format` to `auto` in native requests. Use it
with delta or sampled tracing and any checkpoint format. The default
remains `expanded`. The VM chooses the smaller compact UTF-8 JSON
representation for each event, including the field name. It calculates
the size of repeated paths without expanding the shared edits. A tie
uses absolute paths. The choice concerns changes only. The
`checkpoint_format` option still controls state snapshots.

* Empty events retain `"changes":[]`.
* `compact_changes` holds absolute edits in order. Each edit is an array
  `[operation, path, old, new]`.
* `shared_changes` with schema `reasonscript-state-changes/2.0` holds
  `groups`. Each entry is an absolute edit tuple or a pair
  `[paths, edits]`. A pair uses relative edit tuples. A null `paths`
  repeats the previous explicit path list in this event. Apply all edits
  to each prefix in order, as in version 1.

For example, `[["/a","/b"],[["replace","/0",1,2]]]` replaces the first
element at both paths. Use `expand_state_changes` or
`iter_resolved_state_events` as above for either version. The expansion
limits apply to the reconstructed absolute edits.

### Keyed state hashes

Use `./reason run program.rsn --trace=delta --trace-state-hash keyed`
when deleting many map or set entries. The runtime request equivalent is
`context.trace.state_hash = "keyed"`. Delta and sampled modes support this
option, including JSONL output. Keep the same trace options when resuming an
execution checkpoint. Existing readers can keep using the default
`positional` setting. Select the verifier by the hash prefix. JSON Pointer
paths, dense checkpoint arrays and replay operations stay the same.

To reproduce `sha256-xor-keyed/1` from the visible JSON state, use the
same compact leaf encoding, XOR and final SHA-256 as positional mode.
Start at each root binding and process scalars and objects as above.
For every array, including ordinary arrays, apply these rules in order.

1. A scalar or enum object uses its compact JSON text as a token. An enum
   object contains exactly the string fields `enum_name` and `variant_name`.
   For a two-element row with a scalar or enum key, use the compact text
   of `[key]` as the token. Tokens are strings. Use the runtime's compact
   UTF-8 JSON encoding with sorted object keys.
2. If any row lacks a token or tokens repeat, use positional mode for the
   whole array subtree. Re-evaluate this rule after ordinary array edits.
3. Otherwise emit the marker `{"keyed":N}` at the array path. In iteration
   order, emit `{"link":[previous,token]}` at that same path for each row.
   The first predecessor is JSON null. For a pair, recursively process
   its value at the array path extended by its token. For example, the
   value of the entry `[7,"Ada"]` in `m` uses the path `["m","[7]"]`.

This fingerprint depends on visible order and values. Different edit
histories that produce the same visible state give the same fingerprint.

### Share collections in state checkpoints

```sh
./reason run program.rsn --trace=delta --trace-checkpoint-format shared --json
```

Use `shared` with delta or sampled traces when many bindings point to
the same native map or set. The native request field is
`context.trace.checkpoint_format`. The default `dense` writes the usual
`checkpoint` object. With `shared`, each checkpoint event carries a
self-contained `shared_checkpoint` object, including in JSONL output.
This choice is independent of compact evidence storage.

In `reasonscript-state-checkpoint/1.0`, owner 0 is the `bindings` object.
Positive IDs number the arrays in `collections` starting at 1. Each
`links` entry replaces the null at its owner's relative `path` with
the collection identified by `target`. Path segments are strings and
array indices are zero-based. Unlinked nulls are literal. IDs are local
to one event. Repeated references share a body even inside other
collections. Separate collections with equal contents keep separate IDs.

Python readers can call
`frontend.computation_ir.rust_bridge.expand_state_checkpoint(event)`
on either kind of checkpoint event to obtain independent binding values.
The helper rejects invalid links, cycles, unreachable bodies and nesting
deeper than 256. Its `max_nodes` argument defaults to one million expanded
objects, arrays and scalars combined. File readers leave sharing intact.

### Reuse unchanged collections across state checkpoints

```sh
./reason run program.rsn --trace=delta --trace-checkpoint-interval 1 \
  --trace-checkpoint-format incremental --json
```

Use `incremental` with delta or sampled tracing when large maps or sets
stay unchanged between checkpoints. A changed body is written in full.
Bindings and links are always current, so changing a nested collection
can leave the outer body reusable. Frequent mutations or small collections
can make the extra metadata cost more than it saves.

Read the loop events in order, including when using JSONL. For example,
given the runtime's `metadata["loop_trace"]` array, use

```python
from frontend.computation_ir.rust_bridge import (
    expand_state_checkpoint, iter_resolved_state_events,
)

for event in iter_resolved_state_events(metadata["loop_trace"]):
    if "shared_checkpoint" in event:
        bindings = expand_state_checkpoint(event)
```

The iterator retains one reference table per active frame depth. Treat
the returned shared 1.0 bodies as read-only. Expansion is optional.
In `reasonscript-state-checkpoint/2.0`, a `{"reuse": N}` entry
in `collections` takes array N (one-based) from the resolved table at
`base_event_id` in the same frame. All links use the current table.
The base must be the last checkpoint marked `durable` for that frame.
Replace the table at `frame_depth` only for durable checkpoints and
discard deeper tables when returning to a caller. Temporary samples can
be evicted and never serve as bases. A checkpoint without a base can be
read independently. After 31 dependent levels the next checkpoint stores
all bodies again. Missing bases or invalid indices cause a reader error.

This trace option works independently of `--incremental`, which controls
whether an execution checkpoint file depends on a parent file.

### Save changed collection rows

```sh
./reason run program.rsn --trace=delta --trace-state-hash keyed \
  --trace-checkpoint-format row-delta --trace-checkpoint-interval 1 --json
```

Choose `row-delta` for large native maps and sets with frequent small
edits. It supports delta and sampled tracing. Use the same
`iter_resolved_state_events` reader as for incremental tracing. A reader
must keep the last durable collection table for each active frame depth.

In `reasonscript-state-checkpoint/3.0`, each entry in `collections` is
a full array, a whole-body reuse reference or a row patch. For example,
given the first base collection `[10,20,30,40]`, the following patch
produces `[10,35,40,50]`.

```json
{"patch":1,"length":4,"remove":[1],"replace":[[2,35]],"append":[50]}
```

`patch` is a one-based collection number at `base_event_id`. Check the
original row count against `length`. Both `remove` and `replace` use
zero-based indices in the original dense array. Indices in each list
must increase strictly, and the lists must be disjoint. Preserve the
order of survivors, append the new rows, then resolve the current links.
Each original body can supply at most one collection in the new table.

The VM tracks up to 128 distinct removed or modified original rows per
body. Additional rows come from the live suffix. The VM writes a full
body when that tracking limit is exceeded, a patch would cost at least
as much as the array, or a new independent checkpoint is needed.
Use `incremental` when whole-body reuse alone is sufficient.

### Stream a trace to disk

Use `--trace-output run.jsonl --allow-write` for standalone VM calculations
or a project run. Choose a **new** relative path under the source directory
or project root. The parent directory must already exist. The write grant
also applies to the program. Use trusted programs and directories. Combine
the option with `--trace=full` or `--trace=sampled` as needed. Off mode
and the standalone `--resident` CLI do not accept file tracing.

During execution, follow complete lines in `run.jsonl.partial`. The last
line may still be in progress. On native success the host publishes
`run.jsonl` without overwriting an existing file. This requires hard links
in the destination directory. A controlled failure removes the temporary
file. A process kill or a filesystem failure can leave a partial file.
Inspect it and choose a fresh name before retrying.

The JSON response reports `runtime_result.trace_file` with the path,
event count, file size in bytes and SHA-256 checksum. Event arrays are
empty. Check `runtime_result.trace_diagnostics` for budget truncation.
See the [file format and Python reader](../language-reference.md#external-trace-files).

### Save reasoning and causal records

```sh
./reason run program.rsn --allow-write --trace-output reasoning.jsonl \
  --trace-scope all --trace-max-file-bytes 268435456 --json
```

The default `--trace-scope events` keeps the version 1 file format.
`--trace-scope all` selects version 2, enables `rus_with_state`, full
executable units and full causal evaluation from native observations.
It leaves the separate state causality projection at its default.
The [native API](../language-reference.md#stream-reason-units-evidence-and-causal-analysis)
offers independent projection settings.

Expanded Evidence and relation records can make the file substantially
larger. Use `--trace-max-file-bytes N` to bound disk output in either
scope. Exceeding this limit fails the run and discards the partial file.
`--trace-max-bytes` controls ordinary event recording independently.

### Limit causal graph memory during long runs

```sh
./reason run program.rsn --allow-write --trace-output analysis.jsonl \
  --trace-scope all --trace-graph disk --trace-max-graph-bytes 134217728 --json
```

`--trace-graph disk` uses a temporary SQLite graph for this run. It requires
`--trace-scope all` and a new trace output path. Use a writable directory
with space for both the database and the final trace. The default is
`--trace-graph memory`. Disk mode trades additional I/O for lower memory
usage on large graphs.

`--trace-max-graph-bytes` limits the temporary database in 4 KiB pages.
`--trace-max-file-bytes` limits the JSON Lines file. The response includes
`runtime_result.trace_file.graph.bytes` for the temporary database size.
See [disk-backed causal evaluation](../language-reference.md#disk-backed-causal-evaluation)
for ordering, cleanup and remaining memory costs.

Machine interfaces are defined by `schemas/state_delta_trace.schema.json`,
`schemas/semantic_reasoning_event.schema.json`, and
`schemas/runtime_request.schema.json`. A runnable example is
`examples/v0_5/009_relation_state_pruning.rsn`.

## Phase 8 Golden Validation

```sh
./reason phase8-golden validate --json
```

Validates Phase 8 golden fixtures and generated reasoning artifacts.

```sh
./reason phase8-golden update --json
```

Controlled maintenance command. Use only when intentionally updating approved golden artifacts after a specification, compatibility policy, or intentional behavior change.

## ReasoningModel

```sh
./reason reasoning-model validate <file> --json
```

Validates a `reasonscript-reasoning-model/1.0` artifact.

## ReasoningEvaluationReport

```sh
./reason reasoning-eval evaluate <reasoning-model.json> --json
./reason reasoning-eval validate <evaluation-report.json> --json
```

Evaluates a ReasoningModel or validates an existing `reasonscript-reasoning-evaluation-report/1.0` artifact.

## ReasoningRuntimeResult

```sh
./reason reasoning-runtime run <source.rsn> --json
./reason reasoning-runtime build-model <source.rsn> --json
./reason reasoning-runtime evaluate <source.rsn> --json
./reason reasoning-runtime validate <runtime-result.json> --json
```

Generates, evaluates, or validates Phase 8 runtime reasoning artifacts.

## Tensor data files

```sh
./reason tensor import --from json --input data.json --output data.rstensor
./reason tensor import --from csv --input data.csv --output data.rstensor --dtype f32
./reason tensor import --from npy --input data.npy --output data.rstensor
./reason tensor inspect data.rstensor --json
./reason tensor verify data.rstensor --json
```

`reason tensor import` converts rectangular JSON arrays, CSV rows, or NumPy
arrays into the canonical checksum-bearing `.rstensor` profile. NumPy import
requires the optional `numpy` package; JSON and CSV import are dependency-free.
Existing output files are rejected unless `--overwrite` is supplied.

ReasonScript source reads and writes these files with `tensor.load` and
`tensor.save`. Runtime file access remains opt-in:

```sh
./reason run train.rsn --allow-read --allow-write --json
```

Paths are resolved relative to the source file directory and cannot be absolute
or escape that resource root.

## CodeViewer

```sh
./reason view <source.rsn>
./reason view <source.rsn> --stage ir
./reason view <source.rsn> --plain --stage plan --width 100
./reason view <source.rsn> --json
./reason view <project-directory>       # browse a project's file tree instead
./reason view                            # same, rooted at the current directory
```

Browses a `.rsn` source file alongside its compiled Surface AST, Semantic
AST, Reason IR, and ExecutionPlan, correlating whichever declaration
contains the cursor with the stage nodes that came from it.

Passing a directory (or nothing at all) instead of a file opens the
interactive UI straight into the file-tree overlay, scoped to that
directory, with a shallow `.rsn` file auto-opened underneath so there's
always something to look at while picking a different one.

Options:

- `--stage <source|surface|semantic|ir|plan>` — stage shown first (default
  `source`).
- `--module <name>` — select a module when the source declares more than
  one (default: the first module).
- `--root <dir>` — scope the file-tree overlay to `<dir>` regardless of
  which file was opened (default: the file's own directory isn't used —
  the tree is rooted at the current directory, or at the directory
  argument itself when one was given).
- `--json` — print the full compiled-stage document as JSON and exit; the
  shape is validated by `schemas/code_viewer_document.schema.json`. Requires
  a specific file — a directory or omitted path exits with `CV-007`.
- `--plain` — print one static, non-interactive rendering and exit; useful
  for CI logs and coding agents. `--width <n>` bounds its line length
  (default: the terminal width, or 80). Same file requirement as `--json`.

With no `--json`/`--plain` flag, `reason view` opens an interactive
terminal UI when attached to a real terminal:

| Key | Action |
| --- | --- |
| `1`–`5`, `Tab` / `Shift-Tab` | Switch stage |
| `j`/`k`, `↓`/`↑` | Move the cursor (source pane) or the selection (stage/tree pane) |
| `Ctrl-d` / `Ctrl-u` | Half-page scroll |

## Language Server (`reason lsp`)

### English
Starts the ReasonScript Language Server over stdio (JSON-RPC). Used by editor integrations such as the official VS Code extension (`.rsn` client).

```sh
./reason lsp
./reason lsp --stdio
```

- **Features**:
  - Real-time diagnostics on `textDocument/didOpen`, `textDocument/didChange`, `textDocument/didSave`.
  - Hierarchical Document Symbols (`textDocument/documentSymbol`) for models, modules, functions, calculations, structs, enums, consts, states, transitions, relations, and goals.
  - Workspace Symbols (`workspace/symbol`) supporting case-insensitive query filtering and integer `SymbolKind` codes across all open documents and builtins.
  - Find References (`textDocument/references`) excluding comments, accurately mapping references across workspace documents.
  - Signature Help (`textDocument/signatureHelp`) for user-defined functions and built-in runtime/vision APIs with parameter hints and active parameter tracking.
  - Semantic Tokens (`textDocument/semanticTokens/full`) delivering standard 5-element relative delta encoding for rich syntax highlighting (keywords, types, functions, variables, strings, numbers, comments).
  - Rename Symbol (`textDocument/prepareRename` & `textDocument/rename`) validating identifier tokens, preventing keyword/built-in clashes and symbol collisions, and producing atomic workspace-wide edits.
  - Document Formatting (`textDocument/formatting`) providing 4-space indentation, normalized operator/brace spacing, and idempotent text edits.
  - Hover (`textDocument/hover`) with markdown signatures, visibility, type info, doc comments (`///`), and local variable/parameter inspection.
  - Go to Definition (`textDocument/definition`) resolving local variables/parameters, same-module declarations, qualified names (`Model.Member`), and cross-file exports.
  - Cancellation (`$/cancelRequest`) and QuickFix code actions.
- **Document Targeting**: Only ReasonScript files (`.rsn`) are served. Legacy or foreign extensions (`.re`, `.res`, etc.) are ignored.

### 日本語 (Japanese)
stdio 経由 (JSON-RPC) で ReasonScript Language Server を起動します。公式 VS Code 拡張（`.rsn` 専用クライアント）などのエディタ統合から利用されます。

```sh
./reason lsp
./reason lsp --stdio
```

- **機能**:
  - `didOpen` / `didChange` / `didSave` 時のリアルタイム診断配信。
  - 階層型ドキュメントシンボル (`textDocument/documentSymbol`): model, module, fn, calculation, struct, enum, const, state, transition, relation, goal などの構造ツリー。
  - ワークスペースシンボル (`workspace/symbol`): 大文字小文字不問のクエリフィルタリング、整数値 `SymbolKind` コードの返却、開いている全ファイルおよびビルトインシンボルの網羅。
  - 参照検索 (`textDocument/references`): コメント（行コメント・ブロックコメント）を除外したワークスペース全域の正確な参照箇所収集。
  - シグネチャヘルプ (`textDocument/signatureHelp`): ユーザー定義関数およびランタイム・ビジョン組み込み API の引数案内と `activeParameter` 追跡。
  - セマンティックトークン (`textDocument/semanticTokens/full`): 標準 5 要素相対デルタエンコードによる高精度シンタックスハイライト（キーワード、型、関数、変数、文字列、数値、コメント）。
  - シンボルリネーム (`textDocument/prepareRename` & `textDocument/rename`): 識別子範囲の事前検査、予約キーワード・ビルトイン・既存シンボル衝突の防止、ワークスペース一括置換 `WorkspaceEdit` 生成。
  - ドキュメントフォーマット (`textDocument/formatting`): 4スペースインデント、演算子・波括弧周辺の空白正規化、冪等性を保証した一括整形。
  - ホバー表示 (`textDocument/hover`): Markdown 形式のシグネチャ、可視性、型情報、ドキュメントコメント (`///`)、ローカル変数/引数のインスペクション。
  - 定義へ移動 (`textDocument/definition`): ローカルスコープ（引数・変数）、モジュール内シンボル、修飾名 (`Model.Member`)、別ファイル公開シンボルの解決。
  - キャンセル処理 (`$/cancelRequest`) および QuickFix アクション。
- **対象ドキュメント**: ReasonScript ソースファイル (`.rsn`) のみを対象とし、旧拡張子や他言語 (`.re`, `.res` 等) は対象外となります。

| `n` / `p` | Jump to the next/previous declaration — or the next/previous search match once `/` has been used |
| `/` | Search the source text; `Enter` confirms, `Esc` cancels |
| `Enter` | Focus the stage pane |
| `Esc` | Clear an active search, otherwise return focus to the source pane |
| `y` | Copy the selected stage node's JSON pointer to the clipboard |
| `d` | Toggle a summary of every stage's diagnostics |
| `e` | Toggle the file-tree overlay for the current project |
| `?` | Toggle this key list |
| `q`, `Ctrl-c` | Quit |

While the file tree is open (`e`): `j`/`k` move, `l`/`Enter` opens a file
or expands a directory, `h` collapses a directory (or jumps to its
parent), and `Esc` closes the tree without changing the open file. The
file currently open is always highlighted, and reopening the tree
re-reveals wherever that file is, even after browsing elsewhere.

Non-interactive environments (a pipe, a CI job, an agent) automatically get
the `--plain` rendering instead of the terminal UI, even without passing
`--plain` explicitly — this only applies when a specific file was given;
with a directory or no path, non-interactive environments get the usage
message instead (there's nothing to render non-interactively without a
file).

**Windows**: the interactive UI needs the `windows-curses` package, pulled
in by installing the `viewer` or `full` extra (`pip install
'reasonscript[viewer]'`). Without it, `reason view` still works — it falls
back to the `--plain` rendering and prints a note to stderr instead of
failing.

## Project Management and Manifest Contract

### Project Initialization (`reason init`)

```sh
reason init <project-name>
```

Initializes a standard ReasonScript project structure:

- `.gitignore` (excludes `target/` and artifacts except `.gitkeep`)
- `artifacts/.gitkeep`
- `README.md`
- `reason.toml` (canonical project manifest)
- `src/main.rsn` (standard entry point)
- `tests/sample_test.rsn` (standard unit test)

### Project Manifest (`reason.toml`)

Standard sections and keys in `reason.toml`:

```toml
[package]
name = "my_project"
version = "0.1.0"
identifier = "my_project"      # normalized package identifier

[project]
name = "my_project"            # defaults to package.name
version = "0.1.0"              # defaults to package.version
reason_version = ">=0.5.0"     # compatible toolchain constraint

[source]
entry = "src/main.rsn"         # entry file (relative, within project root)

[artifacts]
directory = "artifacts"        # artifact output directory (relative, within project root)

[compiler]
language_core = "0.7"          # language core version
platform = "0.2"               # platform version

[runtime]
backend = "RuntimeReal"        # "RuntimeReal" or "HybridRuntime"
max_call_depth = 100           # optional 1..128; default 128
max_loop_iterations = 100000   # optional positive integer; default 10000 block visits per call
max_execution_ms = 5000       # optional five-second VM deadline
max_managed_bytes = 67108864   # optional 64 MiB of live logical VM storage
max_vm_instructions = 1000000  # optional total across calls and calculations
max_expression_depth = 64      # optional depth per IR expression, root at 1
max_expression_steps = 5000000 # optional total IR expression nodes evaluated
max_gpu_resident_bytes = 134217728 # optional 128 MiB of live GPU tensor buffers
max_gpu_dispatches = 10000     # optional compute dispatches across the request
max_output_bytes = 10485760    # optional compact native success response bytes
max_input_elements = 5000000   # optional 1..10000000; default 100000 typed input nodes
max_input_bytes = 536870912    # optional 1..1073741824; compact inputs JSON bytes

[dependencies]
# package dependencies

[capabilities]
# capability declarations
```

`[source]` is optional for legacy manifests. When it is absent, `build`,
`check`, `run`, and project validation recursively discover `src/**/*.rsn`
without requiring `src/main.rsn`. When `[source]` is present, `entry` is
required, must remain inside the project root, is compiled first, and does
not exclude sibling modules under `src/`.

#### Inspecting and overriding execution limits

```sh
./reason run --show-limits --json
./reason run program.rsn --limit max_vm_instructions=100000 --limit max_rank=4 --show-limits
```

Project runs (including frozen builds) and tests use the selected package's
`[runtime]` settings. Single-file VM runs, including `--runtime-only` and
`--resident`, inherit limits from the nearest `reason.toml` starting in the
resolved source directory. A resident file run reloads those limits on
each `run`. File permissions and resource roots follow the existing file
invocation rules. Without a manifest, the host defaults apply.

Repeat `--limit NAME=N` for distinct [execution limits](../language-reference.md#execution-budgets).
Use decimal integers. If the manifest and command line specify the same
setting the smaller value wins. Unknown names and duplicate command line
settings are errors. `--max-execution-ms` and `--limit max_execution_ms=N`
address the same setting. `--show-limits` requests JSON with
`runtime_result.effective_limits` on success or pause. It adds bytes to
the native response. These options apply to VM calculations.

Use `reason run program.rsn --max-execution-ms 5000` for a standalone VM
calculation, or `reason run --max-execution-ms 5000` for a project. A command
line limit can shorten a project deadline. The smaller value applies.
An expired deadline returns `RT-DEADLINE-001` at the next cooperative check.
Compilation and response generation are outside the VM deadline. Allow extra
time for those stages in the bridge watchdog. If the watchdog fires first,
it terminates the process and reports `RTH-TIMEOUT-001`.

To diagnose memory accounting in a metered project, run
`REASONSCRIPT_VERIFY_MANAGED_BYTES=1 ./reason run --json`. This development
setting checks the incremental total against a full scan at every budget
check and asserts on a mismatch. Leave it unset for performance measurements
and normal operation. It has no effect without `max_managed_bytes`.

Input limits apply to typed `--entry`/`--inputs` calls. The byte limit is checked
following transport parsing, before VM input construction. It does not bound
process RSS. The native bridge has an independent 30-second watchdog; set
`REASONSCRIPT_RUNTIME_TIMEOUT` to a positive number of seconds for longer runs.
See [large graph inference](../guides/large-inference.md) for indexed traversal
and independent input, execution, and path budgets.

#### Execution checkpoints

For a long standalone calculation, choose a new path relative to the source
directory. For a project, omit the source file and use the package root.
The parent directory must exist. Use the same program, inputs, resource root,
runtime, trace options and limits on every invocation.

New saves also check the VM's CPU, forced GPU or automatic placement policy,
the explicit microbatch setting and GPU precision and optimization switches
on resume. Keep these settings unchanged, including whether a switch was
explicitly set. A mismatch returns `RT-CHECKPOINT-001` before executing
instructions. The check does not identify a physical GPU or driver.
Older saves without this profile retain their original compatibility checks.
You may toggle `--show-limits` between slices.

```sh
./reason run program.rsn --allow-write --checkpoint-output first.ckpt --pause-after-steps 10000 --json
./reason run program.rsn --allow-read --resume first.ckpt --allow-write --checkpoint-output second.ckpt --pause-after-steps 10000 --json
./reason run program.rsn --allow-read --resume second.ckpt --json
```

Continue only when the CLI reports `status` equal to `paused` and
`runtime_result.checkpoint` names the new file. Each slice counts VM
instructions and terminators, including nested calls. The VM pauses before
the next instruction or terminator at any call depth, including inside
recursion. A single native operation can delay the pause. If execution finishes first, the normal result is returned and
no file is created. An existing destination is never replaced.

Each frame retains its own instruction cursor, locals, loop counters and
trace state. The VM reconstructs pending expressions using the saved values
of completed operands. Arguments evaluated before the pause do not run again.
The checkpoint also preserves shared arrays and structs,
completed calculations, loop visits, instruction charges, memory peaks,
active deadline time, console events and trace state. Time spent suspended
does not count toward the deadline. The VM checks filesystem permissions
again on each invocation. Repeat any permissions needed by the remaining
code. Console messages and the completed external trace are published on
completion. For external traces, keep the same trace destination and grant
write access throughout. Restoration streams recorded projection operations
to rebuild Evidence, Reason Units and causal indexes. Disk use and restore
time grow with recorded history. Checkpoint files are separate from trace
file byte limits. Allow enough space for both during a run.

**Incremental saves**

Add `--incremental` to a command that resumes a parent and saves a new file.
For example, replace the second command above with

```sh
./reason run program.rsn --allow-read --resume first.ckpt --allow-write \
  --incremental --checkpoint-output second.ckpt --pause-after-steps 10000 --json
```

The child stores new projection records and references unchanged state
blocks in the parent. Small or heavily changed states can be cheaper to
store in full. The child still requires the parent. Keep the complete chain
under the same relative paths. The VM verifies every file and parent digest
before executing instructions. Resume the newest file with `--resume` alone.

Standalone saves have generation zero. At generation 32, omit `--incremental`
on the next save to create a new standalone file. Verify that the new save
succeeded before retiring ancestors. Other branches may still need them.
Incremental saves reduce repeated writes. Restore work includes reading all
ancestors and rebuilding the projection. The VM still serializes current
state to find changes. Serialization buffers and the parent block index
require additional process memory outside the logical VM budget.

Resume only files you trust. They contain private execution data in clear
text. A SHA-256 checksum detects accidental changes and provides no sender
authentication. Keep external inputs stable. File writes already performed
remain visible. Resuming the same checkpoint twice can repeat effects that
follow that checkpoint. This mechanism requires an orderly pause. Forced
process termination does not save a new checkpoint.

The VM rejects Reason Object bindings and cannot suspend live tensor handles,
cyclic values or values nested beyond 256 levels. Invalid requests, mismatched
programs, unsupported state and corruption report `RT-CHECKPOINT-001`.
Checkpoint I/O errors report `RT-CHECKPOINT-002`. Cancellation and deadline
expiry remain terminal and publish no checkpoint.

For native integrations use operation `execute_checkpoint` and
`context.checkpoint` with `output` and positive `after_steps`, or `resume`,
or both. Set `incremental` to `true` with both paths for a dependent save.
Python accepts the same dictionary through `run_ir(checkpoint=...)`.
A paused host response has `ok=true`, `calculation_results=null` and
`metadata.checkpoint` with schema, path, cumulative steps, bytes, active
`frames` (including the root), `generation` and optional `parent`. New saves
use `reasonscript-checkpoint/2.0` by default. The runtime can also read
compatible version 1 root checkpoints. Shared state checkpoints select
`reasonscript-checkpoint/3.0`, which requires a version 3 reader. Each
frame rebuilds its live trace from the saved VM locals and checks its
digest. Incremental state tracing selects `reasonscript-checkpoint/4.0`.
It also saves the per-frame collection fingerprints and packs repeated
inline event fields. Use a version 4 reader for these files.
Row-delta traces require a `reasonscript-checkpoint/5.0` reader. These
saves preserve pending row edits in each frame, including suspended callers.
Selecting shared changes with any checkpoint format takes precedence
and requires a `reasonscript-checkpoint/6.0` reader. Version 6 preserves
pending edit groups across pauses within an event.
Automatic change storage selects `reasonscript-checkpoint/7.0`, which
requires a version 7 reader. It also packs loops between snapshots and
reuses consecutive identical alias lists in the saved history, including
the sampled tail. This reuse is private to the execution save. Each
public event still carries all paths needed to resolve its changes.
Dictionary changes select `reasonscript-checkpoint/8.0`. Version 8
reconstructs the pending event's dictionary from its explicit lists on
resume. Collection caches start empty and are independent of event indices.
Keep the same trace settings on resume and throughout an
incremental chain.
On a private native `--serve` pipe, omit `after_steps` and send a single
line like `{"schema":"reasonscript-runtime-pause/1.0","request_id":"run-1"}`
for the active request with an output path. The original execution returns
one reply. Python clients can call `Worker.pause()`. The interactive
`reason run --resident` command does not accept checkpoint options.

#### Diagnostic Policy:
- Truly unknown sections outside known tables (`package`, `project`, `source`, `artifacts`, `compiler`, `runtime`, `dependencies`, `capabilities`) emit `UserWarning: Unknown sections in reason.toml: <sections>`.
- Unknown keys within known sections emit `UserWarning: Unknown keys in reason.toml [<section>]: <keys>`.
- Missing required fields, type errors, or root-escaping paths in `source.entry` / `artifacts.directory` raise `ManifestError`.
- A declared but missing `source.entry` produces `SourceEntryMissing` consistently across `build`, `check`, `run`, and project validation.

---

## Migration of Legacy Source Extensions (`reason migrate extensions`)

### English

The `reason migrate extensions` command safely and deterministically renames legacy ReasonScript source files to the canonical `.rsn` format and updates references in `reason.toml`.

```sh
# Dry-run inspection: report planned migrations and detect conflicts without modifying files
reason migrate extensions --check
reason migrate extensions --check --json

# Execute migration in project or specified directory
reason migrate extensions
reason migrate extensions path/to/project
```

#### Supported Legacy Extensions
- `.re` -> `.rsn`
- `.rei` -> `.rsn`
- `.res` -> `.rsn`
- `.resi` -> `.rsn`
- `.reason` -> `.rsn`
- `.rscript` -> `.rsn`

Non-source artifacts (`.ruo`, `.ruot`, `.vwm`, `reason.toml`) and already canonical `.rsn` files are preserved and never migrated.

#### Safety and Atomicity Guarantees
1. **Never Overwrites Existing `.rsn` Files:** If the target `.rsn` file already exists, migration aborts with `SRC-0004` (Conflict).
2. **Many-to-One and Case-Insensitive Collisions:** If multiple legacy sources map to the same target `.rsn` (or differ only by casing on case-insensitive filesystems), migration aborts with `SRC-0004`.
3. **Symlink Safety:** Symbolic links are rejected with `SRC-0005` to prevent accidental modification of external files.
4. **Atomic Execution with Rollback:** If an unexpected file system error occurs during batch rename, already renamed files are rolled back in reverse order, preserving project integrity.
5. **Manifest Updating:** Legacy source paths referenced in `reason.toml` (e.g. `entry = "src/main.re"`) are updated to `.rsn`.

#### Exit Codes
- `0`: Success (all files migrated, or check mode passed with 0 conflicts, or no legacy files found)
- `1`: Conflicts detected, unsupported source format, or invalid CLI arguments
- `2`: File system or I/O failure (with automatic rollback)

---

### 日本語 (Japanese)

`reason migrate extensions` コマンドは、旧形式の ReasonScript ソースファイルを正規の `.rsn` 形式へ安全かつ決定論的にリネームし、`reason.toml` 内のパス参照を同期します。

```sh
# Dry-run（検査モード）: ファイルを変更せずに対象・衝突を診断・報告
reason migrate extensions --check
reason migrate extensions --check --json

# プロジェクトまたは指定ディレクトリの移行を実行
reason migrate extensions
reason migrate extensions path/to/project
```

#### 対象となる旧拡張子
- `.re` -> `.rsn`
- `.rei` -> `.rsn`
- `.res` -> `.rsn`
- `.resi` -> `.rsn`
- `.reason` -> `.rsn`
- `.rscript` -> `.rsn`

非ソース成果物 (`.ruo`, `.ruot`, `.vwm`, `reason.toml`) や既存の `.rsn` ファイルは移行対象に含まれません。

#### 安全性と原子性 (Atomicity) 保証
1. **既存 `.rsn` ファイルの上書き防止:** 移行先に同名の `.rsn` が既に存在する場合、上書きせず `SRC-0004` (Conflict) として拒否します。
2. **跨ぎ衝突・大文字小文字衝突の検知:** 複数の旧ソースが同一の `.rsn` にマッピングされる場合や、大文字小文字を区別しないファイルシステムでの衝突を `SRC-0004` として拒否します。
3. **シンボリックリンクの安全保護:** シンボリックリンクは `SRC-0005` として拒否し、外部ファイルへの意図しない変更を防ぎます。
4. **自動ロールバックによる原子性:** リネーム処理中に I/O 障害等が発生した場合、変更済みファイルを逆順で元の名前に安全にロールバックします。
5. **マニフェスト参照の同期:** `reason.toml` の `entry = "src/main.re"` などの旧拡張子指定を `.rsn` へ安全に更新します。

#### 終了コード
- `0`: 成功（移行完了、または `--check` で衝突なし、または移行対象なし）
- `1`: 衝突（Conflict）検出、非対応形式、または引数エラー
- `2`: ファイルシステム・I/O 障害（自動ロールバック実行）
# Model G/H Executable RU benchmark

Build the release runtime host, then run the fixed 117-case comparison:

```sh
cargo build --manifest-path ReasonRuntime/Cargo.toml --release -p reasonscript-computation-runtime-cli
python3 scripts/benchmark_executable_ru.py --binary ReasonRuntime/target/release/reason-runtime-host
```

The command uses three warmups and ten measured samples by default. It writes
`comparison.csv`, `summary.json`, and six SVG graphs under
`artifacts/executable_ru_benchmark/`, plus the human-readable report under
`docs/reports/`. `--quick` runs three cases with one sample to validate the
harness without replacing the canonical artifacts.

## RCP Foundation sessions

`reason rcp run SESSION.json --json` runs deterministic native Core delivery
with mandatory message, REQUEST, hop and byte limits. See the [RCP guide](../rcp.md)
for the session format, wire schema and source-level UNKNOWN policy.

## Verified compiled execution and dynamic inputs

Project `reason run` checks the selected sources, dependency closure, manifest,
compiler build, runtime binary, IR format and content against a local trusted
build record. Missing or stale builds are compiled before execution. Modified or
corrupt cached artifacts fail with `RTH-IR-*` diagnostics; use `reason build --force` to
replace them. Pre-revision build directories require one rebuild.

`reason run --frozen` executes the previously built project without comparing it
to current sources. It still verifies the trusted build record, artifact hash,
IR schema and runtime ABI. This is an explicit snapshot mode; it does not mean
that the artifact represents current source. The source tree and
`.reason/` (the selected-build pin and build records) are trusted publisher inputs; `target/` is untrusted
cache storage. A writer able to replace both source/trust records and cache is
outside this local trust boundary. Copy the trust record with an authenticated
publisher channel when distributing a frozen project.

A public typed function is an execution entry when `--inputs` is supplied:

```sh
reason build
reason run --entry Evaluate --inputs request.json --json --trace=off
reason run --frozen --entry Evaluate --inputs another-request.json --json
```

The input file is a JSON object keyed by parameter name. Different values do not
change compilation identity. Missing/extra arguments or fields, wrong types,
out-of-range integers, non-finite numbers and excessive nesting/element counts
fail before the function runs. Private functions cannot be input entries.

## Standalone calculation output

For a standalone numerical calculation, use
`./reason run benchmarks/gpu_cnn.rsn --device gpu --runtime-only --json`
to compile, validate and run the calculation without building IDE views.
Read the result and metrics from `runtime_result`. Compact output omits
the full CLI schema, project state and duplicated numerical artifacts.
Use the default output for consumers of the full CLI schema. Compilation
errors and symbolic programs use the existing diagnostic and analysis path.
File access still requires the usual flags.

### Repeated calculations

Use a private process for a single trusted standalone calculation.

```sh
printf 'run\nrun\nquit\n' | ./reason run benchmarks/gpu_cnn.rsn --device gpu --resident
```

Each `run` reads the source again and prints one JSON line. Check `ok`
before reading `runtime_result`. The worker exits on `quit` or EOF.
To stop the most recent run, send `cancel` on its own line before sending
another command. The run's reply carries `RT-CANCEL-001` if the signal was
observed. The signal has no separate reply. A late or repeated signal has no
effect on a later run. `--max-execution-ms` applies separately to each run.

Python clients can call `Worker.cancel()` from another thread while an exchange
is active. A true return means the signal was sent. Read the exchange result
to confirm interruption.

Direct `reason-runtime-host --serve` clients should use one in-flight execution
at a time and a fresh request ID per execution. To cancel request `job-42`,
write and flush this single [control line](../../schemas/runtime_cancel.schema.json)
on the same pipe before submitting the next execution.

```json
{"schema":"reasonscript-runtime-cancel/1.0","request_id":"job-42"}
```

A mismatched ID or malformed cancellation envelope is ignored. The original
execution still produces exactly one response. See
[execution control](../language-reference.md#cooperative-cancellation-and-execution-deadlines)
for checkpoint and side-effect semantics.

Each run starts a fresh VM. The worker retains the GPU, pipelines and
graph recipes between requests outside profiling. Inspect
`runtime_result.runtime_metrics.gpu.resident_reuse`. Permissions apply to every run.
To continue learning in the same worker, use the [training state functions](../standard-library.md#resuming-a-shuffled-training-loop).

```sh
printf 'run\nrun\nreset\nrun\nquit\n' | ./reason run benchmarks/gpu_continue.rsn --device gpu --resident
```

The first two runs train 17 steps each. `reset` closes the current host,
clears in-memory state and acknowledges with a JSON line. The next run
starts from the initial weights. Changing the source also starts a new
worker. Exit, timeout or worker failure discards all resident state.
Save a file checkpoint to resume across processes.
Restart after changing compiler code or device settings. The host uses
private stdin/stdout pipes and opens no listening port.

For disk reuse across invocations, set `REASONSCRIPT_IR_CACHE_DIR` to an
absolute path in a trusted private location on POSIX. For example,
`export REASONSCRIPT_IR_CACHE_DIR="$HOME/.cache/reasonscript-ir"`.
The CLI creates the directory with mode 0700. It skips shared, unowned
or symlink directories. Both `--runtime-only` and `--resident` cache
optimized IR, which can contain source literals. Source, compiler mode,
frontend or toolchain Python changes invalidate disk entries at startup.
The `ir_cache` field reports `miss`, `disk` or `memory`. Results and file
permissions are evaluated anew. Entries can be removed when idle.
