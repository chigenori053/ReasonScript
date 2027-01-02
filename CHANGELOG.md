# Changelog

## Unreleased

- Define named dense layers with Classifier::Model. Train with SGD, momentum,
  Adam or AdamW, resume optimizer and dropout state, and evaluate the best
  validation checkpoint. Include four UCI digits examples and attribution.
- Add native CPU activation, log-softmax, cross-entropy, clipping and dropout
  calls with reverse-mode gradients.

- Train, checkpoint, resume, evaluate and query ReasonScript classifiers with
  `reason-native run --model-dir` and CSV, JSON or Tensor datasets.
  Include XOR and three-class rings examples in native distributions.
- Compile seeded sampling, batching, conversion and additional Tensor math
  in Rust. Reject malformed Tensor dimensions before checking the body size.

- Run supported ReasonScript CPU models with the single `reason-native`
  executable. Build and verify the platform archive with
  `python3 -m scripts.package_native target/native-release` after Cargo fetch.
- Reject linked Tensor paths and create temporary weight files exclusively.

- Compile the knowledge graph example in Rust with `graph.summarize`,
  `GraphSummary`, `relation.sort_by` and numeric `int` casts.
- Preserve the input order of equal keys when sorting relations in descending
  order in the Rust runtime.

- Compile the Tensor and SGD model examples with the experimental Rust
  compiler. Use `reason-compiler request` to package IR, named inputs and
  explicit file permissions for the standalone runtime.

- Export an independent CPU inference Cargo workspace without Geometry or Vision. Direct computation IR library users can opt in to the `vision` feature. The full CLI still enables it.
- Share platform detection and launcher generation across source installs and updates. Verify the CPU-only host on Linux x86_64, macOS arm64 and Windows x86_64.

- Reuse owned Tensor buffers during dtype conversion and borrow VM roots during Tensor collection, preserving autograd inputs and numeric modes.

- Add an inference-only Rust host build and opt-in MorphoScript binaries for the Geometry and Vision CLI commands.

- Normalize positive and negative floating zero in Geometry MIRP projections for MIRP-T1 interoperability. Regenerate incompatible legacy fragments from source observations.

- Reuse alias paths and encoded hash inputs across four recently edited
  native collections. The optional `--trace-change-format dictionary`
  reuses nonconsecutive path lists within each event. Python readers
  resolve version 3 change groups. Dictionary mode uses version 8 execution
  checkpoints. Existing trace formats and defaults remain available.

- Reuse State Trace alias paths across writes to different rows of a
  native map. Shared and automatic changes can now place the row index
  in the relative edit, reducing trace bytes without changing the schema,
  expanded edit order or state hashes.

- Speed up repeated State Trace writes through map and set aliases by
  reusing sorted paths, JSON Pointers and encoded hash inputs. Trace
  events and checkpoint formats remain unchanged.

- Reduce repeated State Trace hashing across native map and set aliases
  by caching combined leaf contributions within each frame. Existing
  state hashes, trace formats and execution checkpoints remain compatible.

- Speed up State Trace updates for aliased native maps and sets by
  sharing leaf serialization and reusing path hash prefixes within
  each edit. State hashes and saved trace formats are unchanged.

- Add `--trace-change-format auto` to choose compact absolute or shared
  edits per event. Python readers resolve both encodings. Version 7
  execution checkpoints reuse repeated path lists across saved events.

- Add `--trace-change-format shared` for delta and sampled traces. Store
  repeated edits once per write across aliases. Version 6 execution saves
  preserve pending groups. Python readers can use `expand_state_changes`
  or `iter_resolved_state_events` to recover absolute edits.

- Add `--trace-checkpoint-format row-delta` to persist partial map and
  set edits across state checkpoints. Version 5 execution saves retain
  pending row edits. The Python stream reader resolves row patches.

- Add `--trace-checkpoint-format incremental` for delta and sampled
  traces. Reuse unchanged collection bodies across checkpoints and
  resume with version 4 execution saves. Python readers can resolve
  the stream using `iter_resolved_state_events`.

- Add `--trace-checkpoint-format shared` for delta and sampled traces.
  Checkpoint events store one body per native collection, and version 3
  execution checkpoints reuse saved VM locals across trace bindings.
  Dense events and version 2 saves remain the defaults.

- Share live native map and set JSON across aliases in each delta or
  sampled trace frame. Managed memory counts shared bodies once and
  accounts for each reference.

- Keep native collection rows and aliases in stable slots between
  compactions in delta and sampled traces. Events, hashes and saved
  checkpoints retain dense indices. Managed memory now includes sparse
  trace indexes and vacant slots, which may change the budget required.

- Add opt-in `--trace-state-hash keyed` for delta and sampled state traces.
  Native collection removals update predecessor links and the removed
  payload without rehashing shifted rows. Positional hashes remain the
  default. Trace readers can select the verifier by the hash prefix.

- Record native map and set structural edits by row in delta and sampled
  state traces. Removing a row now emits ordered removals instead of
  replacements for shifted rows. Replay and positional hashes are preserved.
  Event sizes and trace budget cutoffs can change.

- Build native maps and sets directly from literal operands and typed inputs.
  Dense loop snapshots share rows until a structural edit. Removal now
  compacts storage periodically. Instruction and managed memory charges
  reflect the new storage model. Resume preserves vacancies and shared rows.

- Add `map.insert`, `set.add`, and `remove` and `contains` for both types.
  Mutations return whether the collection changed. Map and set loops
  retain the entries present at loop start in insertion order.

- Use insertion-ordered, hash-indexed maps and sets in the Rust VM for
  newly compiled programs. Preserve JSON layouts and legacy IR execution.
  Native operations consume instruction and managed memory budgets.
  Typed inputs now reject duplicate entries in nested collections.

- Execute tuple, set and map literals through the standard Rust VM path.
  Both compilers support constant tuple indexing with `pair[1]` and `pair.1`,
  typed iteration, map updates, unordered equality and typed collection inputs.
  Function signatures now accept nested tuple and map types.

- Share runtime limit names, defaults and bounds across the request schema,
  Rust host and toolchain. Unknown settings now fail validation. Single-file
  and resident VM runs inherit the nearest manifest's limits. Use
  `--limit NAME=N` and `--show-limits` to tighten and inspect them.
- Exclude GPU initialization time from byte-capped responses. New checkpoints
  check device policy, precision and optimization settings before resume.

- Limit live GPU tensor storage and compute dispatches with
  `max_gpu_resident_bytes` and `max_gpu_dispatches`. Both settings are
  optional. Checkpoint resume retains dispatch consumption and peak bytes.

- Evaluate Rust VM expression trees and relation predicates on an explicit
  stack. Optional `max_expression_depth` and `max_expression_steps` limits
  track peak depth and cumulative node evaluations across checkpoint resume.

- Track live VM storage incrementally under `max_managed_bytes`. Shared
  values retain a single payload charge across frames and checkpoint
  restores. Set `REASONSCRIPT_VERIFY_MANAGED_BYTES=1` to compare each
  metered check with the full scan during development.

- Pause native VM calculations at any call depth with
  `--checkpoint-output PATH --pause-after-steps N`. Resume a trusted
  checkpoint with `--resume PATH`. The new `execute_checkpoint` operation
  also supports a one-way pause signal on the native host pipe.
  Version 2 preserves suspended expressions and recursive callers. Use
  `--incremental` to share history and state blocks with a verified parent.
  Compatible version 1 checkpoints remain readable.

- Add opt-in disk-backed causal graphs for version 2 external traces.
  Use `--trace-graph disk` with `--trace-scope all`. Dependency indexes
  update as observations arrive. Set `--trace-max-graph-bytes` to cap
  the request-local SQLite database. Memory mode remains the default.

- Add opt-in version 2 JSON Lines traces for Reason Units, Evidence,
  observations, state transitions, causal relations and counterfactuals.
  Use `--trace-scope all` with `--trace-output`. Bound the complete file
  with `--trace-max-file-bytes`. Python can verify or restore both versions.

- Stream VM events to a new JSON Lines file with `--trace-output PATH`
  and `--allow-write`, or native `context.trace.output`. Verify completed
  files with the Python `iter_trace_file` reader. Inline output stays the default.

- Retain sampled events once and share Evidence values within a native request.
  Stream the existing trace format by default. Select `context.trace.format`
  as `compact` for indexed output and use `inflate_trace_metadata` in Python
  to restore the legacy view. Managed memory now accounts for shared storage.

- Add cooperative VM cancellation via Rust tokens and resident control lines,
  including `cancel` in `reason run --resident`. Set `max_execution_ms` or
  `--max-execution-ms` for an optional per-invocation monotonic deadline.
  Cancellation and deadline expiry report separate runtime diagnostics.

- Execute function calls on an explicit VM stack. Add optional
  `max_managed_bytes` for live VM storage, with peak byte and frame metrics.
  Keep the public depth ceiling and the existing IR and runtime ABI.

- Add optional request-wide VM instruction and success response byte limits
  to native requests and project manifests. Reject invalid limits, including
  call depths outside 1–128, before execution. Preserve existing IR and
  runtime ABI versions and recognize console output in the result schema.

## [0.5.6.11] - 2026-12-28

The standard macOS arm64 package keeps the existing frontend and CPU runtime.
The GPU features below require a GPU-enabled build. The experimental G1
compiler is available from source for testing typed functions, collections,
pattern matching, module imports and cross-file dependencies.

- Align native RU/RUS/RUO record identity and placement direction validation
  with the structural wire schemas. Document disconnected RUS and add
  `SamePosition` for exact coordinate equality even when a squared distance
  underflows.
- Recover finite `complex.div` quotients when intermediate binary64 arithmetic
  overflows, while retaining the zero-division and result-overflow diagnostics.
- Keep distribution builds separate from development GPU binaries and
  use a checkout-specific runtime host for CI.
- Share diagnostic definitions and IR compilation across entry points
  while preserving imports from `toolchain.diagnostics`.

- Vectorize convolution weight gradients for packed FP16 inputs and
  prefetch packed training shards asynchronously.
- Add seeded crop, flip and normalization, explicit BatchNorm moving
  statistics, frozen inference and Conv2D folding. Support milestone
  learning rates, invariant rates in compiled AdamW loops and conditional
  checkpoint saves based on validation scores.

- Keep separately constructed arrays and structs independent when optimizing
  expressions. Explicit assignments still share the original value.

- Fix incorrect reuse of an overwritten local during common subexpression
  elimination, including initial values for accumulators and loop counters.

- Stream FP32 training shards with bounded GPU prefetch and compile loops
  whose upper bound is an invariant local. Keep AdamW weights and moments
  resident while moving across shards.
- Add differentiable training BatchNorm and seeded inverted Dropout to
  the optimizer namespace. Fuse permutation windows with paired gathers
  and interleave FP16 convolution input gradients across channels.

- Share verified dataset storage with cached GPU training graphs across
  requests. Combine paired gathers, vectorize small FP16 convolutions and
  read packed activations directly during backpropagation.
- Add a full-resolution MNIST and CIFAR-10 classification benchmark.

- Compile CNN classification loops with cross-entropy gradients. Reuse
  resident datasets and AdamW state across compatible epochs, refresh
  step corrections in place and precompute command binding choices.
- Add a five-layer MNIST benchmark with held-out FP64 reference scoring.

- Compile CNN training across changing row windows and epoch boundaries.
  Reuse GPU bind groups on resident workers, batch AdamW checkpoint reads
  and specialize the unit-stride 3×3 convolution input gradient.
- Share one configurable memory budget between the GPU graph cache and
  buffer pool. Report binding reuse, command encoding time and evictions.

- Support repository indexing with `reason.index.toml`. Check nested packages
  and standalone examples independently and retain data files in the inventory.

- Resolve qualified package imports in workspace indexes and keep graph
  query and transaction checks consistent with execution. Standard
  diagnostics preserve RGO codes.
- Report the scope of the native host's unsafe-code check and GPU exceptions.

- Compile step-dependent sampling, row windows and augmentation inside
  GPU CNN training loops. Reuse schedules and step uniforms across
  resident requests and expose preparation CPU time.
- Recycle private activations before AdamW updates and align fused
  second-moment rounding with the separate Metal kernels.

- Compile eligible fixed-input CNN training loops into one GPU submission.
  Enable fused convolution weight gradients and AdamW with
  `REASONSCRIPT_GPU_FUSE_DW=1`.
- Add seeded `optimizer.training_shuffle`, `optimizer.training_uniform`
  and `optimizer.training_augment` on CPU and GPU.
- Separate VM thread CPU time, GPU kernel samples and GPU waits in Unix
  GPU profiles.

- Submit multiple CNN training steps per GPU command buffer, reclaim
  expired recovery storage and specialize packed 3×3 weight gradients.
- Save AdamW, loader and explicit random stream state together with
  `optimizer.training_checkpoint` and `optimizer.training_restore`.
- Keep GPU models across successful worker requests with
  `optimizer.training_keep` and `optimizer.training_resume`. Send `reset`
  to clear a resident worker.

- Batch multilayer CNN forward, reverse and optimizer work together.
  Retry mixed-precision convolution training after gradient overflow.
- Save and resume AdamW weights, moments, step and dynamic loss scale with
  `optimizer.adamw_checkpoint` and `optimizer.adamw_restore`.
- Reuse the GPU across `reason run --resident` requests and cache compiled
  standalone calculations with `REASONSCRIPT_IR_CACHE_DIR`.

- Add `optimizer.train_conv_adamw` for full-batch Conv2D, ReLU and MSE
  training with AdamW and a single GPU submission.
- Specialize 3×3 Metal forward convolution, consume FP16 activations in
  SIMD weight gradients and support persistent convolution tile choices.
- Defer GPU pipeline creation and add `reason run --runtime-only` for
  compact standalone calculation output.

- Add `optimizer.train_mse_sgd` for full-batch linear regression and
  adapt micro-batch sizes to measured GPU memory use between calls.
- Use implicit GEMM and SIMD-group convolution gradients on eligible
  Metal devices, share graph scratch buffers and offer opt-in tile timing.

- Add `optimizer.microbatch_size(samples, targets, parameter)` to choose
  a row count from the workspace budget and tensor shapes.
- Select Metal SIMD-group kernels for eligible Conv2D and matrix products.
  Cache immutable FP16 operands, support optional packed ReLU and pooling
  outputs and release temporary gradient storage before retry decisions.

- Add `optimizer.accumulate(total, grad, weight)` for weighted micro-batch
  gradients and include it in the runtime manifest.
- Support opt-in FP16 storage for f32 tensor files and resident datasets.
  Add Apple Metal SIMD-group matrix products, GPU loss-scale decisions,
  mixed-precision step replay and graph-wide temporary storage reuse.

- Accelerate aligned FP32 and native FP16 matrix products with register
  tiles. Reuse reverse temporaries, read transposed operands directly and
  merge graph replay passes. Pipeline GPU training steps by default with
  `REASONSCRIPT_GPU_PIPELINE=0` available for step-by-step synchronization.

- Upgrade the optional GPU backend to wgpu 27. Add native FP16 products
  and dynamic loss scaling, cached execution graphs, resident mini-batches
  through narrow and gather, and asynchronous forward submission.

- Run Momentum, Adam, AdamW and their state updates on GPU. Batch
  backpropagation with updates, fuse common MSE and cross-entropy
  expressions and add opt-in packed FP16 inputs and GPU kernel timings.

- Tile common 3×3 GPU convolutions and run supported f32 reverse passes
  and SGD updates on device. Reuse resident Tensor storage across training
  steps and report tiled convolution, backward pass and update counts.
- Release unreachable autograd branches in the native VM on CPU and GPU
  so obsolete training steps no longer exhaust the live Tensor limit.

- Accelerate f32 Conv2D, MaxPool2D, AvgPool2D and Transpose on GPU.
  Fuse Conv2D with optional channel bias and ReLU, reuse released Tensor
  buffers and expose fusion and buffer pool metrics.

