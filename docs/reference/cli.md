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
./reason run program.rsn --trace=delta --trace-checkpoint-interval 100 --trace-max-bytes 104857600
```

`reason run` records no trace unless you pass `--trace`; bare `--trace` selects
delta. Recording a trace can take far longer than the computation itself on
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
`replace` operations; container creation/removal uses empty containers followed
by child edits. A `state_finalize` event flushes writes after the last loop.
`frame_id` identifies each function frame, and `parent_event_id` connects its
previous recorded event. Hashes describe visible serialized values, including
opaque handle representations, rather than opaque Tensor/builder payloads.

State hashes use `sha256-xor-leaves/1`: hash compact JSON `[path_segments, value]`
for every scalar and container marker, XOR those 32-byte hashes, then SHA-256 the
accumulator. Object markers are `{"object":true}` and Array markers are
`{"array_length":N}`. Root bindings are separate paths; there is no outer root
object marker. This allows a write to update the hash without rescanning a
large unrelated Array. Hashes are deterministic state fingerprints, not
authentication tokens.

The default trace budget is 104,857,600 bytes across retained state, Tensor,
Vision, and reasoning event payloads, measured as compact JSON. If exceeded,
recording stops with warning `TRACE-BUDGET-001` in `trace_diagnostics`; execution
continues. Outer CLI/result envelopes may repeat those payloads and are not
included in the budget. The native request accepts these settings in
`context.trace` (`mode`, `checkpoint_interval`, `max_bytes`); an explicit mode
takes precedence over the legacy `enabled` flag.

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
max_call_depth = 100           # optional positive integer recursion limit
max_loop_iterations = 100000   # optional positive integer; default 10000 block visits per call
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

Input limits apply to typed `--entry`/`--inputs` calls. The byte limit is checked
following transport parsing, before VM input construction. It does not bound
process RSS. The native bridge has an independent 30-second watchdog; set
`REASONSCRIPT_RUNTIME_TIMEOUT` to a positive number of seconds for longer runs.
See [large graph inference](../guides/large-inference.md) for indexed traversal
and independent input, execution, and path budgets.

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