- Accelerate f32 ReLU, Linear and Softmax on GPU and fuse matrix product,
  bias addition and ReLU. Expose the fusion count in GPU metrics.
- Support ReLU gradients in the native backward pass and sum Linear bias
  gradients over the broadcast dimensions.

- Batch GPU Tensor commands, fuse dependent elementwise pairs and accelerate
  f32 sum and mean reductions. GPU reductions can differ from CPU rounding.

- Keep intermediate f32 Tensor results on the GPU and add automatic CPU/GPU
  selection with `reason run --device auto` and transfer metrics.

- Add opt-in GPU acceleration for native-fast f32 Tensor addition, multiplication
  and matrix products, with adapter metrics and a CPU comparison benchmark.

## [0.5.6.10] - 2026-10-31

- Consolidate native argument evaluation while preserving order, Tensor roots,
  diagnostics and traces; share Tensor contract construction and CLI argument readers.
- Load public Python Tensor reference exports on demand, retaining type identity,
  equality, pickle and reload compatibility. Share reference reasoning payloads and
  console handling while retaining adapter-specific conversion and validation.
- Consolidate repeated regression-test setup and remove the confirmed duplicate
  CLI case; retain behavior and compatibility coverage.

- Add native `graph.summarize` and typed `GraphSummary` results for exact bounded-walk
  status, unknown-dependency union, and a shortest verified witness using linear
  graph traversal instead of path enumeration. Add the `UnifiedB::Summarize` entry,
  deterministic work limits that discard partial conclusions, and 200k/250k-unit
  sparse/branching stress measurements with wall-time/RSS watchdogs. Exhaustive
  `Derive` path semantics and runtime admission defaults remain unchanged.

- Prefer the optimized local release host over a debug build, retaining explicit
  host overrides and debug-only fallback.
- Add an indexed MRA graph-inference example with stable proof ordering and
  evidence/revision revalidation; replace repeated full scans with sorted
  lookups and expose bounded input-node/byte limits through `reason.toml`.
- Accept same-type string ordering in source validation, matching the existing
  native/reference runtime and relation sort order (Unicode code points).

- Add optional bounded `max_input_elements` and `max_input_bytes` typed-entry
  admission limits, with preflight checks before allocating VM input values.
  Existing request versions, entry APIs, default element/depth limits and input
  type/shape validation remain unchanged.

## [0.5.6.9] - 2026-10-24

- Fix GitHub Lint E731 in the RCP structural-record consumer test.
- Build and validate the official macOS arm64 install/update ZIP from the tagged source before publishing a GitHub Release.
- Keep MIRP fragment hashes canonical when workspace builds enable JSON insertion ordering; preserve the sorted-key hash used by standalone Geometry builds.
- Store native VM variables in per-function frame slots resolved once from the IR, instead of hashing names on every read and assignment, and root only Tensor-reaching values during evaluation. Loop- and call-heavy programs run about 1.7–2.1x faster; results, diagnostics and traces are unchanged.
- Make native traces opt-in for `reason run`: without `--trace` no trace is recorded, and bare `--trace` selects delta. Recording dominated run time on loop-heavy programs (about 579 ms versus 10 ms for 9,000 iterations). Scripts that read `trace` from `reason run --json` must now pass `--trace`. The runtime request protocol default is unchanged.
- Write runtime-host result envelopes without deep-copying trace arrays or formatting through `Display`, measure trace budgets without buffering events, and stream state-hash leaves into SHA-256. Delta traces run about 1.9x faster with byte-identical output.
- Speed up the native VM by resolving each function's block layout once per run instead of hashing block ids on every call, block visit and jump, and by resolving call targets without formatting their ids (about 1.3–1.6x on loop- and call-heavy programs). Reorder `tensor.matmul` loops for row-contiguous access (about 2.4x on 400x400) while keeping results bit-identical. Results, diagnostics and traces are unchanged.
- Exclude local `.reason` build trust records from source installations as well as update packages.

## [0.5.6.8] - 2026-10-19

- Add `complex.*` scalar/vector/Hermitian/matrix/discrete-state operations as a specialized module sharing the native VM, Value containers, input ABI and bounded deterministic trace. Reject invalid dimensions, non-finite values, division by zero and overflow.

- Verify project build identity, dependency/source freshness and IR bytes against an independent local trusted build record. Reject cache corruption and unknown native IR schemas or explicit incompatible runtime ABIs; retain raw IR 0.1/0.2 compatibility. Add explicit `reason run --frozen` snapshot execution. Old project targets require rebuilding.
- Add typed `reasonscript-input/1.0` public function entries through the existing native VM and `reason run --entry ... --inputs ...`; fresh JSON primitives/arrays/structs separate request data from compiled code.

## [0.5.6.7] - 2026-10-10

- Package the structural RU/RUS/RUO model, RCP Foundation P1, UNKNOWN structures and receiver profile compatibility for macOS arm64. Retain RCP 0.2; UNKNOWN structural receivers must declare `reasonscript-unknown-structure/0.1`.

### RCP 0.2 structure profile compatibility

- Add explicit receiver structure-profile declarations and sender preflight. Reject UNKNOWN structural payloads before delivery to receivers without `reasonscript-unknown-structure/0.1`; omitted declarations retain base RCP 0.2 delivery. Keep message envelopes and protocol version unchanged.
- Specify URU dependencies as the sole scheduling authority, with optional supplementary DEPENDS_ON relations. Verify transport without those relations and distinguish URUO structural acceptance from geometric truth.

### Unknown Reasoning Structural Model Foundation v0.1

- Reuse UnknownUnit/UnknownRegistry as URU identity and append-only lifecycle storage. Add same-ID information records for known/missing data and Evidence/Knowledge/causal references, with no second state journal or registry.
- Add URUS with five typed relation kinds, dependency closure/cycle validation, deterministic reevaluation order, unresolved enumeration and transitive/resolved impact. Keep UnknownUnit.dependencies authoritative and domain reevaluation decisions in ReasonScript.
- Add minimal URUO with explicit known versus null unknown 3D coordinates, coordinate bounds, original RUO links and basic spatial constraint references. Do not infer coordinates or integrate GeometryRuntime.
- Extend RCP 0.2 reference/body schemas additively, preserving earlier valid messages and the existing RU/RUS/RUO definitions. Add shared source constructors, native routing tests and UNKNOWN Registry identity-collision checks.

### RCP Foundation P1

- Extend RCP 0.2 UNKNOWN journals with retry, candidate rejection, `RESOLVED -> REOPENED -> OPEN` reevaluation and terminal unresolved `BLOCKED`. Preserve IDs, origins and all historical candidates/evidence; reject invalid or mutated commits atomically and require resolved dependents to reopen before their dependency.
- Extract reusable ReasonScript reference, UNKNOWN, transition, validation-decision and heterogeneous message builders into `standard_library/rcp/`. Convert the example to a multi-source package using the common modules. Domain decisions remain in ReasonScript/Domain DSNs; Rust validates protocol structure, references, immutable history and delivery limits.
- Fix validation of imported public struct types in function signatures and literals without adding syntax or exposing private types. Index shared-source symlinks by their package-local paths so workspace inspection works on the reusable example. Structural Model v0.1, MIRP, NativeObject and `.ruo` storage remain unchanged.

### RU/RUS/RUO Structural Model v0.1

- Define RU as an atomic Reason Unit, RUS as a non-spatial Reason Unit Structure, and RUO as an explicitly placed 3D Reason Unit Object in physical or abstract space. Add typed membership, relation-domain and placement validation plus source-level constructors/evaluation.
- Require structural RCP wire schema/protocol 0.2; remove protocol 0.1 and old runtime state/container encodings. Replace `ru_rus`/`ru_rus_ruo` modes with `rus`/`rus_with_state`, canonical RU/RUS records, and separate `ExecutionState`, `ExecutionBinding`, `ExecutionRelation` records. Replace misleading RUS/RUO state metrics and hashes with structural/execution names. Native `.ruo` APIs and frozen compatibility baselines remain unchanged. The 94-case reasoning-state regression preserves historical semantic hashes and checks full new-response determinism instead of requiring the removed response format.

### RCP Foundation v0.1

- Add lossless RU/RUS/RUO message codecs, strict reference/version validation, UNKNOWN journals and candidate validation, and bounded deterministic Core delivery across Domain DSNs.
- Add source-level ReasonScript message/UNKNOWN construction and evaluation examples, native Runtime adapters, wire schema, and RCP-T01–T09 coverage. Existing syntax, MIRP behavior, and compatibility baselines are unchanged.

## [0.5.6.5] - 2026-09-29

- Packaged the combined numeric/data foundation, native SVG plots, and Vision,
  Geometry, and DynamicCluster runtimes for macOS arm64. The Geometry runtime is
  now an explicit required distribution component. Installed visualization,
  Geometry, and Cluster commands use their packaged native binaries from any
  working directory.

- Clarified the canonical RuntimeTask 1.0 schema: `resource_hint` is required in newly authored generic tasks. Legacy JSON without this field remains accepted by the compatibility CLI.

- Added a versioned spatial Vision observation and native Geometry runtime with
  explicit image coordinates, deterministic relations, geometry operations,
  provenance, UNKNOWN/CONFLICT preservation, and MIRP graph projection.
- Added bounded Vision/Geometry task dispatch through the native cluster runtime.
  Existing Vision 0.1 observations and MIRP 0.1 graph interfaces are retained.

- Started the native visualization toolkit with `reason visualization plot`:
  deterministic SVG output for line, scatter, bar, drawing shapes, and labeled
  heatmaps, using a versioned JSON plot input.

- Preserved unsigned JSON integers after member access, corrected
  `math.approx_equal` at large integer boundaries, and restored all-point
  native validation of generated sine datasets.

- Preserved unsigned JSON integers above `i64::MAX` in `serialize.json` instead
  of rounding them through `float`; final foundation validation now checks
  signed and unsigned boundaries and three-run dataset determinism across sizes.

- Added the general-purpose numeric and data foundation. Mixed `int`/`float`
  arithmetic now promotes to `float` in the native runtime (previously
  `2 + 0.5 * 4` passed `reason check` and failed with `IR-EXEC-008`), and mixed
  comparisons (`1 < 1.5`, `3 == 3.0`) compare exact values instead of failing
  `TYPE-V005`. Integer and float overflow report `RT-NUM-OVERFLOW` instead of
  wrapping, returning infinity, or failing IR decoding with `IR-DECODE-001`;
  `int()` of an out-of-range float reports `RT-NUM-CONVERSION`, and `int()` of
  an `int` no longer round-trips through `float`. Float values are always finite,
  underflow and `-0.0` are defined, and float `%` now returns a zero with the
  divisor's sign. New namespaces: `math.*` scalar functions with `MATH-004`
  domain errors, bounded index-based `sequence.range` (`SEQ-004`/`SEQ-005`),
  canonical `serialize.json`, and permission-checked, atomic
  `artifact.write_text` returning `ArtifactResult`. The optimizer no longer
  hoists `+`, `-`, `*`, or negation out of loops, since they can now trap.
  Golden cases `GT-003` (`valid/numeric_data_foundation`) and `GT-004`
  (`invalid/sequence_zero_step`) were added for the new behavior.

## [0.5.6.2] - 2026-09-22

- Accept compact one-line function declarations, `array.prepend`, and explicit
  backslash line continuations in ReasonScript source.
- Evaluate `array.prepend` arguments in source order in both Python and native
  IR execution.

## [0.5.6.1] - 2026-09-21

- Made the CI Test plan independent of the checkout path and of local install state
  (`docs/specifications/ReasonScript_CI_Test_Consistency_v0_1.md`): repository-root checks use content markers,
  the VS Code extension tests skip locally without `node_modules` but fail under `CI=true`, and
  `scripts/test_platform.py` gained a dependency preflight, a skip-classifying test summary, and a CI guard for
  required groups. `scripts/test_platform.py test` stays the single entrypoint for Local, GitHub Actions, and `./reason ci`.
  The canonical full plan now requires `rustc` and `cargo`, builds the runtime host first, and verifies that both
  Tauri and ReasonRuntime Rust test groups actually executed.
- Merged Lightweight RUS R4 to `main`: `RuntimeReasoningState`, typed `StateTransition`,
  and State Causality are now the canonical reasoning-state runtime (experimental but integrated;
  `reasoning_state` and `state_causality` stay off by default). Formal benchmark on arm64 macOS:
  aggregate +3.1% / +6.6% (Lightweight RUS / State Causality) against executable RU `full`, with
  identical responses and hashes to the v0.1 baseline (`111f199a`) for all 94 checked cases; the
  post-merge verification measured +1.4% / +5.1%.
  Baseline `111f199a`, optimized `6627ad64`, benchmark artifacts `70c28958`. See
  `docs/reports/ReasonScript_Lightweight_RUS_R4_Merge_Report.md`.
- Reduced the Lightweight RUS hot-path cost without changing semantics, state,
  causal graph, artifacts, or hashes: typed state and transitions (fixed field
  array, change bitmask, RU/Evidence by index), lazy JSON artifacts and causal
  provenance built in the response phase, typed causal relations, and
  `serde_json`-free streaming state/transition hashes. Overhead against
  executable RU `full` fell from +18%/+44% to +3%/+7% (Lightweight RUS /
  State Causality) with zero hot-path allocations per transition. Adds the
  response-phase metrics `state_transition_materialization_ns`,
  `provenance_materialization_ns`, `transition_hash_ns`, `state_hash_ns`, an
  in-process profile harness, `scripts/profile_reasoning_state.py`, an extended
  `scripts/benchmark_reasoning_state.py` (baseline/optimized comparison,
  equivalence, determinism, graphs), and a permanent R0-digest regression test.
- Added Lightweight RUS v0.1: a runtime-owned `RuntimeReasoningState`
  (`remaining`, `search_bound`, `current_candidate`, `active_constraint_count`,
  `goal_status`) with deterministic revisions, atomic multi-field updates,
  no-op detection, automatic diffs, automatic `StateTransition` generation with
  RU/Evidence provenance, a canonical `reasoning_state_hash`, `RUS-001`..`RUS-005`
  diagnostics, and `context.reasoning_state` (auto-enabled by state causality).
  State causality now only projects transitions; the manual before/after
  `record_state_transition` hooks were removed, `relation.filter` completes a
  real goal-evaluation RU, and real factorization drives `remaining` /
  `search_bound` from runtime state. Adds the `reasoning_state` schema,
  a golden factorization dataset, and an overhead benchmark.
- Added native state causality for runtime-observed factorization state diffs,
  including monotonic transitions, RU/Evidence provenance,
  `CAUSES_STATE_CHANGE`/`ENABLES`/`TERMINATES` relations, deterministic hashes,
  coverage metrics, schemas, and causal-trace integration.
- Added the Native RU-Causal Bridge, including runtime `REQUIRES` relations,
  typed native observation projection, external/native/merge selection,
  deterministic observation hashes, bridge diagnostics and metrics, and
  automatic Evidence-level causal evaluation of executed Reason Units.
- Added deterministic causal relation evaluation for Evidence dependencies,
  suppression-based counterfactual necessity, `CAUSES`/`PREVENTS`
  classification, bounded chain traversal, causal hashes, metrics, schemas,
  and native runtime traces.
- Added inline canonical fragments for executable RU Count mode, traversing
  subject/input values once, reusing their v1 bytes, and eliminating generic
  JSON serialization from the hot path (with deterministic float formatting).
- Streamed Count-mode semantic signatures, canonical JSON values, RU IDs, and
  lifecycle/sequence records directly into the compatible SHA-256 v1 hash,
  removing hot-path signature and ID string materialization.
- Changed executable RU `count` mode to a counter-and-rolling-hash fast path
  that retains no RU, Evidence, Relation, sequence, or lifecycle payloads while
  preserving Full-mode counts, lifecycle validation, and SHA-256 hashes.
- Added the reproducible 117-case Model G/H Executable RU benchmark, including
  host-side execution timing, deterministic managed-allocation metrics,
  semantic/lifecycle gates, CSV/JSON evidence, and six SVG analyses.
- Promoted explicit Reason Units from observation-only projections to executable
  entities managed by `ReasonStructure`, with validated lifecycle transitions,
  native and legacy-event sources, Evidence production, deterministic hashes,
  and independent `off`, `count`, and `full` collection modes.
- Added opt-in native runtime `reason_units` modes (`off`, `ru`, `ru_rus`, and
  `ru_rus_ruo`) that project semantic reasoning events into deterministic
  Reason Units, immutable state revisions, Reason Unit Objects, Evidence, and
  ReasonRelations. The default remains `off`.
- Added canonical structure hashes and per-layer allocation/count metrics while
  preserving calculation results and existing reasoning traces.
- Updated the VS Code extension packaging toolchain and vulnerable transitive
  dependencies; `npm audit` now reports zero known vulnerabilities.

## [0.5.5.15] - 2026-09-17

- Added Rust-native `relation.filter(rows, predicate)`, transient array builders,
  and semantic reasoning events, including automatic candidate-pruning events.
- Changed native execution traces to incremental delta events by default, with
  configurable checkpoints, sampling, and a byte budget. `--trace=full` retains
  the previous loop-snapshot format; fixed comparison Relation APIs retain their
  existing behavior. The Python interpreters remain reference implementations
  and do not execute these new APIs.
- Extended the native runtime request and regenerated the runtime capability
  manifest for the intentional addition of Rust-only collection/event APIs.
- Packaged the Rust relation/state improvements with the v0.5.5.13 fixes for
  the macOS arm64 distribution; retained language core `0.7`, Install Foundation
  `1.1`, and runtime compatibility `>=0.5.0,<0.6.0`.

## [0.5.5.13] - 2026-09-13

- Fixed multi-line statement collection treating `(`, `[`, `{` inside string literals as delimiters.
- String literals now decode `\n`, `\t`, `\r`, and `\0`; unknown escapes keep their backslash.
- Removed per-iteration environment snapshots when loop trace is disabled, and skipped tensor collection when no tensors are live; array/struct reads no longer scale with state size.
- Added `[runtime] max_loop_iterations` to `reason.toml`.
- Native runtime host timeouts now report `RTH-TIMEOUT-001`; `REASONSCRIPT_RUNTIME_TIMEOUT` overrides the 30-second default.

## [0.5.5.12] - 2026-09-07

- Repackaged the validated v0.5.5 line as the canonical macOS arm64 release.
- Preserved language core `0.7`, Install Foundation `1.1`, and runtime compatibility `>=0.5.0,<0.6.0`.
- Limited the binary support declaration to the shipped macOS arm64 target and included the Apache-2.0 license in the package.
- Added a tag-driven GitHub Release path and complete Python package dependency metadata.
- Added the security policy, code of conduct, contribution templates, explicit
  platform support matrix, and a clear separation between current references
  and historical engineering records for OSS contributors.

## [0.5.5.11] - 2026-09-06

- Packaged the completed RS-DXLI-001 developer experience and language identity work for local installation.
- Preserved the language core `0.7` and runtime compatibility range `>=0.5.0,<0.6.0`.
- Included the shared diagnostic/compiler frontend, unified CLI and standard output APIs, LSP and VS Code integration, migration command, canonical samples, and OSS release acceptance coverage.

## [0.5.5.10] - 2026-09-05

- [RS-DXLI-13] Established OSS handwritten developer experience integrated acceptance and compatibility verification (#51):
  - Formulated comprehensive 10-point release gate acceptance matrix (`docs/reference/release_acceptance.md`) in bilingual English and Japanese covering zero-config workflows, scope isolation, diagnostics, CLI/LSP parity, LSP navigation/editing, standard output API, multi-entry resolution, artifact non-regression, and execution determinism.
  - Implemented end-to-end integration acceptance test suite (`tests/integration/test_oss_handwritten_acceptance.py`) automating validation of all 10 release gate criteria (ACC-01 through ACC-10).
  - Confirmed Early Alpha OSS distribution readiness with zero regressions across canonical CI and workspace contracts.

- [RS-DXLI-12] Implemented LSP Phase 2 code exploration, completion, and editing features (#52):
  - Added Workspace Symbols (`workspace/symbol`) with case-insensitive query filtering and LSP `SymbolKind` integer mapping across all open documents and built-in APIs.
  - Implemented Find References (`textDocument/references`) accurately resolving references across open documents and workspace while filtering out line and block comments.
  - Implemented Signature Help (`textDocument/signatureHelp`) displaying parameter lists, active parameter tracking, and documentation for user-defined functions and built-in runtime/vision APIs.
  - Implemented Semantic Tokens (`textDocument/semanticTokens/full`) producing standard 5-element relative delta encodings for keywords, types, functions, variables, strings, numbers, and comments.
  - Implemented Rename Symbol (`textDocument/prepareRename` & `textDocument/rename`) with token range validation, collision detection, reserved keyword protection, and multi-file `WorkspaceEdit` generation.
  - Implemented Document Formatting (`textDocument/formatting`) providing 4-space indentation, operator/brace spacing normalization, and idempotent edits with resilient fallback on malformed syntax.
  - Handled Cancellation (`$/cancelRequest`) gracefully without server termination or errors.
  - Added comprehensive test suite (`tests/lsp/test_lsp_phase2_features.py`) and updated CLI documentation (`docs/reference/cli.md`).

- [RS-DXLI-10] Implemented LSP Document Symbols, rich Hover, and Go to Definition navigation (#53):
  - Added hierarchical `textDocument/documentSymbol` provider returning nested symbol trees for models, modules, functions, calculations, structs, enums, consts, states, transitions, relations, and goals.
  - Implemented resilient fallback parsing to stably preserve symbol hierarchy even during mid-edit syntax errors or incomplete blocks.
  - Enhanced `textDocument/hover` with markdown-formatted signatures, visibility, type annotations, preceding doc-comments (`///`), and local variable/parameter inspection.
  - Upgraded `textDocument/definition` with multi-tier resolution: local bindings (parameters, let/const), same-model declarations, qualified member access (`Model.Member`), and cross-file public symbols.
  - Added comprehensive LSP navigation test suite (`tests/lsp/test_lsp_phase1_navigation.py`).

- [RS-DXLI-11] Safe migration command for legacy source extensions (#50):
  - Implemented `reason migrate extensions` CLI command to safely rename legacy source extensions (`.re`, `.rei`, `.res`, `.resi`, `.reason`, `.rscript`) to `.rsn`.
  - Added `--check` (and `--dry-run`) inspection mode to report planned migrations, collisions, and diagnostics without modifying files.
  - Enforced strict conflict protection: never overwrites existing `.rsn` files, and rejects many-to-one or case-insensitive target collisions with diagnostic `SRC-0004`.
  - Safely rejected symlinks with diagnostic `SRC-0005` to prevent unintended modification of external resources.
  - Implemented atomic execution with automatic reverse rollback upon unexpected file system or I/O failure.
  - Automatically updated legacy source references (e.g. `entry = "src/main.re"`) in `reason.toml`.
  - Provided structured JSON output (`--json`) and standardized exit codes (0 for success, 1 for conflicts/unsupported, 2 for I/O errors).

- [RS-DXLI-08] Unified reason run and CLI operations into cohesive developer experience (#49):
  - Updated canonical project template (`reason init`) with executable `model Main` and `calculation Main`, ensuring instant out-of-the-box runnability.
  - Implemented automatic on-demand build during `reason run` when compilation artifacts are missing.
  - Added deterministic entry resolution: automatically selects single calculation or prioritizes `Main`/`main`, and avoids implicit guesswork when ambiguous by printing candidate lists.
  - Supported positional calculation entry argument (`reason run <entry>`) alongside `--entry`, reporting available calculations on `UnknownEntry`.
  - Audited CLI command help with detailed subcommand usage and consistent exit codes (0 for success, 1 for user/entry error, 2 for build/runtime failure).

- [RS-DXLI-06] Integrated VS Code extension as dedicated .rsn LSP client (#48):
  - Fixed document selector to language `reasonscript`, scheme `file`, and pattern `**/*.rsn`, strictly eliminating overlap with `.re`/`.rei`/`.res`/`.resi`.
  - Automatically launches `reason lsp --stdio` on opening `.rsn` documents without requiring manual configuration.
  - Implemented `reasonscript.restartServer` command ("ReasonScript: Restart Language Server") for manual LSP lifecycle control.
  - Enhanced executable discovery across VS Code settings, workspace root, standalone document parents, and PATH, displaying actionable notifications with "Open Settings" on failure.
  - Added robust server crash handling (`CloseHandlerResult`) alerting users with "Restart Server" and "Open Settings" actions upon unexpected disconnection.
  - Updated extension packaging, README, and automated regression contract tests.

- [RS-DXLI-07] Defined and implemented ReasonScript standard output API (#47):
  - Defined canonical `Console.log`, `Console.info`, `Console.warn`, `Console.error` and convenience `print` standard output APIs.
  - Implemented deterministic output stream routing: `stdout` for `print`/`Console.log`/`Console.info`, and `stderr` for `Console.warn`/`Console.error`.
  - Implemented deterministic stringification across both Python reference interpreter and Rust production runtime (`ReasonRuntime`).
  - Added strict rejection of unsupported JavaScript APIs (`Js.*`) with diagnostic code `NAM-2004` and actionable QuickFix candidates to `Console.log` and `print`.
  - Captured `console_output` events in runtime host IPC payload and `--json` execution envelope, decoupling console output streams from JSON protocol communications.
- [RS-DXLI-09] Documented language identity, official samples, and unified CLI workflows (#46):
  - Published explicit language identity and disambiguation notice across `README.md`, `docs/README.md`, `docs/guides/quickstart.md`, and `docs/language-reference.md`, establishing ReasonScript as an independent reasoning-first language not affiliated with or derived from ReScript, Reason, or ReasonML.
  - Added verified canonical `.rsn` samples in `examples/` (`01_hello_world.rsn`, `02_arithmetic.rsn`, `03_branching.rsn`) utilizing standard `model`, `fn`, and `calculation` constructs.
  - Aligned the core project workflow (`reason init` -> `reason check` -> `reason build` -> `reason run --json`) across README and Quickstart documentation.
  - Unified all documentation code fences to ```reasonscript```.
  - Updated VS Code extension package metadata (`vscode-extension/package.json`) to emphasize reasoning-oriented AI workflows.
- [RS-DXLI-05] Refreshed VS Code / LSP diagnostics, completions, hover, and definition jump (#45):
  - Implemented real-time diagnostic push notifications (`textDocument/publishDiagnostics`) on file open and change.
  - Added LSP `CodeAction` provider (`textDocument/codeAction`) converting diagnostic `fix_candidates` into executable `WorkspaceEdit` objects for instant QuickFixes.
  - Refreshed completion engine with context-aware member completion on trailing dots (`runtime.`, `vision.`) and detailed Markdown documentation.
  - Upgraded hover tooltips to rich syntax-highlighted Markdown blocks with declarations, signatures, modules, and visibility.
  - Enhanced definition resolution for local and cross-module symbols.
- [RS-DXLI-03] Added title, help, and actionable fix candidates to diagnostics (#44):
  - Enriched diagnostics with structured `DiagnosticFix` models (`title`, `description`, `edits`, `priority`) and `help` guidance across compiler phases.
  - Implemented smart fix generators for reserved top-level constructs (`world`/`system`/`component` -> `model`/`module`), invalid package semicolons, unterminated strings, and typo resolution using identifier proximity.
  - Enhanced human-readable CLI renderer (`render_diagnostics`) to display `= help:` and `= suggested fix:` blocks with formatted replacement code.
  - Attached remediation payloads (`fix_candidates` and `help`) to LSP diagnostic `data` fields to power editor QuickFix / CodeAction workflows.
- [RS-DXLI-01] Unified error code hierarchy and established Diagnostic Registry (#43):
  - Added `DiagnosticDefinition` and centralized `DiagnosticRegistry` (`toolchain/diagnostics.py`) cataloging standard diagnostic codes across all 10 canonical categories (`CLI`, `SRC`, `PRJ`, `LEX`, `PAR`, `NAM`, `TYP`, `BLD`, `RUN`, `ICE`).
  - Added automatic title, help, and category resolution in `diagnostic_from_parts` based on registry definitions.
  - Implemented backward compatibility alias resolution (e.g., mapping `LL-002`, `PV-1`, `PV-4`, `NS-001`, `FN-005` to canonical codes).
  - Enhanced `validate_diagnostic_registry` with default catalog self-validation against duplicate codes, invalid severities, and unknown categories.
- [RS-DXLI-04] Established shared Compiler Frontend API for CLI and LSP (#42):
  - Created `frontend/compiler_frontend.py` providing `FrontendRequest` and `FrontendResult` for deterministic in-memory and file analysis.
  - Unified pipeline stages across `lexer` -> `parser` -> `name_resolution` -> `type_check` -> `completed`.
  - Implemented panic / exception isolation returning `ICE-0001` (Internal Compiler Error) diagnostics to prevent host crashes.
  - Integrated `CompilerFrontend` into LSP analyzer (`ReasonScriptLanguageServer._analyze`), guaranteeing complete parity of diagnostic code, severity, source range, and message between CLI and LSP.
- [RS-DXLI-02] Implemented common Diagnostic model with Source Span and JSON contract (#41):
  - Defined standard classification categories and prefixes: `CLI`, `SRC`, `PRJ`, `LEX`, `PAR`, `NAM`, `TYP`, `BLD`, `RUN`, `ICE`.
  - Modeled `SourcePosition`, `SourceSpan` (half-open `[start, end)`), `title`, `help`, `fixes` (fix candidates), and compiler/runtime versions.
  - Added JSON Schema `schemas/diagnostics.schema.json` adhering to `reasonscript-diagnostics/1.0`.
  - Added `--diagnostic-format json` to `reason check` for single files and workspaces, generating deterministic diagnostic documents from the same Diagnostic objects as human-readable output.

### Documentation
- Replaced phase-oriented language specifications with one current,
  implementation-aligned language reference and a standard-library index.
- Added a concise Quickstart, installation index, contribution guide, and
  coding-agent guide for the public repository.
- Removed development specifications, implementation reports, and obsolete
  version-specific installation guides from the public documentation tree.
- Moved frozen Tensor and runtime manifests to `contracts/` and the relation
  matrix benchmark evidence to `benchmarks/`.

### Changed
- Updated tests and release metadata to reference current public documentation
  and machine contracts instead of deleted development records.
- Removed a ReasonUnit validation dependency on a prose report; validation now
  uses canonical machine-readable summaries.

## [0.5.5.9] - 2026-09-05

### Added
- Integrated the merged numeric-semantics and tensor-lifecycle PRs.
- Added deterministic numeric promotion across the language surface and
  native runtime, including mixed numeric regression coverage.
- Added deterministic release of unreachable protected Tensor lifecycles.
- Added multiline parenthesized-expression support and stable transition IDs
  for tooling consumers.

### Fixed
- Updated CI dependency preparation and streamlined redundant legacy checks.
- Hardened the playground pipeline's exception handling.

## [0.5.5.8] - 2026-08-30

### Added
- Completed ReasonScript Modernization Phases 0 through 5:
  - Phase 0: Enforced executable check contract across CLI and toolchain.
  - Phase 1: Implemented unified enum, optional, and pattern matching runtime.
  - Phase 2: Added `string.*` and collection standard library functions.
  - Phase 3: Implemented execution-based test framework with `assert` and `assert_eq`.
  - Phase 4: Enabled controlled recursion with call graph analysis and recursion limits.
  - Phase 5: Reconciled module, manifest, and ReasonGraph native transaction parity.

### Fixed


- Completed UERA-8 optimizer integration: Computation IR now classifies pure
  functions conservatively, inlines eligible non-recursive functions with at
  most 32 instructions, and performs trace-preserving loop-invariant code
  motion for proven-total expressions. Built-project and standalone native
  execution both consume optimized IR. Added a reproducible Relation Matrix
  benchmark recording result parity, a 0.01131-second optimized median, and a
  1.336x speedup against the unoptimized interpreter.
- Completed UERA-9 diagnostics for parenthesized multiline expressions:
  unexpected and unclosed parentheses report exact physical line/column
  locations, and regression tests now assert call-node source locations.
- Stabilized GitHub CI by building `reason-runtime-host` inside Test and CI
  jobs before runtime tests and by freezing Ruff to the repository's intended
  error rule families.
- Restored the accepted `reason run --result-output PATH` contract: the file
  contains only the finite JSON-compatible calculation result, while the full
  runtime envelope remains available through `--json` and `--out`. Removed the
  conflicting v0.5.5.4 regression expectation that caused canonical CI to fail.
- Restored runtime trace collection for `reason run --json`, preserving the
  Vision and other machine-readable trace contracts while keeping `--trace` as
  the explicit switch for human-readable runs.
- Synchronized the RUO first-class runtime and Rust consolidation documents
  with the completed strict-native implementation: all 16 `ruo.*` functions
  execute in Rust without product fallback, and the documented workspace
  layout now matches the consolidated Cargo workspace.

- Completed first-class ReasonUnit Object bindings in the language and Python
  computation runtimes. `ReasonObject` and related opaque RUO types now resolve
  in function signatures, `reason_object` identifiers infer `ReasonObject`,
  `ruo.*` calls provide result types and statically reject known argument-kind
  mismatches, and both the AST evaluator and Python Computation IR interpreter
  execute capability-confined Object bindings through a shared dispatcher.
  Added `call_ruo` and Object binding records to `reason-computation-ir/0.1`;
  the Rust VM now verifies native Objects and executes identity, snapshot,
  resolution, status, and diagnostics, with the remaining operations routed to
  the Python fallback. RUO-W1 world-level cutover remains explicitly deferred.

- Hardened the `optimizer.*` implementation after a completeness audit:
  `optimizer_dispatch.rs` now checks argument count upfront (a hand-built
  IR document with too few arguments previously panicked via an
  unchecked slice index instead of returning `OPT-002` -- unreachable
  from real `.rsn` source, but a real robustness gap for hand-built IR);
  `TensorRuntime.call_optimizer` now accepts and attaches
  `_source_location` to raised errors, matching `call()`'s diagnostics
  (both the IR interpreter and the AST evaluator now thread it through);
  named-argument syntax on an `optimizer.*` call is now rejected with
  `OPT-002` at parse time instead of falling through to a misleading
  `TSF-016` Tensor diagnostic. 4 new regression tests.

### Added

- Completed Rust runtime consolidation Phase 9 cleanup: deleted the
  unreferenced `Legacy/runtime` tree and `RuntimeComplex` placeholder crate;
  removed Phase 6 optional-dispatch probes, Tensor-I/O fallback detection,
  `fallback_reason` result metadata, stale shadow-mode guidance, and obsolete
  build/pytest entries; and renamed the native dispatch regression suite.
  Python reference engines and `RuntimeReal/HybridRuntime` remain because
  active differential and SDK/DTO compatibility tests still require them.

- Completed Rust runtime consolidation Phase 8: renamed the primary workspace
  to `ReasonRuntime/`, moved the RUO and Vision libraries/binaries into
  `crates/reason-object-core` and `crates/vision-core`, switched build/install/
  validation discovery to the unified workspace target, and deleted the
  superseded `ReasonComputationRuntime`, `NativeReasonUnitRuntime`, and
  `VisionRuntime` directory layouts and duplicate Cargo lockfiles.

- Completed Rust runtime consolidation Phase 7: removed Python evaluator
  fallback from standalone and project execution, switched project validation
  and `reason tensor import|inspect|verify` to the Rust host, and separated the
  compiler's Tensor contract registry from the Python Tensor evaluator. Native
  host/lowering/capability/bridge/runtime failures now remain structured Rust
  diagnostics. Python evaluators are retained only as differential-test and
  benchmark references pending their final deletion gates.

- Completed Rust runtime consolidation Phase 6: added an in-process Rust
  reasoning core for `runtime.search`, `runtime.simulate`, `runtime.predict`,
  and `runtime.plan`; lowered those calls through Computation IR; propagated
  RuntimeReal/HybridRuntime backend selection; and returned native reasoning
  result, trace, and ExecutionPlan data. Differential tests freeze the existing
  Optional result and diagnostic ABI against both Python reference evaluators.

- Completed Rust runtime consolidation Phase 5: all 16 `ruo.*` functions and
  both `vision.*` functions now execute as libraries inside the Rust runtime
  host. Added canonical RUO-F1 save/publication, transaction and query parity,
  Vision capability/path enforcement, native Vision trace, and differential
  Python/Rust tests for results, diagnostics, saved Objects, and Tensor
  resources. The Python RUO/Vision runtimes remain reference/fallback code
  pending the Phase 7 retirement gates.

- Added Phase 10's minimal SVD foundation (narrowed from the full
  "Tucker optimizer/rank選択/denoise" scope after confirming no SVD,
  eigendecomposition, or Tucker decomposition existed anywhere in this
  repository to build Tucker on top of): a one-sided Jacobi SVD
  (Hestenes' method) implemented identically and independently in
  `frontend/tensor/linalg.py` and
  `ReasonComputationRuntime/crates/tensor-core/src/linalg.rs`. Not
  wired into the `tensor.*` language surface/IR yet -- `U`/singular
  values/`V` are three differently-shaped outputs, hitting the same
  "no synthetic struct return type" gap `optimizer.*`'s `join`/`project`
  already document, a real separate design decision. Verified against
  closed-form singular values, reconstruction accuracy, and `U`/`V`
  orthogonality on both sides independently (no IR/CLI path exists yet
  for the usual subprocess differential test, so both implementations
  are checked against the same shared expected values instead). 4 new
  Rust unit tests, 10 new Python tests
  (`tensor_standard_functions_tests/test_linalg_svd.py`). Tucker
  decomposition itself (mode-n unfolding, core tensor computation, rank
  selection, `@approximate` syntax) remains real follow-up work; see
  AGENTS.md.
- Added Phase 9's `NumericMode::NativeFast` (narrowed after checking
  this environment has no GPU and no system BLAS library, and after a
  scope decision to skip a cost model): a second numeric mode alongside
  the existing, default, completely unchanged `CompatReference`,
  selected via `REASONSCRIPT_NUMERIC_MODE=native-fast` on the Rust CLI.
  Real `f32` rounding (`Dtype::round_for_mode`, a strict superset of the
  existing `cast`) at every intermediate Tensor a native-fast
  computation produces, and `rayon`-parallelized elementwise/unary/
  reduce/matmul op paths in `reasonscript-tensor-core`'s `ops.rs`, each
  proven deterministic by construction (documented per function: fixed
  per-row/per-group sequential accumulation order, never a
  floating-point summation reorder) rather than by luck. 5 new Rust
  unit tests proving bit-exact parity between each parallel function
  and its sequential twin, plus 7 new Python tests
  (`computation_ir_tests/test_computation_ir_native_fast_mode.py`)
  covering default-mode equivalence, real f32 rounding, f64 bit-exact
  parity between modes, and determinism across repeated process
  invocations. `scripts/benchmark_native_fast.py` measures real
  wall-clock speedup (1.42x on this session's 4-core, no-BLAS, no-GPU
  environment for a 700×700 matmul workload) rather than reporting the
  plan's un-validatable "10倍以上" target, which bundles BLAS and GPU
  that are both out of scope here. See AGENTS.md for the full design
  writeup and what's still Pending (BLAS, GPU, a cost model, packed
  `f32`/`f64` storage).
- Added the `relation.*` namespace (Phase 8, "Tensor Logic hybrid",
  narrowed to its relational-algebra core after a scope decision):
  `filter_eq`/`filter_ne`/`filter_gt`/`filter_gte`/`filter_lt`/`filter_lte`,
  `count`, `distinct_by`, and `sort_by` over `Array<Struct>`
  (ReasonScript's existing "array of same-shaped structs" IS a
  relation's tuple set). All type-preserving (input/output share the
  same `Array<Struct>` type), so no synthetic struct return type is
  needed -- `join`/`project` are NOT implemented, since both change a
  row's field shape and hit a real static-typing gap (no way to
  synthesize a `StructDeclarationNode` for a derived field set); this
  needs its own design decision, not made here. Every filter/sort field
  argument is a required string literal (`REL-003` otherwise):
  ReasonScript has no closures, so an arbitrary predicate can't be
  passed. New `call_relation` IR node
  (`frontend/computation_ir/schema.py`), a plain module-level
  `call_relation` dispatcher in `frontend/integrated_computation_runtime.py`
  (no persistent state -- every function is a pure `Array<Struct>` read)
  used by both the AST evaluator and the IR interpreter, and
  `ReasonComputationRuntime/crates/computation-ir/src/relation_dispatch.rs`
  reusing `vm::eval_comparison` directly. New `REL-001`..`REL-007`
  diagnostic family, kept outside the Tensor Standard Functions
  contract. The Phase 7 IR optimizer treats `call_relation` like
  `call_tensor`/`call_optimizer` (side-effect-free, never
  CSE-deduplicated). 19 new differential Python/Rust tests
  (`computation_ir_tests/test_computation_ir_relation_functions.py`),
  plus 3 more covering its interaction with the Phase 7 IR optimizer.
  Found and fixed two real parity/correctness bugs during development:
  Python's `distinct_by` originally used a hash set (raises on an
  unhashable field value, unlike Rust's linear equality scan) --
  switched to a linear scan on both sides; Rust's `sort_by` comparator
  originally derived `Ordering` naively from a single `<` check
  (reports `Greater` for two *equal* fields in both directions, an
  inconsistent comparator) -- fixed to derive a proper 3-way ordering
  from two `<` comparisons, matching Python's `sorted()`. See AGENTS.md
  for the full design writeup, including why the dense/sparse Tensor
  partitioning half of Phase 8 and anything tied to the plan's
  Transformer-specific "Relation Matrix" framing remain out of scope
  (no fixture in this repository).

- Added the `optimizer.*` namespace (SGD, Momentum, Adam, AdamW),
  previously deferred as "Pending -- explicitly deferred as a separate
  scope decision". New language surface (`frontend/tensor/optimizers.py`),
  a new `call_optimizer` IR node alongside `call_tensor`/`call_vision`,
  and a shared numeric implementation in both engines
  (`TensorRuntime.call_optimizer` composed from the same elementwise
  primitives `tensor.*` uses but never autograd-taped, and
  `ReasonComputationRuntime/crates/computation-ir/src/optimizer_dispatch.rs`
  composed the same way from `reasonscript_tensor_core::ops::broadcast_binary`).
  Every function returns a single Tensor (`optimizer.sgd`,
  `optimizer.momentum_velocity`/`optimizer.momentum`,
  `optimizer.adam_moment1`/`optimizer.adam_moment2`/`optimizer.adam`,
  `optimizer.adamw`) rather than a struct, working around a real gap in
  the static type checker (no field access on a synthetic struct return
  type). Deliberately kept outside the Tensor Standard Functions
  contract (`tensor_function_manifest.json`/`reason tensor-manifest
  --check` untouched) with its own `OPT-001`..`OPT-005` diagnostics. 13
  new differential Python/Rust tests
  (`computation_ir_tests/test_computation_ir_optimizer_functions.py`),
  including a 30-iteration Adam training loop that actually converges.
  Both the AST evaluator and the IR interpreter dispatch `optimizer.*`
  calls; the Phase 7 IR optimizer treats `call_optimizer` like
  `call_tensor` (side-effect-free, never CSE-deduplicated). See
  AGENTS.md for the full design writeup and documented gaps (no
  stateful `optimizer.step(handle, ...)` object API, no LR schedulers,
  no gradient clipping).
- Added Phase 7 "IR最適化" (`frontend/computation_ir/optimizer.py`,
  `optimize_program`): constant folding (arithmetic/comparison/unary/
  logical short-circuit/cast, leaving divide-or-modulo-by-zero unfolded
  so RT-ARITH-001 still raises correctly), dead branch elimination,
  unreachable block removal, dead local elimination (never eliminating
  `tensor.load`/`tensor.save`), and local (single-block) common
  subexpression elimination (never deduplicating Tensor/vision/function/
  array-append calls). Runs once on the shared
  `reason-computation-ir/0.1` JSON, benefiting both the Python
  interpreter and the Rust `reason-computation-runtime`. New CLI flag
  `reason computation-ir --optimize`. 18 new differential tests
  (`computation_ir_tests/test_computation_ir_optimizer.py`, comparing
  unoptimized/optimized results across both Python and Rust), including
  a regression test for a self-referential-assign CSE cache-poisoning
  bug (`i = i + 1`) found and fixed during development. Cross-block CSE,
  loop-invariant code motion, a Relation Matrix cache, a compile-time
  gradient-pruning pass, Tensor buffer reuse, and kernel fusion are
  explicitly out of scope (see AGENTS.md for why). Optimizers (SGD/
  Momentum/Adam/AdamW) remain Pending, unaffected by this phase.
- Added Phase 6 "Rust default execution" to `scripts/reason_cli.py`
  (`_run_result`/`_try_rust_execution`): `reason run`/`reason check` now
  try the Rust computation runtime first for calculation/Tensor
  programs, transparently falling back to the Python AST evaluator for
  an unsupported construct, `tensor.load`/`save` without filesystem
  capabilities granted, a trace request (`--trace`/`--json`, since Rust
  doesn't produce trace/metadata parity yet), or any genuine runtime
  error (re-derived via Python's own diagnostic path rather than
  reshaping a Rust error here). `result["execution_mode"]` is now
  `"integrated-rust"` when Rust ran the program. Added opt-in shadow
  mode (`REASONSCRIPT_SHADOW_MODE=1`): re-runs a Rust-executed program
  through Python and warns on stderr (without failing) if they disagree.
  `runtime-cli`'s `serde_json` now uses `preserve_order` so
  `calculation_results` comes back in execution order rather than
  alphabetized. 8 new tests
  (`runtime_completeness_tests/test_native_runtime_dispatch.py`).
  Optimizers (SGD/Momentum/Adam/AdamW) remain Pending, per an explicit
  decision to treat that as separate, not-yet-scoped work (see AGENTS.md).
- Added Phase 5 "Rust Autograd" to `reasonscript-tensor-core`
  (`autograd.rs`: tape + VJPs for every differentiable forward op the
  crate implements) and wired `parameter`/`detach`/`requires_grad`/`grad`
  into `tensor_dispatch.rs`, matching Python's `_GradNode`/`_vjp`/
  `TensorRuntime.grad` exactly (including first-occurrence tie-breaking
  for min/max gradients). Verified via a standalone Rust finite-difference
  unit test (no Python needed), 18 new differential parity tests
  (`computation_ir_tests/test_computation_ir_autograd_parity.py`), and a
  hand-rolled 20-step gradient-descent loop matching `0.8**20` to full
  f64 precision in both languages. Found and fixed a real bug along the
  way: Python's broadcast ops (`add`/`multiply`/...) silently auto-box a
  bare scalar/array literal operand into an untracked Tensor
  (`_operand()`); the initial Rust port required an explicit Tensor
  handle for both operands and rejected `tensor.multiply(x, 0.1)` with
  `RT-CALL-005` until `operand_id()` was added to mirror that. Optimizers
  (SGD/Momentum/Adam/AdamW) are explicitly NOT implemented: there is no
  `optimizer.*` namespace anywhere in ReasonScript's language surface or
  Python runtime to port from or diff against (see AGENTS.md).
- Added `reasonscript-tensor-core` to `ReasonComputationRuntime/`,
  implementing Phase 4 ("Rust Tensor forward"): Tensor storage/handle,
  dtype system (compat-reference: f64 internally regardless of declared
  dtype), dense CPU reference ops, a SHA-256-counter RNG matching Python
  byte-for-byte, and `.rstensor` encode/decode with verified
  bidirectional cross-language interop (Rust writes/Python reads and
  vice versa). Wired into `computation-ir`'s VM via
  `tensor_dispatch.rs`, which now executes ~50 of the 65 Tensor Standard
  Functions for real (creation, inspection, shape ops, broadcast
  binary/comparison/unary elementwise, reductions, dot/matmul/norm,
  cast, to_array/scalar, the 4 RNG functions, load/save) rather than
  always returning `RT-UNSUPPORTED-001`. `slice`/`narrow`/`gather`/
  `concat`/`stack`, the neural-net inference ops
  (`relu`/`softmax`/`linear`/`conv2d`/`max_pool2d`/`avg_pool2d`), and
  autograd (`parameter`/`detach`/`requires_grad`/`grad`, Phase 5) remain
  `RT-UNSUPPORTED-001`. Found and fixed a real cross-language semantic
  gap along the way: Python `float / 0.0` raises at computation time
  (normalized to `TensorError("TSF-012", ...)`) while Rust's `f64`
  division silently produces `inf`; the Rust divide op now pre-checks
  for a zero divisor to match. 16 new differential tests
  (`computation_ir_tests/test_computation_ir_tensor_parity.py`), all
  passing, including exact RNG value equality and both `.rstensor`
  interop directions.
- Added `ReasonComputationRuntime/`, a new independent Cargo workspace
  implementing the Phase 3 "Rust VM skeleton": `computation-ir` (a
  `reason-computation-ir/0.1` decoder plus a Tensor-less basic-block VM
  matching `frontend/computation_ir/interpreter.py`'s semantics and RT-*
  error codes instruction-for-instruction) and `runtime-cli` (the
  `reason-computation-runtime` binary). `call_tensor`/`call_vision`
  return `RT-UNSUPPORTED-001` rather than executing (Phase 4+ scope).
  `frontend/computation_ir/rust_bridge.py` +
  `computation_ir_tests/test_computation_ir_rust_parity.py` implement the
  Phase 3 gate ("Tensorなしcalculationのpython/Rust一致"), skipping (not
  failing) if the binary isn't built.
  `scripts/test_platform.py`'s `RUST_CRATES`/`RUST_TEST_CRATES` now
  include it, so `python3 scripts/test_platform.py test` builds and
  `cargo test`s it before the Python parity tests run.
- Added `frontend.computation_ir`: a Phase 2 `reason-computation-ir/0.1`
  implementation — AST-to-basic-block lowering (`lowering.py`), a
  temporary Python interpreter for that IR (`interpreter.py`), structural
  schema validation (`validation.py`), and a differential test harness
  proving the IR interpreter agrees with the existing AST evaluator
  (`differential.py`, `computation_ir_tests/`). Exposed via
  `reason computation-ir [--json] [--validate] <file.rsn>`. Rust work is
  explicitly out of scope for this phase; see AGENTS.md for the exact
  language-construct coverage and known scope limits.
- Added `float(x)` / `int(x)` explicit numeric conversion builtins
  (ReasonScript modernization plan L-004). `int(x)` truncates toward
  zero. Validated in `frontend/language_surface/validation.py`
  (`CAST-001`/`CAST-002`), evaluated in
  `frontend/integrated_computation_runtime.py` (`RT-CALL-005`) and
  `frontend/language_surface/integration.py`'s compile-time folding.
- Added `TensorRuntime.no_grad()` (`frontend/tensor/runtime.py`), a
  context manager that suppresses autograd tape recording for its
  duration, implementing the plan's "evaluationをno-gradにする" Phase 1
  item.

- Added `reason tensor-manifest`, which emits a frozen
  `reasonscript-tensor-function-manifest/1.0` JSON manifest of every
  `tensor.*` function's argument/return/diagnostic contract, and a
  `--check` mode that fails when the live contract set drifts from the
  committed baseline (`docs/reports/tensor_function_manifest.json`). A
  regression test (`tensor_standard_functions_tests/test_tensor_function_manifest.py`)
  enforces this baseline in CI. This is the "契約manifest化 / 契約凍結"
  Phase 0 baseline task from the ReasonScript modernization plan.
- Added `scripts/benchmark_tensor.py` (`make benchmark-tensor`), a
  micro/operator-tier benchmark harness measuring per-call latency of the
  current Python Tensor runtime (cast/dispatch, elementwise, reduction,
  matmul, softmax, gather), producing a `reasonscript-tensor-benchmark/1.0`
  JSON report. This establishes the Phase 0 "before" baseline the plan's
  later Rust runtime and IR-optimizer phases are meant to be measured
  against.

### Fixed

- Fixed `/` and `%` leaking a raw Python `ZeroDivisionError` out of
  `frontend/integrated_computation_runtime.py`'s expression evaluator
  instead of the `IntegratedRuntimeError` diagnostic every other failure
  path there uses. Division/modulo by zero now raises
  `IntegratedRuntimeError("RT-ARITH-001", ...)`. Found while implementing
  the L-006 DIVIDE type fix below; Tensor division-by-zero was already
  handled correctly (wrapped as `TensorError("TSF-012", ...)` at the
  `TensorRuntime.call()` boundary), so this inconsistency was isolated to
  the scalar language evaluator.
- Fixed the static type checker returning `Int` for `Int / Int` when `/`
  actually evaluates to a Python float at runtime (a real type/value
  mismatch). `/` is now always typed `Float`, matching its true-division
  runtime semantics (ReasonScript modernization plan L-006, partial: `//`
  is not introduced, since it is the existing line-comment token).

## v0.5.4.5 — 2026-08-07

### Added

- Added Tensor Training Foundation v0.2 with NCHW Conv2d, MaxPool2d,
  AvgPool2d, reverse-mode automatic differentiation, slice/gather, stateless
  seeded random Tensor creation, and bounded autograd lifecycle management.
- Added the checksum-verified `.rstensor` file profile, capability-checked
  `tensor.load` / `tensor.save`, and `reason tensor import|inspect|verify`
  commands for JSON, CSV, and optional NumPy input.

### Fixed

- Released Tensor backend values after they become unreachable from integrated
  runtime environments, preventing iterative tensor programs from exhausting
  the 1,000-live-value policy.
- Kept loop trace snapshots bounded by serializing Tensor metadata instead of
  implicitly materializing every element through `tensor.to_array`.
- Accepted decimal scientific notation in ReasonScript numeric literals.
- Propagated parsed Tensor call locations into runtime diagnostics and tensor
  trace source references.

### Changed

- Cleaned up repository documentation for the open-source release: removed
  internal validation reports, phase completion reports, and audit artifacts;
  added a documentation index at `docs/README.md`.

## v0.5.4.4 — 2026-08-02

### Added

- Added a file-tree overlay to `reason view` (the `e` key): pass a
  directory, or nothing at all, to browse a project's `.rsn` files instead
  of naming one up front. The tree auto-picks a starting file, highlights
  whichever file is currently open, and lets `j`/`k`/`h`/`l`/`Enter`/`Esc`
  navigate, expand/collapse, and select. `--root <dir>` scopes the tree
  independently of which file was opened. `--json`/`--plain` still require
  a specific file (`CV-007`); a directory with no `.rsn` files anywhere
  under it is `CV-008`. See `docs/development/code_viewer_design.md` §17.

## v0.5.4.3 — 2026-08-02

### Added

- Added `reason view`, a terminal CodeViewer that browses a `.rsn` source
  file alongside its compiled Surface AST, Semantic AST, Reason IR, and
  ExecutionPlan, correlating the declaration under the cursor with the
  stage nodes derived from it. Supports `--json` and `--plain` output for
  CI/agent use, and an interactive curses UI (search, stage-node JSON
  pointer copy, an all-stages diagnostics summary) when attached to a real
  terminal. Non-interactive environments automatically get `--plain`
  output. On Windows, the interactive UI requires the new optional
  `windows-curses` dependency (`pip install 'reasonscript[viewer]'`);
  without it, `reason view` still works via the `--plain` fallback.
  See `docs/development/code_viewer_design.md` and
  `docs/reference/ReasonScript_v0_5_CLI_Reference.md`.

## v0.5.4.2 — 2026-07-28

### Added

- Added the Safe-Rust Semantic Visualization Runtime v0.1 with deterministic
  2D Semantic Scene projection, validation, transactions, SVG output, and
  canonical evidence-bearing artifacts.
- Added `reason visualization` and packaged `reason-visualization` native
  runtime support, including staged and installed distribution validation.

## v0.5.2.4 — 2026-07-25

### Fixed

- Unified standalone and canonical CI Golden corpus results, retained
  actionable underlying diagnostics, and added `GT-011` for a missing corpus.
- Added compact single-line `struct` declarations with nested composite type
  support and `PARSE-001` diagnostics for malformed declarations.
- Added successful global `reason --help`, `reason -h`, and `reason help`
  discovery.

## v0.5.2.3 — 2026-07-25

### Fixed

- Corrected nested function-call lowering to evaluate inner calls before
  branching outer calls, merge alternative inner return states without
  duplicate transition IDs, and pass literal inner results into outer branch
  evaluation.
- Added multiline typed function parameter-list parsing.

## v0.5.2.2 — 2026-07-24

### Fixed

- Corrected RUO native runtime discovery so installed `reason object` and
  `reasonunit-runtime` commands resolve binaries from the active distribution
  rather than the caller's project directory.
- Corrected Python/Rust RUO-F1 interoperability by hashing the canonical raw
  record body in the native reader instead of a re-serialized JSON value.
- Added exponent-number, VisionRuntime-to-RUO, arbitrary-working-directory,
  and record-tamper regression coverage.

### Validation

- Focused RUO-F1/N1/N2/Vision regression: 54 PASS.
- Native Rust tests, Clippy, and rustfmt: PASS.
- `reason ci --json`: PASS, 1092 tests.

## v0.5.2.1 — 2026-07-23

### Fixed

- Restored every provenance-declared executable after ZIP extraction and added
  pre-activation native runtime probes, preventing `reason-vision` and
  `reasonunit-runtime-native` from reaching validation with mode `0644`.
- Added a bounded packaged-CLI permission bootstrap so the v0.5.1 updater can
  activate v0.5.2.1 without requiring a prior updater hotfix.
- Preserved per-command post-install diagnostics in update, validation, and
  automatic rollback reports.

### Added

- Implemented Integrated Runtime Completeness v0.2:
  - Scalar-only calculations now use the integrated numerical runtime without
    requiring Tensor, Vision, or loop trigger syntax.
  - Added array index access/assignment, user functions, struct values/member
    access/field assignment, deterministic `array.append`, and atomic
    `reason run --result-output PATH`.
  - Added installed/development resolution, packaging, and staged smoke
    validation for `reasonunit-runtime-native`.
  - Clarified that `reason object` owns canonical Object operations rather than
    numerical physics evaluation.

- Implemented ReasonScript Phase RUO-M1 Legacy ReasonUnit Migration v1.0:
  - Added deterministic read-only discovery and classification, SHA-256 source
    freeze, semantic authority analysis, versioned plans, stable-ID preservation
    and semantic-locator ID generation, bidirectional traceability, and bounded
    offline input handling.
  - Added staging-only conversion to canonical RUO-U1/RUO-F1 Objects and RUO-T1
    resources, lossless `legacy` extension retention, semantic reconstruction
    comparison, and direct RUO-N1 native and RUO-N2 binding validation.
  - Added explicit project-atomic publication, generated consumer bindings,
    source/plan-bound evidence, idempotent republishing, and rollback that
    preserves both prior and migrated evidence.
  - Added the consolidated `reason object migrate` workflow, 21 fixture
    classes, all 24 diagnostics, a project-owned schema, 57 canonical
    artifacts, and six inventoried migration fixture files.

### RUO-M1 Validation

- RUO-M1 matrix: 63/63 PASS; dedicated migration tests: 20 PASS.
- Focused RUO regression: 163 PASS.
- Native Rust checks, Clippy, rustfmt, and Agent Protocol: PASS.
- `reason ci --json`: PASS, 1071 tests.

- Implemented ReasonScript Phase RUO-N2 ReasonUnit Object Language and CLI
  Integration v1.0:
  - Added nested `reason_object` bindings for `model` and compatibility
    `module`, deterministic clause/source spans, static path and identity
    validation, stable `ReasonObjectBindingIR`, typed `ReasonObjectOperationIR`,
    and explicit capability/native-load/transaction/save execution-plan stages.
  - Added all 12 RUO opaque language types, 10 presence/failure states, and 16
    versioned `ruo.*` standard functions mapped to RUO-N1 native operations.
  - Added the consolidated `reason object` CLI, deterministic formatter,
    capability-gated native loading and atomic persistence, seven offline
    examples, 28 invalid cases, a project-owned schema, and all 56 canonical
    artifacts.
  - Recorded the additive RUO-N1 implementation-status normalization without
    changing any RUO-N1 historical canonical artifact.

### RUO-N2 Validation

- RUO-N2 matrix: 67/67 PASS; dedicated integration tests: 17 PASS.
- Focused RUO and language compatibility regression: 159 PASS.
- Native Rust tests: 5 passed; Clippy and rustfmt: PASS.
- `reason ci --json`: PASS, 1051 tests.
- Agent Protocol: PASS.

- Implemented ReasonScript Phase RUO-N1 Native ReasonUnit Object Runtime Type v1.0:
  - Added the safe-Rust `NativeReasonUnitRuntime` core with namespaced stable IDs,
    generation-checked handles, deterministic native registries, immutable
    concurrent-read snapshots, atomic optimistic transactions, native queries,
    resource lifecycle contracts, Tensor views, and explicit Runtime/Cluster
    projections.
  - Added native RUO-F1 loading and byte-preserving snapshot writing, the thin
    `reason reasonunit-runtime` CLI boundary, 21 fixture classes, 26 hostile and
    invalid cases, a project-owned artifact schema, and all 54 RUO-N1 canonical
    artifacts.
  - Validated RUO-N1-T001 through T074, three-run byte equality, zero unsafe
    blocks, reference/native parity, prerequisite preservation, and transition
    `PROCEED_TO_RUO-N2`.

### Validation

- Native Rust tests: 5 passed; Clippy and rustfmt: PASS.
- Earlier RUO focused regression: 126 passed.
- `reason ci --json`: PASS, 1034 tests.
- Agent Protocol: PASS.

- Implemented the Update Package Provenance and Freshness Verification
  Specification v0.1 (`reasonscript-update-package-manifest/1.0`):
  - `scripts/build_update_package.py` now records the source commit, dirty
    tree state, builder identity and hash, validation profile hash, and
    per-file payload hashes into a canonical
    `metadata/update_package_manifest.json` with a sidecar SHA-256, rejects
    release builds from dirty source trees, stages packages under
    `dist/.staging`, self-validates them with the install-side validator,
    and emits archive/manifest sidecar hashes.
  - `reason update` validates package provenance before staging or
    activation (INS-PROV-001..020 diagnostics), classifies package
    freshness (`fresh`/`stale`/`unknown`/`invalid`/`development`), rejects
    stale, dirty, development-class, and legacy (manifest-less) packages by
    default, and supports `--expected-commit`,
    `--allow-development-package`, and `--allow-legacy-package`.
  - Added `reason update package-inspect <archive>` and
    `reason update package-validate <archive>`.
  - Successful updates retain the package manifest and an installation
    record under `versions/<v>/metadata/`, write
    `reasonscript-update-transaction/1.1` artifacts under
    `metadata/transactions/`, and `reason install-info --json` reports the
    active package provenance; provenance survives rollback for every
    installed version.
  - Added `schemas/update_package_manifest.schema.json`
    (provenance manifest) and `schemas/update_transaction.schema.json`;
    the previous package-manifest schema moved to
    `schemas/install_manifest_v1_1.schema.json`.

## ReasonScript Dynamic ReasonUnit Cluster Execution v0.1 - 2026-07-18

### Status

VALIDATED

### Added

- Added the optional Rust Dynamic ReasonUnit Runtime under
  `ClusterRuntime/src/dynamic`.
- Added deterministic Dynamic Unit Proposal validation and canonical
  ReasonUnit ID generation.
- Added duplicate proposal and duplicate ReasonUnit elimination.
- Added Coordinator-owned lifecycle management with terminal-state protection.
- Added atomic, checksummed Dynamic Plan Revisions at logical-step and epoch
  boundaries.
- Added dynamic dependency validation and cyclic dependency rejection.
- Added declared state access, state proposal validation, conflict detection,
  and Coordinator-owned shared-state commits.
- Added bounded branch management, global and branch budgets, pruning, and
  explicit budget termination.
- Added suspension, reactivation, replacement, retirement, and worker-failure
  reassignment.
- Added quiescence, state stability, convergence evaluation, and convergence
  reporting.
- Added the `reason cluster dynamic` plan, simulate, run, validate, compare,
  and test-model commands through a thin Python CLI adapter.
- Added nine Dynamic ReasonUnit JSON Schemas.
- Added nine canonical Dynamic ReasonUnit artifacts and offline replay
  validation.
- Added DRU-TM-001 through DRU-TM-013 and molecular scenario DRU-TM-MOL-001.

### Validation

- Rust integration tests: PASS.
- Dynamic and molecular acceptance scenarios: 14/14 PASS.
- Dynamic CLI tests: 2 PASS.
- Dynamic artifact validation: 9/9 PASS.
- `reason ci --json`: PASS, 879 tests.
- `reason agent-protocol --json`: PASS, AP-001 through AP-010.
- Canonical agent report: COMPLETED.

### Compatibility

- ReasonScript grammar is unchanged.
- Reason IR semantics are unchanged.
- ExecutionPlan semantics are unchanged.
- Single-node Runtime behavior is unchanged.
- Static Cluster Runtime behavior is unchanged.
- Static Cluster Runtime canonical artifacts are unchanged.
- Python does not implement Dynamic Runtime semantics.

## ReasonScript Install Foundation v1.1 - 2026-07-14

### Added

- Added the cross-platform `reason update` CLI for package checks, local package updates, installed-state validation, and rollback.
- Added common install state, current-version, managed-file inventory, update-history, package checksum, and update-report contracts.
- Added deterministic version planning, SHA-256 verification, archive traversal protection, staging, version-directory installation, atomic activation, preservation, and rollback.
- Added macOS, Linux, and Windows Platform Adapter contracts plus a dependency-free native Rust activation helper.
- Added deterministic local update-package generation and bundled Phase 1R validation fixtures.

### Changed

- Updated ReasonScript from 0.5.0 to 0.5.1 so the update foundation ships as a distinct Release Unit.
- Updated clean installation to create v1.1 metadata while retaining the v1.0 root manifest and `current` compatibility entry.
- Updated the fixed launcher to resolve `metadata/current.json` and the active version's `bin/reason-runtime`.

### Validation

- Native updater unit test: PASS.
- Install/update regression tests: PASS.
- Installed `0.5.0 -> 0.5.1`, post-install validation, and explicit rollback lifecycle on macOS arm64: PASS.
- `reason ci --json`: PASS, 839 tests.
- Linux and Windows adapters are implemented and contract-tested; device validation remains pending.

## ReasonScript KDA-2 Component Validation v1.0

### Status

PROPOSED (specification); executed with result VALIDATED — see Execution Results below.

### Added

- Added the formal KDA-2 component-validation contract, Specification ID `reasonscript-kda2-component-validation/1.0`.
- Added installed-only Runtime provenance validation (KDA2-V1).
- Added Dataset, Feature, Rule, Prediction, Evidence, Evaluation, Knowledge, Visualization, Artifact, and Determinism validation phases (KDA2-V2 through KDA2-V13).
- Added `KDA2-CV-001` through `KDA2-CV-050`.
- Added explicit repository-wide CI failure classification (`kda2_related` / `unrelated` / `uncertain`).
- Added formal component-validation result and report contracts.

### Execution Results

- Acceptance criteria: 50 passed / 0 failed
- KDA-2 diagnostics: 0
- Determinism (full pipeline rerun, 416 files compared): PASS, 0 digest mismatches
- Installed-only import provenance: CONFIRMED, no `.deps` or core-repository source used
- KDA-1 regression, `reason doctor --json`, `reason install-validate --json`: PASS
- Repository-wide `./reason ci --json`: FAIL — `CI-008`, classified `unrelated`, does not block KDA-2 component status
- Final KDA-2 Component Status: **VALIDATED**

### Compatibility

- KDA-2 implementation semantics are unchanged.
- Titanic Rule Set v1.0 is unchanged.
- Data Foundation, VSL v0.1, and MLV v0.2 semantics are unchanged.
- Repository-wide certification remains separate from KDA-2 component validation.

## ReasonScript KDA-2 Titanic Rule-based Classification v1.0 Specification

### Status

VALIDATED (KDA-2 Component) — external consumer implementation exists; formal component validation executed and passed via `reasonscript-kda2-component-validation/1.0`.

### Added

- Added the initial formal specification for KDA-2 Titanic Rule-based Classification.
- Added Specification ID `reasonscript-kda2-titanic-rule-classification/1.0`.
- Defined the Dataset, Feature, Rule, Prediction, Decision Path, Evidence, Evaluation, Knowledge, Visualization, Artifact, Determinism, and Installed Distribution contracts.
- Added `KDA2-AC-001` through `KDA2-AC-050`.
- Defined strict installed-only Runtime provenance requirements.
- Separated KDA-2 component validation from repository-wide canonical CI reporting.
- Documented the external implementation and artifact location under the `kaggle-titanic-validation` project.

### Verified External Results

- Dataset rows: 891
- Feature records: 891
- Predictions: 891
- Prediction Evidence records: 891
- Accuracy: 0.7598204264870931
- Balanced accuracy: 0.777538107563992
- AUC: 0.8462755248777681
- Average precision: 0.7903496180334
- Knowledge records: 10
- Visualizations: 14
- Diagnostics: 0
- Repeated-run artifact digest equality: PASS
- KDA-1 regression: PASS

### Validation Status

- External KDA-2 implementation and artifacts: CONFIRMED
- Installed Distribution import provenance: CONFIRMED
- Formal KDA-2 component validation: PENDING
- Repository-wide canonical CI: FAIL — `CI-008 Test failure`
- Repository-wide failures are recorded separately and are not hidden.

### Compatibility

- No KDA-2 domain implementation was added to the ReasonScript Core repository.
- Data Analysis Foundation behavior is unchanged.
- Visualization Standard Library behavior is unchanged.
- ML Evaluation Visualization v0.2 behavior is unchanged.
- Reason IR, ExecutionPlan, Simulation, Knowledge, and Core CLI semantics are unchanged.

## Installed Distribution ML Evaluation v0.2 Correction

- Include the complete `runtime.visualization.evaluation` import closure and v0.2 schemas in installed-distribution validation.
- Record every ML Evaluation Python module in the install manifest under the `ml-evaluation-visualization-v0.2` component.
- Validate installed-only public API imports, repository isolation, Matplotlib-independent evaluation, JSON serialization, and canonical AUC/AP values.

## ReasonScript ML Evaluation Visualization Standard Library v0.2 - 2026-07-12

### Status

VALIDATED

### Added

- Added JSON-safe binary and multiclass classification evaluation models.
- Added confusion matrices, normalization, classification metrics, ROC/AUC, and precision–recall/AP.
- Added Rule coverage/accuracy, error distribution, Decision Path, confidence, and score visualizations.
- Added classification, metric, threshold, Rule, and Decision Path evidence.
- Added evaluation Visualization IR, Render Plan, JSON Schemas, Artifacts, and Manifest integration.
- Added installed external-project regressions.

### Compatibility

- Visualization v0.1 behavior remains unchanged and Matplotlib remains render-time optional.
- Evaluation and JSON Artifact generation require no Matplotlib.
- Data Foundation, Tensor functions, Reason IR, and non-visualization programs remain unchanged.

### Validation

- Binary and multiclass evaluation: PASS
- Confusion matrices, metrics, ROC/AUC, and precision–recall/AP: PASS
- Rule, Decision Path, error, confidence, and score evaluation: PASS
- PNG/SVG rendering and same-environment determinism: PASS
- Installed external-project regression: PASS
- Canonical `reason ci --json`: PASS (808 tests)

---

## ReasonScript Visualization Standard Library v0.1 - 2026-07-12

### Status

VALIDATED

### Added

- Added immutable backend-independent Visualization specifications under `runtime.visualization` (`visual.*`).
- Added basic and analytical chart constructors with Typed Table grouping, aggregation, correlation, and missingness.
- Added the optional Matplotlib reference backend with deterministic PNG/SVG rendering.
- Added Visualization IR, Render Plan, Evidence, Validation, JSON Schemas, and Artifact Manifest output.
- Added seven-chart Titanic and installed external-project regressions.

### Security and Resources

- Added project-root output confinement, path traversal rejection, explicit format and image limits, and lazy backend loading.

### Compatibility

- Matplotlib remains optional through `reasonscript[visualization]`; Core and Data Foundation behavior is unchanged when absent.

### Validation

- Basic and analytical chart contracts: PASS
- Matplotlib PNG/SVG rendering and same-environment determinism: PASS
- Titanic seven-chart regression and installed external-project rendering: PASS
- Canonical `reason ci --json`: PASS (804 tests)

---

## ReasonScript Data Analysis Public Result Serialization v1.0 - 2026-07-12

### Status

VALIDATED

### Added

- Added JSON-safe public data-analysis result envelopes and JSON Schemas.
- Added explicit public/internal Titanic analysis API separation.
- Added deterministic backend, table-summary, dataset, Knowledge, and Evidence serialization.
- Added optional `titanic_analysis_result.json` artifact support and serialization regressions.

### Fixed

- Fixed `analyze_titanic` leaking non-serializable `DataBackend` and `Table` instances.
- Fixed standard `json.dumps` persistence and public result determinism.

### Compatibility

- Titanic metrics, Knowledge count, and Data Analysis Foundation semantics remain unchanged.
- Runtime-context callers use `analyze_titanic_execution`.

### Validation

- Public result serialization, JSON Schema contract, and determinism: PASS
- Installed external-project Titanic regression: PASS
- Canonical `reason ci --json`: PASS (801 tests)

---

## ReasonScript Install Practical Validation Corrections v1.0 - 2026-07-11

### Status

VALIDATED

### Added

- Added `reason version-validate [--json]` and its version-validation schema.
- Added current release metadata consistency validation to canonical CI environment validation.
- Added package-identifier normalization and separate project name/identifier fields.
- Added project-configured artifact output resolution without requiring `--out`.
- Added atomic installed CLI smoke-state finalization and practical external-project regressions.

### Compatibility

- Explicit artifact `--out` remains supported and overrides project configuration.
- Existing projects are never rewritten implicitly.
- Runtime, parser, Reason IR, ExecutionPlan, Simulation, and Knowledge semantics are unchanged.

---

## ReasonScript Install Foundation v1.0 - 2026-07-11

### Status

VALIDATED

### Certification

- Repository validation: PASSED
- macOS local installation validation: PASSED
- Linux x86_64 release certification: PENDING CI runner validation
- Windows x86_64 release certification: PENDING CI runner validation

### Summary

ReasonScript Install Foundation v1.0 establishes the official installation,
environment validation, project initialization, manifest, integrity, and safe
uninstallation contracts for ReasonScript.

The foundation enables users and Coding Agents to install and validate
ReasonScript outside the source repository through a user-scoped installation
layout.

### Added

- Added `reason --version [--json]`.
- Added `reason doctor [--json]`.
- Added `reason install-info [--json]`.
- Added `reason install-validate [--json]`.
- Added `reason init <path> --template minimal`.
- Added macOS and Linux installation through `scripts/install.sh`.
- Added Windows installation through `scripts/install.ps1`.
- Added atomic version installation and activation.
- Added Install Manifest generation.
- Added SHA-256 file integrity records.
- Added source and `pipx` Python package entry points.
- Added Standard Library distribution resources.
- Added Install Foundation JSON Schemas.
- Added safe uninstall with dry-run and purge modes.
- Added platform-specific installation documentation.
- Added installation contract and end-to-end tests.

### Validation

- `reason ci --json`
  - PASSED
- Full test suite
  - 787 passed
- Golden Corpus
  - PASSED
- Phase 8 Golden
  - 6 scenarios passed
- Install Foundation tests
  - 4 passed
- Existing Toolchain conformance tests
  - 39 passed
- Temporary installation lifecycle
  - install: PASSED
  - CLI execution: PASSED
  - manifest validation: PASSED
  - uninstall: PASSED
  - residual file validation: PASSED

### Known Certification Gaps

- Linux x86_64 clean-runner release certification remains to be completed.
- Windows x86_64 clean-runner release certification remains to be completed.
- PyPI publication is not included in Install Foundation v1.0.
- Homebrew, winget, Scoop, Chocolatey, apt, and standalone binary distribution
  remain future distribution channels.

### Compatibility

- Existing repository-local `./reason` execution remains supported.
- Existing CLI behavior is preserved.
- Runtime semantics are unchanged.
- Parser semantics are unchanged.
- Existing Reason IR, ExecutionPlan, Simulation, Knowledge, and ReasoningModel
  contracts are unchanged.
- Optional ML and image-processing backends are not required for Core
  installation.

---

## ReasonScript IDE Phase 4-D - Cross-platform Policy, Tests, and Docs - 2026-07-01

### Status

VALIDATED

### Summary

ReasonScript IDE Phase 4-D has been completed as the Cross-platform Policy,
Tests, and Docs phase.

This phase consolidates the Phase 4 cross-platform adapter foundation. It fixes
the browser-first policy, desktop stub policy, final `PlatformAdapter` contract,
path policy, workspace/artifact adapter policy, command/shortcut policy,
settings persistence policy, notification policy, and desktop shell deferred
policy.

Phase 4-D is a stabilization phase. Parser behavior, runtime behavior,
Reason IR semantics, `/api/analyze`, and `/api/workspace/*` contracts remain
unchanged.

### Added

- Added Phase 4-D policy documentation:
  - `phase4_cross_platform_foundation.md`
  - `browser_desktop_boundary.md`
  - `platform_adapter_final_contract.md`
  - `phase4_policy_index.md`
  - `desktop_shell_deferred_policy.md`
- Added Phase 4 final policy index.
- Added Desktop Shell deferred policy.
- Added Phase 4-D integration tests:
  - platform foundation contract
  - no direct platform leakage
  - browser / desktop boundary
  - required policy docs

### Changed

- Clarified that `BrowserPlatformAdapter` is the official Phase 4 runtime
  target.
- Clarified that `DesktopPlatformAdapter` is only a future replacement point.
- Updated `DesktopPlatformAdapter` capability flags so native dialogs, native
  menus, local filesystem shell integration, and local process execution are not
  exposed in Phase 4-D.
- Clarified that desktop workspace and artifact operations return
  `PlatformErrorKind=unsupported` until a desktop shell provides real
  implementations.
- Updated existing platform adapter contract documentation.
- Updated changelog for Phase 4-D.

### Fixed

- Fixed Phase 4 policy boundary across:
  - `PlatformAdapter`
  - `WorkspaceAdapter`
  - `ArtifactAdapter`
  - `CommandAdapter`
  - `SettingsAdapter`
  - `NotificationAdapter`
- Fixed `NormalizedRelativePath` as the UI file identity policy.
- Fixed analyze-result backed `ArtifactAdapter` as the Phase 4 artifact policy.
- Fixed command-oriented shortcuts as the Phase 4 shortcut policy.
- Fixed Desktop Shell as deferred beyond Phase 4.

### Compatibility

- Existing Playground-first behavior is preserved.
- Phase 3 workspace editing behavior is preserved.
- Phase 3.5 standard layout behavior is preserved.
- Phase 4-A/B/C adapter behavior is preserved.
- `/api/analyze` contract is unchanged.
- `/api/workspace/list` contract is unchanged.
- `/api/workspace/read` contract is unchanged.
- `/api/workspace/save` contract is unchanged.
- Runtime semantics are unchanged.
- Parser behavior is unchanged.
- Desktop shell remains deferred.

### Validation

- `python3 -m pytest tests/ide/test_phase4_*.py -v --tb=short`
  - 23 passed
- `python3 -m pytest tests/ide -v --tb=short`
  - 141 passed
- `npm run build`
  - passed
- `python3 scripts/dev.py test ide`
  - 161 passed
- `python3 scripts/dev.py test smoke`
  - passed
- `python3 scripts/dev.py test backend`
  - 33 passed
- `git diff --check`
  - passed

---

## ReasonScript IDE Phase 4 - Cross-platform UI / Platform Adapter Foundation - 2026-07-01

### Status

VALIDATED

### Summary

ReasonScript IDE Phase 4 has been completed as the Cross-platform UI /
Platform Adapter Foundation.

This phase prepares the Playground-first IDE for future macOS, Windows, and
Linux desktop shell support by separating UI behavior from browser, desktop,
and OS-specific concerns.

Phase 4 does not implement the desktop shell. It establishes the adapter
architecture required for future desktop integration.

### Included Sub-phases

- Phase 4-A: Platform Adapter Core
- Phase 4-B: Workspace & Artifact Adapter Migration
- Phase 4-C: Command / Settings / Notification Adapter
- Phase 4-D: Cross-platform Policy, Tests, and Docs

### Added

- Added `PlatformAdapter`.
- Added `BrowserPlatformAdapter`.
- Added `DesktopPlatformAdapter` stub.
- Added `WorkspaceAdapter` operational boundary.
- Added `ArtifactAdapter` operational boundary.
- Added `CommandAdapter` and `CommandRegistry`.
- Added `SettingsAdapter` persistence.
- Added `NotificationAdapter`.
- Added `PlatformError` model.
- Added `NormalizedRelativePath` validation.
- Added command-oriented shortcut policy.
- Added browser / desktop boundary documentation.
- Added Desktop Shell deferred policy.
- Added Phase 4 integration tests.

### Final Architecture

```txt
UI Components
  -> CommandRegistry / UI State
  -> PlatformAdapter
      -> WorkspaceAdapter
      -> ArtifactAdapter
      -> CommandAdapter
      -> SettingsAdapter
      -> NotificationAdapter
  -> BrowserPlatformAdapter or future DesktopPlatformAdapter
```

### Final Policy

- `BrowserPlatformAdapter` is the official Phase 4 runtime target.
- `DesktopPlatformAdapter` is a future replacement point only.
- Desktop Shell implementation is deferred.
- UI file identity uses `NormalizedRelativePath`.
- Workspace operations go through `PlatformAdapter.workspace`.
- Artifact operations go through `PlatformAdapter.artifacts`.
- IDE actions are command-oriented through `IdeCommand`.
- Settings persist through `SettingsAdapter`.
- User-visible messages go through `NotificationAdapter`.
- Unsupported desktop operations return `PlatformErrorKind=unsupported`.

### Compatibility

- Existing Playground-first workflow is preserved.
- Existing workspace editing behavior is preserved.
- Existing standard IDE layout behavior is preserved.
- `/api/analyze` contract is unchanged.
- `/api/workspace/list` contract is unchanged.
- `/api/workspace/read` contract is unchanged.
- `/api/workspace/save` contract is unchanged.
- Runtime semantics are unchanged.
- Parser behavior is unchanged.
- Desktop shell remains deferred.

### Validation

- Phase 4-D focused tests passed.
- Full `tests/ide` passed.
- UI build passed.
- Official IDE tests passed.
- Smoke tests passed.
- Backend tests passed.
- `git diff --check` passed.

---

## ReasonScript IDE Phase 4-C - Command / Settings / Notification Adapter - 2026-07-01

### Status

VALIDATED

### Summary

ReasonScript IDE Phase 4-C has been completed as the Command / Settings /
Notification Adapter phase.

This phase adds a command-oriented action boundary for IDE operations,
introduces persistent browser settings through `SettingsAdapter`, and routes
user-visible messages through `NotificationAdapter`.

Top Bar actions, panel switching, and keyboard shortcut readiness now share the
same `IdeCommand` surface. This prepares the Playground-first IDE for future
desktop menu and OS-specific shortcut integration.

### Added

- Added expanded `IdeCommand` surface:
  - `openWorkspace`
  - `refreshWorkspace`
  - `saveFile`
  - `analyzeFile`
  - `runCurrentFile`
  - `validateWorkspace`
  - `auditProject`
  - `showOverview`
  - `showPlan`
  - `showSimulation`
  - `showKnowledge`
  - `showArtifacts`
  - `showProblems`
  - `showOutput`
  - `showLogs`
  - `showTests`
  - `clearOutput`
  - `clearNotifications`
- Added `CommandRequest`.
- Added `CommandResult`.
- Added `CommandRegistry`.
- Added shortcut binding table.
- Added command-oriented Top Bar actions.
- Added command-oriented Right Inspector tab switching.
- Added command-oriented Bottom Tool Window tab switching.
- Added browser `SettingsAdapter` persistence using `localStorage` with memory
  fallback.
- Added persistence for:
  - `compilerMode`
  - `rightInspector.activeTab`
  - `bottomToolWindow.activeTab`
- Added `NotificationAdapter` metadata support:
  - `title`
  - `operation`
  - `details`
  - `durationMs`
- Added `PlatformError` to notification severity mapping.
- Added Phase 4-C documentation and contract tests.

### Changed

- Save now routes through the `saveFile` command.
- Analyze now routes through the `analyzeFile` command.
- Run now routes through the `runCurrentFile` command.
- Validate now routes through the `validateWorkspace` command.
- Audit now routes through the `auditProject` command.
- Right Inspector tab selection now routes through command names.
- Bottom Tool Window tab selection now routes through command names.
- Browser settings now use `localStorage` with memory fallback.

### Keyboard Shortcut Policy

Shortcuts bind to `IdeCommand` names, not directly to UI handlers.

Initial bindings:

| Command | macOS | Windows | Linux |
| --- | --- | --- | --- |
| `saveFile` | `Cmd+S` | `Ctrl+S` | `Ctrl+S` |
| `analyzeFile` | `Cmd+Enter` | `Ctrl+Enter` | `Ctrl+Enter` |
| `showProblems` | `Cmd+Shift+M` | `Ctrl+Shift+M` | `Ctrl+Shift+M` |

Full OS-level shortcut binding remains outside Phase 4-C.

### Notification Policy

Notifications are platform-bound user messages with three levels:

- `info`
- `warning`
- `error`

Browser Phase 4-C uses console fallback notifications. Desktop native
notifications are deferred to the desktop shell phase.

### Compatibility

- Existing Playground behavior is preserved.
- Phase 4-B workspace/artifact adapter behavior is preserved.
- `/api/analyze` contract is unchanged.
- `/api/workspace/list` contract is unchanged.
- `/api/workspace/read` contract is unchanged.
- `/api/workspace/save` contract is unchanged.
- Runtime semantics are unchanged.
- Desktop shell remains deferred.

### Validation

- `npm run build`
- `python3 -m pytest tests/ide/test_command_adapter_contract.py tests/ide/test_command_registry.py tests/ide/test_settings_adapter_contract.py tests/ide/test_notification_adapter_contract.py tests/ide/test_shortcut_command_mapping.py -v --tb=short`
- `python3 scripts/dev.py test ide`
- `python3 scripts/dev.py test smoke`
- `python3 scripts/dev.py test backend`
- `git diff --check`

All validation commands passed.

---

## ReasonScript IDE Phase 4-B - Workspace & Artifact Adapter Migration - 2026-07-01

### Status

VALIDATED

### Summary

ReasonScript IDE Phase 4-B has been completed as the Workspace & Artifact
Adapter Migration phase.

This phase moves workspace list/read/save operations and artifact access behind
the `PlatformAdapter` boundary introduced in Phase 4-A. The browser
implementation continues to use the existing backend contracts, while UI
components no longer directly depend on workspace endpoints.

The phase also adds file-backed analyze path validation, analyze-result backed
artifact access, `PlatformError` mapping, and adapter path enforcement.

### Added

- Added operational `BrowserWorkspaceAdapter` support for workspace list,
  workspace file read, and workspace file save.
- Added analyze-result backed `BrowserArtifactAdapter`.
- Added artifact descriptors for `ast.json`, `semantic_ast.json`,
  `reason_ir.json`, `execution_plan.json`, `simulation.json`, `knowledge.json`,
  `diagnostics.json`, and `validation.json`.
- Added `PlatformError` mapping for workspace and artifact operations.
- Added path enforcement for workspace read/save and file-backed analyze.
- Added Phase 4-B documentation.
- Added Phase 4-B contract tests.

### Changed

- Moved workspace open/refresh through
  `PlatformAdapter.workspace.listWorkspace`.
- Moved file selection through `PlatformAdapter.workspace.readFile`.
- Moved save workflow through `PlatformAdapter.workspace.saveFile`.
- Removed direct bridge dependency from `WorkspaceExplorerView`.
- Moved Artifacts tab access through `PlatformAdapter.artifacts`.
- Added pre-validation for `source_context.relative_path` before file-backed
  analyze.
- Kept raw analyze response available through the fallback `All Raw` view.

### Platform Error Mapping

Workspace backend mappings:

| Backend code | PlatformErrorKind |
| --- | --- |
| `NOT_FOUND` | `missing` |
| `PATH_TRAVERSAL` | `path_traversal` |
| `PERMISSION_DENIED` | `permission_denied` |
| `DECODE_ERROR` | `invalid_encoding` |
| `INVALID_ENCODING` | `invalid_encoding` |
| `VERSION_CONFLICT` | `conflict` |
| `READ_ONLY` | `read_only` |

HTTP mappings:

| HTTP status | PlatformErrorKind |
| --- | --- |
| `404` | `missing` |
| `409` | `conflict` |
| other non-2xx | `network_error` |

Thrown fetch failures are returned as `network_error`. Unsupported desktop stub
operations return `unsupported`.

### Compatibility

- Existing Playground-first behavior is preserved.
- Phase 3 workspace editing behavior is preserved.
- Phase 3.5 standard layout behavior is preserved.
- `/api/analyze` contract is unchanged.
- `/api/workspace/list` contract is unchanged.
- `/api/workspace/read` contract is unchanged.
- `/api/workspace/save` contract is unchanged.
- Temporary source analyze mode remains supported.
- Desktop shell remains deferred.

### Validation

- `npm run build`
- `python3 -m pytest tests/ide/test_workspace_adapter_migration.py tests/ide/test_artifact_adapter_migration.py tests/ide/test_adapter_path_enforcement.py tests/ide/test_workspace_adapter_error_mapping.py -v --tb=short`
- `python3 scripts/dev.py test ide`
- `python3 scripts/dev.py test smoke`
- `python3 scripts/dev.py test backend`

All validation commands passed.

---

## ReasonScript IDE Phase 4-A - Platform Adapter Core - 2026-07-01

### Status

VALIDATED

### Summary

ReasonScript IDE Phase 4-A defines the Platform Adapter Core.

This phase introduces the minimum adapter layer required to prepare the
Playground-first IDE UI for future macOS, Windows, and Linux desktop support.
It does not implement a native desktop shell.

### Added

- Added `apps/reasonscript-ide/ui/src/platform/types.ts`.
- Added `PlatformAdapter`, `PlatformEnvironment`, `PlatformErrorKind`,
  `PlatformError`, and `NormalizedRelativePath`.
- Added minimal workspace, artifact, command, settings, and notification
  sub-adapter interfaces.
- Added `BrowserPlatformAdapter`.
- Added `DesktopPlatformAdapter` stub.
- Added active adapter resolver through `getPlatformAdapter()`.
- Added slash-normalized relative path validation.
- Added explicit unsupported operation error policy.
- Added Phase 4-A platform adapter tests and documentation.

### Non-Goals

- No Desktop shell implementation.
- No native file dialogs.
- No native menus.
- No packaging or installer work.
- No terminal emulator.
- No LSP integration.
- No runtime semantic changes.
- No `/api/analyze` contract changes.
- No workspace API contract changes.

### Compatibility

- Existing Playground workflow remains unchanged.
- Existing Phase 3 workspace editing behavior remains unchanged.
- Existing Phase 3.5 standard layout remains unchanged.
- Desktop support remains deferred.

---

## ReasonScript IDE Phase 3.5 - Standard IDE Layout Simplification - 2026-07-01

### Status

VALIDATED

### Summary

ReasonScript IDE Phase 3.5 has been completed as the Standard IDE Layout
Simplification phase.

This phase reorganizes the Playground-first IDE into a simpler Android
Studio-style layout with five major regions: Top Bar, Left Project Pane, Center
Editor, Right Inspector, and Bottom Tool Window.

The overloaded right-pane tab structure has been reduced to five primary tabs:
Overview, Plan, Simulation, Knowledge, and Artifacts. Operational feedback has
been moved into a Bottom Tool Window with Problems, Output, Logs, and Tests
tabs.

### Added

- Added Standard IDE Layout v0.2 implementation.
- Added Top Bar with Project, File, Mode, Validate, Run, Analyze, Audit, and
  Status.
- Added simplified Right Inspector tabs:
  - Overview
  - Plan
  - Simulation
  - Knowledge
  - Artifacts
- Added Bottom Tool Window tabs:
  - Problems
  - Output
  - Logs
  - Tests
- Added `StandardLayoutViews.tsx`.
- Added Phase 3.5 layout contract tests.
- Added Phase 3.5 development documentation:
  - `standard_ide_layout.md`
  - bottom tool window contract
  - cross-platform UI readiness
  - layout migration map

### Changed

- Consolidated Pipeline and Summary into Overview.
- Moved detailed diagnostics to Bottom Problems.
- Moved runtime output to Bottom Output.
- Moved AST, Semantic AST, Reason IR, Validation, and Raw JSON into Artifacts.
- Moved ExecutionPlan into Plan.
- Moved Simulation, Runtime, Input, and Trace information into Simulation.
- Moved Knowledge and evidence information into Knowledge.
- Reclassified Diff, Regression, Baseline, and related outputs toward Bottom
  Tests or future Audit sections.
- Preserved existing functionality through relocation, grouping, and collapsible
  detail sections.

### Cross-platform Readiness

- The five-region layout is compatible with browser and future desktop shell
  embedding.
- UI logic does not depend on OS-specific path separators.
- `relative_path` values are treated as slash-normalized display paths.
- Keyboard shortcuts remain command-oriented for future desktop menu bindings.
- Right Inspector and Bottom Tool Window are compatible with future resizable
  panes.
- Native menus, native file dialogs, packaging, and installers remain outside
  Phase 3.5.

### Validation

- `python3 scripts/dev.py test ide`
  - 104 passed
- `python3 -m pytest tests/ide/test_standard_layout_contract.py -v --tb=short`
  - 4 passed
- `npm run build` in `apps/reasonscript-ide/ui`
  - passed

### Compatibility

- Parser behavior is unchanged.
- Runtime behavior is unchanged.
- Reason IR semantics are unchanged.
- ExecutionPlan semantics are unchanged.
- Simulation semantics are unchanged.
- Knowledge semantics are unchanged.
- `/api/analyze` contract is unchanged.
- Workspace list/read/save contracts are unchanged.
- Phase 3 workspace editing behavior is unchanged.
- Phase 3.5 changes are UI layout and information architecture changes only.

---

## ReasonScript IDE Phase 3 - Local Workspace Editing Foundation - 2026-07-01

### Status

VALIDATED

### Summary

ReasonScript IDE Phase 3 defines the Local Workspace Editing Foundation.

This phase extends the Playground-first IDE from temporary source editing
to workspace file-based development. It introduces selected file state,
editor binding, dirty state tracking, save workflow, analyze-current-file
workflow, per-file diagnostics, and per-file artifact identity. Runtime and
compiler semantics are unchanged — Phase 3 only changes how source text
reaches `/api/analyze`.

### Scope

- Workspace file selection
- Source editor binding
- File read / save
- Dirty state tracking
- Analyze selected file
- Per-file analyze result binding
- Per-file diagnostics
- Per-file artifact identity
- Missing file handling
- Path traversal protection
- Workspace editing documentation
- Workspace editing contract tests

### Non-Goals

- Desktop IDE full implementation
- Terminal emulator
- Full LSP integration
- Multi-file semantic linking
- Package manager
- Git integration
- Advanced runtime replay
- Cloud workspace

### Added

- Added `playground/backend/workspace.py`: workspace scan, read, save, and
  path-safety helpers.
- Added `POST /api/workspace/list` (also serves workspace refresh).
- Added `POST /api/workspace/read`.
- Added `POST /api/workspace/save`.
- Added optional `source_context` field to the `/api/analyze` request
  (`workspace_root`, `relative_path`, `dirty`) — omitting it preserves the
  exact Phase 2 behavior.
- Added `source_context` (with a deterministic `artifact_id`) to the
  `/api/analyze` response when a workspace file was analyzed.
- Added `relative_path` stamping on diagnostics when `source_context` is
  present.
- Added best-effort per-file artifact persistence under
  `<workspace_root>/.reasonscript/artifacts/<artifact_id>/`, reusing the
  existing Phase 2 artifact file names.
- Added `WorkspaceExplorer` sidebar to the Playground frontend: open a
  workspace root, browse the file tree, select a `.rsn`/`.reason` file.
- Added file-aware Source Editor: selected-file header (filename, dirty
  indicator, read-only/missing/stale badges), Save action, and a
  file-bound Analyze action.
- Added per-file analyze result cache in the frontend so switching files
  restores that file's last analyze result.
- Added Phase 3 development documentation:
  `workspace_editing_foundation.md`, `file_operation_contract.md`,
  `editor_state_contract.md`, `per_file_artifact_contract.md`,
  `per_file_diagnostics_contract.md`.
- Added workspace contract tests under `tests/ide/`.

### Required File Operations

- `list_workspace_files` — `POST /api/workspace/list`
- `read_workspace_file` — `POST /api/workspace/read`
- `save_workspace_file` — `POST /api/workspace/save`
- `refresh_workspace` — re-invoke `POST /api/workspace/list`
- `select_workspace_file` — frontend-only state; no backend endpoint (the
  backend is stateless per-request)

### Source File Extensions

- `.rsn` as preferred ReasonScript source extension
- `.reason` as optional compatibility extension

### Analyze Request Extension

`POST /api/analyze` may include optional `source_context`:

```json
{
  "source": "model Test {}",
  "compiler_mode": "default",
  "source_context": {
    "workspace_root": "/path/to/project",
    "relative_path": "examples/test.rsn",
    "dirty": false
  }
}
```

### Artifact Identity

Per-file artifacts use a deterministic source-path hash:

```
.reasonscript/artifacts/<artifact_id>/
```

where `artifact_id = sha256(relative_path)[:16]`. Required artifact names
remain unchanged: `ast.json`, `semantic_ast.json`, `reason_ir.json`,
`execution_plan.json`, `simulation.json`, `knowledge.json`,
`diagnostics.json`, `validation.json`.

### Acceptance Criteria

- Workspace file tree can select ReasonScript source files.
- Selected file content loads into Source Editor.
- Dirty state is tracked.
- Selected file can be saved.
- Path traversal is rejected.
- Selected file can be analyzed through `/api/analyze`.
- Analyze result is bound to selected file.
- Runtime panels display selected file analyze result.
- Diagnostics are associated with selected file.
- Missing selected file does not crash the IDE.
- Artifact identity is deterministic per file.
- Temporary source analyze mode remains supported.

### Validation

```
python3 scripts/dev.py test ide
python3 scripts/dev.py test backend
python3 scripts/dev.py test smoke
npm run build (playground/frontend)
```

### Compatibility

- Parser behavior is unchanged.
- Runtime behavior is unchanged.
- Reason IR semantics are unchanged.
- ExecutionPlan semantics are unchanged.
- Simulation semantics are unchanged.
- Knowledge semantics are unchanged.
- `/api/analyze` remains backward compatible with the Phase 2 request
  shape.
- `source_context` is optional.
- Temporary source analyze mode remains supported.

---

## ReasonScript IDE Phase 2 - Playground-first IDE Runtime Integration - 2026-06-29

### Status

VALIDATED

### Summary

ReasonScript IDE Phase 2 has been completed as the official
Playground-first Runtime Integration layer.

The Playground IDE now treats `POST /api/analyze` as the primary contract
endpoint for Source -> Surface AST -> Semantic AST -> Reason IR ->
ExecutionPlan -> Simulation -> Knowledge -> Diagnostics inspection.

The analyze response now returns a deterministic payload containing pipeline
status, runtime artifacts, structured view data, diagnostics, and compiler
mode.

### Added

- Added stabilized `/api/analyze` response contract.
- Added fixed pipeline stage ids:
  - `source`
  - `surface_ast`
  - `semantic_ast`
  - `reason_ir`
  - `execution_plan`
  - `simulation`
  - `knowledge`
  - `diagnostics`
- Added fixed stage status values:
  - `success`
  - `warning`
  - `error`
  - `skipped`
  - `unavailable`
- Added artifact state handling.
- Added diagnostics-to-pipeline stage mapping.
- Added Pipeline Overview tab to the Playground frontend.
- Added shared analyze result state for runtime artifact display.
- Added structured display integration for ExecutionPlan, Simulation,
  Knowledge, Diagnostics, and Runtime IO.
- Added Desktop-compatible ViewModel status updates.
- Added Phase 2 development documentation.
- Added `/api/analyze` contract test.

### Fixed

- Stabilized missing artifact handling.
- Ensured missing artifacts render as empty, skipped, or unavailable states.
- Prevented missing artifacts from crashing the IDE.
- Normalized diagnostic severity to `error`, `warning`, or `info`.
- Classified unknown diagnostics under the `diagnostics` stage.

### Analyze API Contract

`POST /api/analyze` accepts:

```json
{
  "source": "module Test { calculation Value { result = 42 } }",
  "compiler_mode": "default"
}
```

The response contains:

```json
{
  "ok": true,
  "compiler_mode": "default",
  "pipeline": {
    "stages": []
  },
  "artifacts": {},
  "views": {},
  "diagnostics": []
}
```

Required pipeline stages:

- `source`
- `surface_ast`
- `semantic_ast`
- `reason_ir`
- `execution_plan`
- `simulation`
- `knowledge`
- `diagnostics`

Required artifact names:

- `ast.json`
- `semantic_ast.json`
- `reason_ir.json`
- `execution_plan.json`
- `simulation.json`
- `knowledge.json`
- `diagnostics.json`
- `validation.json`

Every diagnostic returned by `/api/analyze` includes `code`, `message`,
`severity`, `stage`, and `source_range`. Unknown diagnostics are classified
under the `diagnostics` stage.

### Validation

- `python3 scripts/dev.py test smoke`
- `python3 scripts/dev.py test backend`
- `python3 scripts/dev.py test ide`
- `npm run build` in `playground/frontend`
- `npm run build` in `apps/reasonscript-ide/ui`

All validation commands passed.

### Compatibility

- Parser behavior is unchanged.
- Runtime behavior is unchanged.
- Reason IR semantics are unchanged.
- ExecutionPlan semantics are unchanged.
- Simulation semantics are unchanged.
- Knowledge semantics are unchanged.
- Phase 2 only stabilizes Playground IDE runtime integration.

### Positioning

```text
Phase 1:
  Development Environment
  Status: VALIDATED

Phase 2:
  Playground-first IDE Runtime Integration
  Status: VALIDATED

Next:
  Phase 3 candidate selection
```

## ReasonScript Language Layer v0.6-D - 2026-06-29

### Added

- Added Human Surface top-level construct policy.
- Defined `model` as active preferred syntax.
- Defined `module` as active compatibility syntax.
- Reserved `world` for WorldModel / simulation-domain syntax.
- Reserved `system` for multi-model orchestration syntax.
- Reserved `component` for UI / SDK structural composition syntax.
- Added reserved top-level construct diagnostic policy.

### Fixed

- Clarified that reserved top-level constructs must not silently parse as `model` or `module`.
- Clarified that `source_kind` remains L1/L7 metadata unless a future specification defines distinct core semantics.
- Preserved module/model L3-L6 equivalence guarantees from v0.6-B.

### Validation

- model active preferred syntax policy verified.
- module active compatibility syntax policy verified.
- reserved construct diagnostics verified.
- module/model core non-regression verified.
- top-level construct projection policy verified.
- Playground frontend build verified.

## ReasonScript Language Layer v0.6-C - 2026-06-29

### Added

- Added L7 Developer Projection support for `source_kind`.
- Added Playground Summary View presentation for `model` and `module`.
- Displayed `model` as preferred Human Surface syntax.
- Displayed `module` as compatibility syntax.
- Displayed normalized ReasonGraph target for top-level constructs.
- Added Diagnostics View support for `diagnostics.json`.

### Fixed

- Clarified that source spelling differences are projection metadata, not Reason IR semantics.
- Prevented Developer Projection from implying different core semantics for `module` and `model`.

### Validation

- Source kind projection verified.
- model preferred syntax projection verified.
- module compatibility syntax projection verified.
- Diagnostics artifact consumption verified.
- L3-L6 non-regression verified.
- Playground frontend build verified.

## ReasonScript Language Layer v0.6-B - 2026-06-28

### Added

- Accepted `model Example { ... }` as a top-level Human Surface alias.
- Added `source_kind` to Surface AST to preserve original top-level spelling.
- Added module/model equivalence validation across Reason IR, ExecutionPlan,
  Simulation, and Knowledge.
- Added `diagnostics.json` to Playground pipeline artifact export.

### Fixed

- Clarified that Human Surface spelling must not affect Reason IR semantics.
- Strengthened CI/CD coverage for Language Layer artifact consistency.

### Validation

- Surface AST source_kind distinction verified.
- Reason IR equivalence verified.
- ExecutionPlan equivalence verified.
- Simulation and Knowledge equivalence verified.
- Playground artifact contract verified.

## reasonscript-language-surface/0.5 - 2026-06-28

ReasonScript Language Surface v0.5 feature freeze.

### Frozen Surface

- Module system, declarations, type system, expressions, and statements
- Literal, enum, optional, struct, nested struct, guard, OR, and range patterns
- Source -> Surface AST -> Semantic AST -> Reason IR -> ExecutionPlan ->
  Simulation -> Knowledge pipeline
- Pattern Identity, canonical path generation, and branch evidence propagation

### Fixed Interfaces

- `reasonscript-language-surface/0.5`
- `parser/0.5`
- `reasonscript-ast/0.5`
- `reason-ir/0.5`
- `execution-plan/0.5`

### Compatibility Policy

- `0.5.x` releases may include bug fixes, diagnostics, compiler optimizations,
  and performance improvements.
- Syntax, semantic meaning, IR schema, canonical path generation, and Pattern
  Identity are frozen for the v0.5 line.
- New language features are deferred to v0.6.

## reasonscript-semantic-language/0.2 - 2026-06-15

ReasonScript Semantic Language v0.2 Core freeze.

### Frozen Core

- SemanticUnit and the seven adopted SemanticUnit types
- SemanticRelation and the eight core relation types
- SCV-1 structural validation
- Reasoning Space and SemanticPlan
- deterministic SemanticSimulation and SimulationResult
- validated Knowledge emergence with complete evidence

### Guarantees

- deterministic reasoning for identical graph, plan, and constraints
- SCV-1 enforcement throughout the reasoning pipeline
- immutable Reasoning Space during simulation
- trace, evidence, and confidence preservation
- reproducible SimulationResult and Knowledge JSON

### Out of Scope

- SCV-2 through SCV-5
- Knowledge repositories, persistence, retrieval, and re-reasoning
- MemorySpace, WorldModel, natural language parsing, and external execution

## reasonscript-language-surface/0.1 - 2026-06-14

ReasonScript Language Surface v0.1 release.

### Released

- Deterministic Source -> Surface AST -> Semantic AST -> Reason IR ->
  ExecutionPlan pipeline
- Module namespaces, imports, aliases, visibility, and qualified names
- Declarations, relations, expressions, patterns, statements, and Calculations
- Primitive and Reason State type annotations as validation contracts
- Canonical `node_type` serialization and round-trip compatibility
- Fixed AST, expression, pattern, statement, Calculation, type, and namespace
  validation families

### Fixed Interfaces

- `reasonscript-language-surface/0.1`
- `reasonscript-ast/0.1`
- `parser/0.1`
- `compiler/0.1`
- `reason-ir/0.1`
- `execution-plan/0.1`
- `reasonscript-calculation-semantics/0.1`

## 0.1.0-alpha - 2026-06-13

First integrated ReasonScript Platform alpha release.

### Added

- State-first layered Hybrid Runtime and transaction model
- Versioned `reason-ir/0.1` JSON ABI
- Common DTO declarations for Rust, Python, TypeScript, Go, and Java
- Five-layer platform conformance framework
- Versioned `reasonscript-ast/0.1` semantic AST ABI
- Deterministic `parser/0.1` Source-to-AST contract
- Deterministic `compiler/0.1` AST-to-Reason-IR contract
- End-to-end Source -> AST -> Reason IR -> Runtime validation

### Fixed Interfaces

- `reason-ir/0.1`
- `reasonscript-ast/0.1`
- `parser/0.1`
- `compiler/0.1`
- `transaction/0.1`
- `common-dto/0.1`
- `conformance-framework/0.1`

### Known Limitations

- The user-facing syntax remains experimental.
- Macros, language server, formatter, optimizer, distributed Runtime,
  persistence, and event sourcing are not included.
- Go conformance was not executed in the release environment because the Go
  toolchain was unavailable.
- Java DTO declarations compile, but a Java JSON codec adapter is not included.
- Full five-language SDK compatibility certification is not granted.
# Install Distribution Completeness v1.0

## Added

- Added the Playground backend and complete runtime import closure to the required distribution.
- Added repository-independent installed CLI and generated-project E2E validation.
- Added complete component inventory, entry-point integrity records, and project-name normalization.

## Fixed

- Fixed installed `reason check` failing with `ModuleNotFoundError: playground`.
- Fixed install validation accepting incomplete or repository-dependent distributions.
- Fixed relative source and artifact paths resolving against the installed distribution root.

- DynamicClusterRuntime Integration v1.0: registered Vision and Geometry adapters
  now share a versioned task/output contract, deterministic workload scheduler,
  canonical worker trace, and explicit resource/uncertainty outcomes. The
  `reason cluster dynamic runtime` command is available alongside the Visual alias.
