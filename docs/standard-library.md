# ReasonScript standard library

Standard-library calls are namespaced and validated before native execution.
This page is a practical index; exact Tensor signatures are available from
`reason tensor-manifest --json` and the frozen baseline in
`contracts/tensor_function_manifest.json`.

## Runtime

| Call | Purpose |
| --- | --- |
| `runtime.input()` | Read the configured runtime input. |
| `runtime.print(value)` | Emit a value through the runtime output channel. |
| `runtime.search(...)` | Execute deterministic reasoning search. |
| `runtime.simulate(...)` | Simulate a reasoning model. |
| `runtime.predict(...)` | Produce a deterministic prediction. |
| `runtime.plan(...)` | Construct an execution plan. |

The reasoning calls operate on typed `Goal`, `State`, `Constraint`,
`ReasonGraph`, and `ExecutionPlan` bindings.

## Evidence-bound graph summaries

`graph.summarize(units, trusted, entities, start, goal, depth, work_budget)` returns
`GraphSummary { status, dependencies, proof_path, admitted, resource_limit, work }`
through the native Rust runtime. It computes exact bounded-walk status and the
unknown-dependency union, with one shortest verified witness, without enumerating
all walks. Evidence remains bound to the unit's complete proposition and revision.
Work exhaustion discards partial conclusions. See [large graph inference](guides/large-inference.md)
for record fields, ordering, resource limits, and reproducible stress measurements.

## Tensor

Tensor dtypes are `bool`, `i32`, `i64`, `f32`, and `f64`; the default backend is
CPU. Major function groups are:

| Group | Functions |
| --- | --- |
| Creation | `create`, `zeros`, `ones`, `full` |
| Random | `random_uniform`, `random_normal`, `random_bernoulli`, `random_permutation` |
| Inspection | `shape`, `rank`, `size`, `dtype`, `dimension` |
| Shape/indexing | `reshape`, `flatten`, `transpose`, `squeeze`, `unsqueeze`, `concat`, `stack`, `slice`, `narrow`, `gather` |
| Binary math | `add`, `subtract`, `multiply`, `divide`, `power`, `maximum`, `minimum` |
| Comparison | `equal`, `not_equal`, `greater`, `greater_equal`, `less`, `less_equal` |
| Elementwise | `negate`, `abs`, `exp`, `log`, `sqrt`, `relu` |
| Reduction | `sum`, `mean`, `min`, `max`, `argmax`, `argmin` |
| Linear algebra | `dot`, `matmul`, `norm`, `linear` |
| Neural network | `softmax`, `conv2d`, `max_pool2d`, `avg_pool2d` |
| Autograd | `parameter`, `detach`, `requires_grad`, `grad` |
| Conversion/I/O | `cast`, `to_array`, `scalar`, `load`, `save` |

Example:

```reason
calculation Average -> float {
  let values = tensor.create([1.0, 2.0, 3.0], "f64")
  let mean = tensor.mean(values)
  result = tensor.scalar(mean)
}
```

Tensor file paths are relative to the source resource root. `tensor.load`
requires read capability; `tensor.save` requires write capability. Absolute and
root-escaping paths are rejected.

Set `REASONSCRIPT_TENSOR_SAVE_F16=1` to store f32 tensors as little-endian
binary16 in `.rstensor` files. The optional `reasonscript-tensor-file/f16-1.0`
profile retains shape and checksum. Loading restores f32 values with the
rounding incurred at save time. Values that round to infinity fail before
the destination is replaced. Other dtypes keep their original encoding.
Use the default format for full-precision checkpoints and older readers.

### Experimental GPU computation

Build the native host with the optional GPU feature. From the repository root, run

```sh
cargo build --release --manifest-path ReasonRuntime/Cargo.toml -p reasonscript-computation-runtime-cli --features gpu
export REASONSCRIPT_RUNTIME_HOST="$PWD/ReasonRuntime/target/release/reason-runtime-host"
./reason run benchmarks/gpu_tensor.rsn --device gpu --json
./reason run benchmarks/gpu_tensor.rsn --device auto --json
```

Both examples return 31060. Check `runtime_result.runtime_metrics.gpu` for
the selected adapter, dispatches, uploads, Tensor readbacks and peak resident
bytes. Forced GPU execution uses four logical operations, three dispatches,
two uploads and one Tensor readback. Automatic mode selects CPU for all four
small operations.

The host accelerates same-shape `f32` pairs for `add`, `subtract` and `multiply`,
rank-2 `f32` pairs for `matmul`, and `sum` and `mean` on `f32` inputs of rank
up to eight. Reductions support all axes, individual axes, lists of axes,
negative indices and `keep_dims`. GPU arithmetic uses f32, including the
parallel reduction tree. The result of `mean` is widened to the usual `f64`
type. For decisions sensitive to rounding, cancellation or intermediate
overflow, use CPU execution. General broadcasting runs on CPU.

For inference, run `./reason run benchmarks/gpu_linear.rsn --device gpu --json`.
The f32 path supports `relu`, `softmax` along any valid axis (default `-1`),
and `linear(input, weight, bias)` with shapes [M,K] and [K,N]. Bias is optional.
A scalar, [N], [1,N], [M,1] or [M,N] bias can be added without expanding it.
The same layouts work with explicit matrix-plus-bias `add`. Softmax subtracts
the maximum of each slice before exponentiation.

Adjacent `linear` with bias followed by `relu`, or `matmul` followed by bias
`add` and `relu`, can execute in a single dispatch. Intermediate handles are
still readable. Check `linear_relu_fusions` in GPU metrics. The inference
example uses one fused dispatch followed by one Softmax dispatch.
Compare two GPU builds with
`python3 benchmarks/gpu_nn.py /path/to/earlier-host`. The benchmark reports
CLI wall times including input and output files, full tensor differences and
the maximum deviation of Softmax row sums from one.

For image tensors, run `./reason run benchmarks/gpu_spatial.rsn --device gpu --json`.
The f32 kernels support NCHW `conv2d` with OIHW weights, optional [C_out]
bias, groups, stride, padding and dilation. A following `relu` in the same
batch can share the convolution dispatch, including bias addition. The
pre-activation remains readable. Check `conv_relu_fusions` in GPU metrics.
`max_pool2d` ignores padding and `avg_pool2d` honors `count_include_pad`.
`transpose` swaps two axes, including negative axes, at any supported rank.
Run `python3 benchmarks/gpu_spatial.py /path/to/phase4-host` to compare
CLI wall times and check all outputs against both hosts' reference results
(Phase 4 with GPU enabled and the current CPU path).

The tiled Conv2D path shares an 18×18 input patch across a 16×16 output
tile and four output channels. It supports 3×3 filters, unit stride and
dilation, one group, output height and width of at least eight, and a
multiple of four output channels. Other supported shapes and oversized
tile grids use the general GPU kernel. Check `tiled_convolutions` to see
how often the tiled path ran.

Run `./reason run benchmarks/gpu_training.rsn --device gpu --json` for a
five-step training example. For a resident scalar loss, `tensor.grad` can
run a reverse pass in one GPU submission. Supported f32 paths include
Conv2D, pooling, Transpose, reshape, flatten, Linear, MatMul, Softmax,
ReLU, log, negate, add, subtract, multiply, sum and mean. Use
`tensor.mean(tensor.multiply(error, error))` for mean squared error.
An unsupported operation on the loss path, a disconnected target or a
reverse graph that exceeds the device budget selects the CPU backward
pass. The runtime releases saved activations when no live Tensor needs
their graph.

For equal-shaped f32 parameters and resident f32 gradients, use
`let step = optimizer.sgd(w, gradients[0], 0.01)` followed by
`w = tensor.parameter(tensor.cast(step, "f32"))`. SGD computes in f32
and exposes the usual f64 result type, so the cast can reuse the buffer.
Momentum, Adam and AdamW use the same storage convention. Start velocity
and moments with equal-shaped f32 zeros. Compute the parameter update
using the previous state, then update the state with `momentum_velocity`
or `adam_moment1` and `adam_moment2`. Keep these assignments immediately
after `tensor.grad`, before casts, CPU consumers or control flow, to share
one GPU submission. See [the AdamW example](../benchmarks/gpu_adam.rsn).
Check `backward_passes`, `optimizer_steps` and `backward_update_batches`
for reverse passes, parameter updates and combined submissions.
`readbacks` counts Tensor transfers. Batch status checks still synchronize
with the host.

Two common loss expressions fuse within a batch.

- For MSE, subtract two equal-shaped f32 tensors, multiply the residual
  by itself and take the mean over all elements. The first reduction
  stage runs with subtraction and squaring. See `mse_fusions`.
- For cross-entropy, use last-axis Softmax, log, multiplication by dense
  labels of the same shape and a last-axis sum. These four steps share a
  dispatch. Negate the row sums and take their mean for the batch loss.
  Fused log probabilities use shifted logits to stay finite when the
  corresponding probability rounds to zero. See `cross_entropy_fusions`.

Set `REASONSCRIPT_GPU_MIXED=1` for native f16 arithmetic in
MatMul, Linear and Conv2D, including their reverse products, on devices
with `SHADER_F16`. Accumulation, master weights, optimizer state and
reductions stay FP32. Public Tensor dtypes are unchanged. Check
`native_fp16`. Other devices retain packed binary16 inputs with FP32
arithmetic and report `fp16_packs`. Small values can round to zero and
products can overflow the FP16 range. FP32 remains the default.

On Apple M-series Metal adapters, mixed precision selects a kernel from
the shape and work size. Standalone matrix products and adjoints use SIMD
groups for M and N divisible by 32 and at least 64, K divisible by eight
and M×N×K at least 128³. Smaller or irregular products use register or
shared-memory tiles. Set `REASONSCRIPT_GPU_SIMD=0` to disable SIMD or
`REASONSCRIPT_GPU_SIMD=1` to allow aligned smaller tiles and FP32 matrix
products. Alignment, dispatch limits and device support still apply.

For ungrouped mixed-precision Conv2D, the SIMD forward path treats the
weights as a matrix with one row per output channel. It requires the
output channel count and output plane area to be multiples of 32 and
the flattened input patch length to be a multiple of eight. Automatic
selection requires at least 128 output positions per plane and 32
elements per patch. A 1×1 unit-stride convolution without padding uses
the input directly. Other eligible shapes use implicit GEMM. Each SIMD
group constructs an eight-row strip in local memory without allocating
a full patch matrix. The input and weight gradients use FP32 SIMD
matrices when the input channels and input plane area are also divisible
by 32. The weight gradient can read a saved FP16 activation directly.
The upstream gradient stays FP32. For a 3×3 kernel with unit stride,
unit dilation and one pixel of padding, the forward kernel specializes
the patch indexing. With `REASONSCRIPT_GPU_ACTIVATIONS_F16=1` and width
divisible by eight, eligible 3×3 weight gradients also load neighboring
half activations together and transpose the strip during the SIMD load.
The timestamp profile calls this kernel `simd_dw_half_3x3`. Inspect `conv_3x3`, `simd_conv_gradients` and
`conv_half_gradients`. Unsupported shapes retain the WGSL kernels.

Set `REASONSCRIPT_GPU_AUTOTUNE=1` for repeated convolutions. On first
use of each eligible implicit or gradient shape the runtime benchmarks
16×16 and 32×32 tiles on separate buffers. It compares three GPU
timestamp samples per candidate after warm-up in one submission, adding
one synchronization per shape. The device retains up to 64 choices.
Set `REASONSCRIPT_GPU_TUNE_DIR` to an absolute writable directory to
reuse them across processes. The cache contains dimensions and tile
indices keyed by adapter and kernel source. Missing or invalid records
trigger fresh measurements. Without a writable directory, choices
remain in memory. Check `autotune_disk_hits` for cross-process reuse.
The default is 32×32, also used when probes need more than 32 MiB or
the smaller tile exceeds dispatch limits. Check `autotune_shapes` and
`conv_tiles_16`.
SIMD uses FP16 inputs with FP32 accumulation, so rounding can differ
from scalar half multiplication. Measure with
`python3 benchmarks/gpu_conv_simd.py /path/to/phase12-host`.

The runtime caches conversions of immutable, in-range uploads used by
mixed SIMD operations, up to 32 MiB. Dropping the last source handle
releases its conversion. Computed weights and speculative updates bypass
the cache. Inspect `pack_cache_hits`, `pack_cache_bytes` and `fp16_packs`.
Use `REASONSCRIPT_GPU_PACK_CACHE=0` to disable conversion caching.

With native mixed precision, set `REASONSCRIPT_GPU_ACTIVATIONS_F16=1`
to store ReLU, MaxPool2D and AvgPool2D outputs in binary16 on the GPU.
This opt-in path can change rounding, fusion and overflow behavior.
Compatible consumers read packed values directly. Other kernels widen
their operands in GPU scratch space. Reading the tensor returns its
rounded values. `activation_saved_bytes` is the cumulative reduction
in output allocations, not a peak measurement.

Native FP16 training scales the loss gradient by 1024 initially and
unscales requested gradients before an optimizer can consume them. The
scale doubles after 32 successful passes, up to 32768. A non-finite
backward result halves the scale and retries from the original inputs
and state. Persistent failures at 1/256, forward errors and optimizer
errors propagate as diagnostics. See `loss_scale`, `scale_growths` and
`scale_retries`.

For resident mini-batches, load a dataset once with `tensor.load` before
the loop. Use `tensor.narrow(samples, 0, start, length)` for an in-bounds
contiguous range or `tensor.gather(samples, ids, 0)` with i32 or i64
indices for reordered rows. Repeat with the same range or ids for labels.
File decoding and index validation run on the CPU. The first GPU selection
uploads the dataset, and subsequent batches read its resident buffer.
This path supports untracked f32 datasets. Automatic placement selects it
from 65,536 dataset elements or for resident inputs. See `loader_batches`
and [the mini-batch example](../benchmarks/gpu_loader.rsn).
With native mixed precision, `REASONSCRIPT_GPU_STORAGE_F16=1` stores
host-backed f32 datasets in packed binary16 on first row selection.
Rows expand to f32 during selection. Existing full-precision GPU inputs
keep their storage. The host copy stays unchanged. Check
`fp16_storage_bytes` for the current packed allocation including padding.

The GPU keeps up to 16 execution plans. Graph uniforms, scratch buffers,
private binding storage and the idle buffer pool share one 64 MiB
budget. Set `REASONSCRIPT_GPU_CACHE_MIB` to an integer from 0 to 256
before starting the worker. Zero disables retention and compiled replay.
Inspect `cache_total_bytes`, `cache_budget_bytes` and `memory_evictions`.
As live storage grows the runtime reclaims idle buffers and retires old
plans. These counters cover managed buffers and exclude Metal driver
allocations. Plans on one queue share same-size
scratch buffers across replays. Each plan keeps distinct simultaneous
slots, and `graph_bytes` counts each retained allocation once. Matching batches reuse pipelines,
dispatch geometry, logical binding slots and uniform buffers. Replay binds
current tensors, updates changed uniforms and combines dispatches into a
single compute pass outside profiling. See `graph_captures`, `graph_replays`,
`graph_bytes` and `merged_passes` (pass boundaries removed).
Set `REASONSCRIPT_GPU_GRAPH=0` to disable reuse.

The graph planner computes first definitions and last uses across each
recorded batch. It shares equal-sized allocations between disjoint
intervals, reserving inputs, observable results and saved tensors. Fusion
boundaries keep all operands of a dispatch live together.
`planned_reuse_bytes` counts cumulative bytes reassigned by the planner.

For WGSL matrix products with both output dimensions at least 32
and divisible by four, FP32 and native mixed precision use a 4×4 register
tile per invocation. Other shapes use the guarded shared-memory kernel.
Reverse matrix products read transposed operands directly. The reverse
tape reuses expired temporary buffers with matching sizes. Check
`reverse_reuses` and `peak_resident_bytes` for temporary reuse and peak
live tensor storage. The peak excludes pooled storage and graph caches.

The VM queues forward, reverse and update work in dependency order. It
can overlap subsequent loop bookkeeping and recording with submitted
work, draining at bounded intervals and before host access.
In native mixed precision the GPU checks status flags and adjusts the
scale on the queue. Check `scale_decisions`. Mixed mode keeps up to four steps
for recovery. An overflow retries the
failed reverse pass and replays dependent speculative work in order.
Private workspaces return to the pool after encoding. The next backward
pass also releases saved activations whose last VM reference has expired. A retry
reconstructs them from the recorded operations and live dependencies.
`recovery_released_bytes` counts these releases cumulatively. Disable
pipelining to further reduce retention.
Check `pipelined_steps`, `async_submissions` and `synchronizations`.
Set `REASONSCRIPT_GPU_PIPELINE=0` to wait at step boundaries while
retaining asynchronous forward submission. Profiling or
`REASONSCRIPT_GPU_ASYNC=0` uses synchronous submission.

Run `python3 benchmarks/gpu_execution.py /path/to/phase12-host --ablation`
to compare training and isolate graph reuse, asynchronous execution and
step pipelining. Add `--width 256 --batch 256 --storage` to exercise
SIMD-group training and the optional packed dataset path. Use `python3 benchmarks/gpu_matmul.py /path/to/phase12-host`
for 512×512 GPU dispatch timings and elementwise accuracy comparisons.

Set `REASONSCRIPT_GPU_TIMING=1` to record GPU timestamp pairs around
individual compute passes. Each pass dispatches one kernel. In
`runtime_result.runtime_metrics.gpu`, `kernel_ns` groups nanosecond
samples by kernel and `timing_dropped` counts missing or invalid pairs.
`kernel_ns` is null when disabled or unsupported. Use untimed runs for
wall-clock comparisons. On Unix GPU hosts with timestamps, `gpu.profile`
reports VM elapsed time (`wall_ns`), VM thread CPU time (`cpu_thread_ns`),
the sum of valid kernel samples (`gpu_compute_ns`) and explicit GPU waits
(`gpu_wait_ns`). These intervals can overlap. CPU time excludes worker
threads and GPU timestamps exclude transfers. Timing separates dispatches
into passes and can change execution cost. Run
`python3 benchmarks/gpu_optimizers.py /path/to/phase6-host` to compare
both precision modes with an earlier host and CPU reference, with
profiling in separate runs.

Automatic placement keeps supported operations on GPU for resident inputs.
For host inputs, standalone ReLU stays on CPU. Addition, subtraction, multiplication,
Softmax and reductions use GPU at 65,536 elements or more. Matrix products
and Linear use GPU with at least 1,024³ multiply-adds and at least 16
output rows and columns. Convolution uses GPU from 262,144 multiply-adds
based on output size and kernel size per group. Pooling and transpose use
GPU from 65,536 input elements. These are initial
heuristics. The adapter is initialized on demand. If unavailable, or if a
dispatch would exceed the workgroup limit or the per-VM 512 MiB resident
Tensor budget, automatic mode uses the CPU. Forced mode reports
`RT-GPU-001` for initialization failures and `RT-GPU-002` for resource
limits or readback failures.

Input buffers are cached by handle. GPU results remain on device until
a CPU consumer needs their values. Inspection of shape, rank, size and
dtype avoids readback. Buffers follow handle, command and gradient tape
lifetimes. After the last reference is released, the device can reuse
same-size Tensor storage. The pool retains up to 64 buffers within the
shared cache budget and the 512 MiB residency budget. Inspect `buffer_pool_hits`,
`buffer_pool_misses` and `pooled_bytes` for reuse, allocations and idle
storage. Live Tensor bytes are reported separately.

Consecutive simple Tensor assignments can share a batch of up to 32 logical
operations. The VM submits pending work before CPU consumers, side effects
and control flow. Each batch checks the first non-finite index per logical
operation in program order for `TSF-010`. Adjacent dependent pairs of `add`
and `multiply` can share one dispatch while preserving both outputs.
Large reductions may require multiple dispatches in the same batch.

In GPU metrics, `operations` counts logical operations, `fused_pairs` counts
merged pairs, `reductions` counts GPU reductions and `dispatches` counts
kernel launches. `synchronizations` counts one status wait per batch plus
one wait per Tensor readback. To measure end-to-end performance and compare
saved outputs against a GPU host from before batching, run
`python3 benchmarks/gpu_batch.py /path/to/earlier-host`.

To compare a saved earlier GPU host against the current release build, run
`python3 benchmarks/gpu_residency.py /path/to/earlier-host`. Add `--constant`
to measure a 13-operation chain without random input generation. The script
checks all saved f32 values and reports median CLI wall time including I/O.

Compare the existing CPU kernels with synchronized GPU operations using

```sh
cargo run --release --manifest-path ReasonRuntime/Cargo.toml -p reasonscript-tensor-gpu --example compare
```

The benchmark reports initialization separately, then the median of seven
warm runs including GPU conversion and transfers. Errors use the CPU f64
result for the same f32 inputs. `f32_match` counts matches after rounding
the reference to f32. Times exclude CLI startup and VM bookkeeping.

## Optimizer

Optimizer updates are pure functions that return a new, untracked Tensor. The
caller owns the state Tensor and positive integer step counter.

```text
optimizer.training_stream(current_path, next_path) -> Tensor
optimizer.training_batch_norm(images, gamma, beta, epsilon) -> Tensor
optimizer.training_dropout(images, seed, stream, probability) -> Tensor
optimizer.training_image(images, seed, stream, flip_probability, padding, mean, stddev) -> Tensor
optimizer.running_stats(images, previous, decay) -> Tensor
optimizer.inference_batch_norm(images, stats, gamma, beta, epsilon) -> Tensor
optimizer.fold_batch_norm(weights, stats, gamma, beta, bias, epsilon) -> Tensor[]
optimizer.learning_rate(completed, milestones, rates) -> float
optimizer.save_best(packet, path, score, previous_best) -> float
optimizer.training_shuffle(size, seed, stream) -> Tensor
optimizer.training_uniform(size, seed, stream) -> Tensor
optimizer.training_augment(images, seed, stream, flip_probability, noise) -> Tensor
optimizer.training_checkpoint(states, completed_step, metadata, order) -> Tensor
optimizer.training_restore(packet) -> Tensor[]
optimizer.training_keep(states, completed_step, metadata, order) -> int
optimizer.training_resume() -> Tensor[]
optimizer.adamw_checkpoint([weight, m, v, ...], completed_step) -> Tensor
optimizer.adamw_restore(packet) -> Tensor[]
optimizer.train_conv_adamw(samples, targets, parameter, steps, lr, beta1, beta2, eps, decay) -> Tensor
optimizer.train_mse_sgd(samples, targets, parameter, steps, lr) -> Tensor
optimizer.microbatch_size(samples, targets, parameter) -> int
optimizer.accumulate(total, grad, weight)
optimizer.sgd(param, grad, lr)
optimizer.momentum_velocity(grad, velocity, momentum)
optimizer.momentum(param, grad, velocity, lr, momentum)
optimizer.adam_moment1(grad, m, beta1)
optimizer.adam_moment2(grad, v, beta2)
optimizer.adam(param, grad, m, v, step, lr, beta1, beta2, eps)
optimizer.adamw(param, grad, m, v, step, lr, beta1, beta2, eps, weight_decay)
```

All arguments are positional. There is no mutable optimizer-handle API.

Use `optimizer.train_conv_adamw` for full-batch convolutional regression.
It takes nonempty f32 samples [B,C,H,W], targets [B,O,H,W] and initial
weights [O,C,K,K]. K is 1 or 3. Each step computes a bias-free, unit-stride
convolution with same padding, ReLU, the mean squared error gradient and
AdamW. Moments start at zero on every call. Steps range from 1 to 256
with B×O×H×W×C×K²×steps at most 2³². Each beta is in [0,1), and epsilon
must be positive. The returned f32 weights are independent of the inputs.

On GPU, the host encodes all steps in a single command buffer. The queue
executes the graph without intermediate host reads. Mixed mode uses FP32
master weights and moments. Native mixed mode halves the loss scale on
gradient overflow and doubles it every 32 successful steps up to 32768.
An overflow blocks the failed update and all later updates in that
submission. The runtime resumes at the failed step with the saved moments.
Non-finite forward values or updates and overflow at the minimum scale
fail the call. Inspect `cnn_steps`, `cnn_submissions` and `scale_retries`.
See [the example](../benchmarks/gpu_cnn.rsn) and compare with
`python3 benchmarks/gpu_cnn.py /path/to/phase12-host`.

### Training a multilayer CNN and resuming AdamW

Compose supported tensor operations directly in the loop. Keep the loss,
`tensor.grad(loss, [a,b,...])` and the optimizer calls together. The GPU
records the convolutional forward graph, reverse pass and updates as a
single batch per step. Depth and branches follow the tensor dependencies.
See [a residual CNN with pooling](../benchmarks/gpu_multilayer.rsn).
With `--device gpu`, use a single loop
body as in the example and increment the integer step by one up to a
literal or an invariant local integer bound. The runtime compiles segments of up to 256 iterations
(up to 128 GPU commands per iteration), alternating weights and moments
between two buffer sets. A batch shape change or a new epoch stream starts
another submission, including a single short batch at the end of an epoch. Use constant AdamW hyperparameters,
update both moments in parameter order and wrap each new FP32 weight
with `tensor.parameter`. Inspect `compiled_runs`, `compiled_steps`,
`compiled_fallbacks` and `tensor_handles_created`. Tracing, branches within
the loop, host reads or observing intermediate activations after the loop
can keep execution in the VM. Set `REASONSCRIPT_GPU_COMPILE=0` to force
that path.

To vary batches inside a compiled loop, select rows
along axis zero. Use separate assignments for sampling and slicing.
For example, with ten input and label rows and a one-based step, use

```rsn
let order = optimizer.training_shuffle(10,157,step)
let ids = tensor.narrow(order,0,((step-1)%5)*2,2)
let batch = tensor.gather(samples,ids,0)
let target = tensor.gather(labels,ids,0)
let views = optimizer.training_augment(batch,221,step,0.5,0.03)
```

This draws a fresh permutation each step, so the same row can occur
in successive batches. For a sequential pass, slice the samples and
labels directly at the same offset. Start and length can use integer
constants, invariant integers, the step, `+`, `-`, `*`, `%` and `math.min`.
The compiler checks each window before submission. For
`training_shuffle`, `training_uniform` and `training_augment` inside the
loop, use the step or an integer arithmetic expression as the stream.
Resume at the next step with the same dataset and seeds.
See the [dynamic loader](../benchmarks/gpu_dynamic.rsn).

For one permutation per epoch, use the zero-based first step of the epoch
as its stream. With 3,823 examples, 59 batches of 64 and a final batch of
47 cover every example exactly once.

```rsn
let order = optimizer.training_shuffle(3823,157,(step-1)-((step-1)%60))
let ids = tensor.narrow(order,0,((step-1)%60)*64,math.min(64,3823-((step-1)%60)*64))
```

To train the [four-layer CNN](../benchmarks/gpu_epochs.rsn), download
[UCI Optdigits by Alpaydin and Kaynak](https://archive.ics.uci.edu/dataset/80/optical+recognition+of+handwritten+digits)
and keep the original ZIP. With NumPy installed, run
`python3 benchmarks/gpu_epochs.py /path/to/phase17-host /path/to/digits.zip`.
The benchmark uses the supplied training and test split, reports held-out
mean squared error and correct classifications, and checks the checkpoint
and scores after each epoch.

For classification, see the [five-layer MNIST CNN](../benchmarks/gpu_mnist.rsn).
For logits and labels shaped `[batch, classes, 1, 1]`, use the following loss.

```rsn
let probs = tensor.softmax(logits,1)
let logs = tensor.log(probs)
let terms = tensor.multiply(logs,targets)
let sums = tensor.sum(terms,[1,2,3])
let nll = tensor.negate(sums)
let loss = tensor.mean(nll)
```

The compiled loop can combine the backward operations for up to 256
contiguous classes when the intermediate gradients are private. Inspect
`cross_entropy_fusions` and `cross_entropy_backward_fusions`.
To check convergence, download the [Keras MNIST archive](https://storage.googleapis.com/tensorflow/tf-keras-datasets/mnist.npz).
With NumPy installed, run
`python3 benchmarks/gpu_mnist.py /path/to/phase18-host /path/to/mnist.npz --copies`.
The benchmark removes two border pixels on each side, averages 2×2 blocks
and trains on all 60,000 images in order at 12×12. It checks the AdamW
checkpoint after each epoch and compares [FP32 inference](../benchmarks/gpu_mnist_eval.rsn)
on all 10,000 test images with an independent NumPy FP64 forward pass.
Only resident training requests including loads and checkpoint writes are timed.

On a resident worker, repeat the same shapes, operations, segment length,
sampling parameters and offsets to reuse the schedule. Each plan retains
one schedule with up to 1 MiB of step uniforms within the graph budget.
When only the starting AdamW step changes, compatible schedules refresh
the correction tables in place (`schedule_rebases`). A sampler advancing
with the step still requires the same starting step.
If the budget permits, the runtime reuses bind groups with private storage.
It skips input copies for identical live dataset buffers and for unchanged
weights and moments returned by an even-length segment using the same bindings.
The VM receives a separate snapshot at each boundary. Loading new tensors,
even with identical shapes, refreshes the corresponding storage.
Check `compiled_copy_bytes` for explicit input and output buffer copies and
`dataset_reuse_bytes` and `state_reuse_bytes` for avoided copies. Set
`REASONSCRIPT_GPU_RESIDENT_REUSE=0` to force input copies.
For a repeated request on the same GPU worker, loading an unchanged
FP32 tensor file in `native-fast` mode can reuse a graph input directly.
The loader validates the file and its payload checksum on every request.
The verified content, element count and device storage precision must match.
Only immutable dataset inputs to row selection qualify. A live reader
prevents a subsequent request from overwriting its data. Graph eviction
also retires the dataset entry. The runtime conservatively charges live
views against the resident limit. Inspect `dataset_view_hits` and
`dataset_view_bytes` for avoided uploads. Use
`REASONSCRIPT_GPU_DATASET_CACHE=0` to disable cross-request sharing.

To compare full-resolution classifiers, use the Keras MNIST archive above
and the [CIFAR-10 binary archive](https://www.cs.toronto.edu/~kriz/cifar-10-binary.tar.gz).
With NumPy installed, run
`python3 benchmarks/gpu_images.py /path/to/phase19-host /path/to/mnist.npz /path/to/cifar-10-binary.tar.gz`.
This benchmark times repeated 25-step requests in both precisions, then
continues mixed-precision training in 2,500-image shards. Every shard
restores the preceding AdamW checkpoint, except for the initial shard.
Epoch checks compare the saved state, test logits and an FP64 reference.
Use `REASONSCRIPT_GPU_BIND_CACHE=0` to disable binding reuse alone.
Inspect `compiled_cache_hits`, `bind_groups_created` and
`bind_groups_reused`. Unix hosts report thread CPU time spent preparing
the schedule and bindings in `compiled_prepare_ns` and encoding copies
and dispatches in `compiled_encode_ns`. Both exclude IR recognition and
GPU waits. Checkpoint creation stages resident weights and moments in
a single readback for transfers up to 64 MiB.
Set `REASONSCRIPT_GPU_SCHEDULE_CACHE=0` to measure preparation without
schedule reuse. Compare runs with
`python3 benchmarks/gpu_schedule.py /path/to/phase16-host`.

Set `REASONSCRIPT_GPU_FUSE_DW=1` to combine eligible private convolution
weight gradients with AdamW and moment updates on devices supporting ten
storage bindings. Check `conv_adamw_fusions`. SIMD and shared gradients
retain separate passes. The fused kernel separately rounds the variance
used for the update and the variance stored for the next step. Rounding
can still depend on the device and compiler. Keep this setting
fixed across checkpoint and resume for reproducibility. Compare against
a saved host with `python3 benchmarks/gpu_compiled.py /path/to/phase15-host`.

For VM-controlled loops, host reads, unsupported operators and control
flow can split a graph. Tensor and device memory limits still apply.
Inspect `joined_training_graphs`, `graph_replays` and `optimizer_steps`.
The default asynchronous path submits up to four joined steps together
in FP32 and two in mixed precision. Each step keeps its own Adam correction,
loader offsets and overflow flags. Status is mapped once per submission.
Inspect `multi_step_submissions` and `async_submissions`. Set
`REASONSCRIPT_GPU_STEPS=1` for individual submission or select 2 through 8
for the FP32 group size. Mixed mode caps the group at two. Profiling,
synchronous execution and disabled pipelining bypass grouping.

At a completed step, save each weight followed by its updated first and
second moments, in a fixed order. Give the program write access.

```rsn
let packet = optimizer.adamw_checkpoint([a,ma,va,b,mb,vb],step)
tensor.save(packet,"cnn.rstensor",true)
```

Use read access to restore before the next forward pass.

```rsn
let saved = optimizer.adamw_restore(tensor.load("cnn.rstensor"))
let step = tensor.scalar(saved[0]) + 1
let a = tensor.parameter(saved[1])
let ma = saved[2]
let va = saved[3]
let b = tensor.parameter(saved[4])
let mb = saved[5]
let vb = saved[6]
```

The checksummed f64 packet stores shapes, floating dtypes, values, the
positive completed step (up to 2147483647), loss scale and growth counter.
All three tensors per group must have equal shapes and the variance must
be nonnegative. A malformed packet raises `OPT-006`. Restore also sets the
active mixed GPU scale. For reproducibility, supply the same architecture,
precision, hyperparameters, random seeds and data order. The packet omits
the data cursor and RNG state. Run `python3 benchmarks/gpu_resume.py
/path/to/phase13-host` to compare uninterrupted and resumed training.

### Resuming a shuffled training loop

Use [the GPU loader example](../benchmarks/gpu_sampling.rsn) to generate
an i32 permutation for `tensor.gather`, uniform f32 samples in [0, 1)
and augmented f32 NCHW images. Augmentation flips each image horizontally
with the given probability, then adds independent uniform noise of the
specified nonnegative amplitude per element. Set both arguments to zero
for identity. These operations create untracked data. Use nonempty inputs
and at most 2²⁴ output elements within device limits. Supply unsigned
32-bit seed and stream values. Advance the stream for fresh samples and
save it for replay. This counter sequence is separate from `tensor.random_*`.

Use `training_checkpoint` to extend the AdamW packet with data order and
the state of an explicit random stream. Save after advancing the cursor
and stream to the **next** batch. The step is the last completed update.

```rsn
let meta = [epoch,cursor,rows,seed,stream]
let weights = [a,ma,va,b,mb,vb]
let state = optimizer.training_checkpoint(weights,step,meta,order)
tensor.save(state,"train.rstensor",true)
```

`order` is a one-dimensional i32 or i64 permutation of 0 through N−1.
Epoch and cursor start at zero. A cursor of N denotes an exhausted epoch.
Batch size must be in 1 through N. All five integers must be exactly
representable with at most 53 magnitude bits. ReasonScript random tensor
calls take explicit seeds and stream indices. Use the restored seed and
next stream for both shuffling and augmentation, advancing the stream
after every call. Keep the same input dataset, model, optimizer settings,
precision and stream consumption order. Dataset contents, independent
random generators and external file positions are outside the packet.

`optimizer.training_restore(tensor.load("train.rstensor"))` returns
`[step,epoch,cursor,rows,seed,stream,order,a,ma,va,b,mb,vb,...]`.
Read the first six scalar tensors with `tensor.scalar`. Wrap each weight
with `tensor.parameter`. Use `adamw_restore` for older AdamW-only packets.

For repeated requests to one private GPU worker, call
`optimizer.training_resume()` at the start. It returns the same layout
or a single zero step tensor when empty. Call
`optimizer.training_keep(weights,step,meta,order)` after training.
The last staged state replaces the previous state only on successful
completion. The operation returns the completed step. Model and moment
buffers stay on the GPU. Loader metadata stays in the worker. These two
operations require `--device gpu --resident` without profiling (`OPT-007`).
Use disk checkpoints for durability. See [the complete loop](../benchmarks/gpu_continue.rsn)
and run `python3 benchmarks/gpu_continuation.py /path/to/phase14-host` to
check disk and resident restart, failed requests, reset and Metal timings.

### Streaming a training dataset

Use one resident worker for all shards. For example, read the current
image and label files and stage the following pair on the GPU.

```rsn
let images = optimizer.training_stream("train0.rstensor","train1.rstensor")
let labels = optimizer.training_stream("labels0.rstensor","labels1.rstensor")
```

The next request uses those staged files as its current inputs.
Pass an empty next path at the end of a stream. The same read permissions
and relative paths apply as for `tensor.load`. The worker rechecks the
current file digest before accepting a staged tensor. Changed files, failed
prefetches and unsupported modes use the normal load path. Up to two
FP32 files can be staged concurrently in native-fast mode. With
`REASONSCRIPT_GPU_STORAGE_F16=1` and native mixed precision, workers
also support FP16 files and pack FP32 inputs to FP16 for GPU gathers.
Other operations retain the original decoded values. Reservations count toward the resident limit. Use
`REASONSCRIPT_GPU_PREFETCH=0` to disable lookahead and inspect
`prefetch_started`, `prefetch_hits` and `prefetch_reserved_bytes`.
Use `training_resume` and `training_keep` to carry model and optimizer
buffers between requests. Set the loop limit to the completed step plus
the number of batches in the shard.

For a ten-epoch full-resolution CIFAR-10 run with NumPy, use
`python3 benchmarks/gpu_stream.py /path/to/phase20-host /path/to/current-host /path/to/cifar-10-binary.tar.gz`.
The benchmark alternates two workers for the first epoch and verifies
the checkpoint before continuing the current worker. It scores the full
test split for every epoch and compares logits against CPU FP64 inference.

### Training layers

Both training layers record gradients. Use FP32 inputs. BatchNorm accepts
a tensor of rank at least two, one-dimensional scale and shift tensors of
length C on axis 1, and a finite positive epsilon. It uses the current
batch population variance over all other axes. Update moving
statistics explicitly as shown below. Dropout multiplies retained values by
`1/(1-probability)` for a probability in [0, 1). Its backward pass reuses
the same mask. Pass the step as the stream for a new mask each iteration.
Omit Dropout for evaluation. See the [layer check](../benchmarks/gpu_layers.rsn)
and [CNN with trainable scale and shift](../benchmarks/gpu_regularized.rsn).

### Image augmentation, frozen BatchNorm and checkpoint selection

For NCHW FP32 images use
`optimizer.training_image(batch,42,step,0.5,4,0.48,0.25)`. Each image
gets independent horizontal and vertical crop offsets in the inclusive
range from −4 to 4. Missing pixels are zero. The horizontal flip follows
the crop and is shared across channels, as are the offsets. The last
two arguments specify a scalar mean and positive standard deviation
for all channels. Padding is an integer from zero through the smaller
spatial dimension. For evaluation set both padding and flip probability
to zero. This loader operation has no input gradient.

Keep moving statistics in a separate FP32 tensor of shape [2,C]. The
first row holds channel means and the second holds population variances.
Use decay zero for the first observation, then choose a decay in [0,1].
Each call returns decay times the previous state plus (1−decay) times
the new observation. Update only from training data. Include the returned
state in the checkpoint. The example uses a zero-moment triple for it.

```rsn
let stats = optimizer.running_stats(features,previous,0.9)
let y = optimizer.inference_batch_norm(features,stats,gamma,beta,0.00001)
let pair = optimizer.fold_batch_norm(weights,stats,gamma,beta,bias,0.00001)
let fused = tensor.conv2d(images,pair[0],pair[1],[1,1],[1,1],[1,1],1)
```

For frozen inference supply length-C scale, shift and bias vectors. Pass
zero bias for bias-free convolutions. Folding computes OIHW weights and
bias once on the host. Reuse both for GPU inference until the parameters
or statistics change. These operations do not record gradients.

```rsn
let rate = optimizer.learning_rate(completed,[8100,11250],[0.0015,0.00045,0.00012])
let best = optimizer.save_best(packet,"best.rstensor",accuracy,previous_best)
```

Milestones are strictly increasing positive counts of completed steps.
Supply one more positive rate than milestones. A new rate applies when
the completed count reaches its milestone. Split compiled loops at these
boundaries and pass the invariant rate to AdamW. For a strictly larger
score, `save_best` uses the same atomic overwrite and write permissions
as `tensor.save`. Pass negative loss to minimize loss. Retain the returned
maximum for the next comparison.

Run `python3 benchmarks/gpu_cifar.py /path/to/host /path/to/cifar-10-binary.tar.gz best.rstensor --epochs 30`
with a new output path and NumPy. The example trains on 45,000 images,
updates moving statistics on 100 clean images after each shard, ranks
checkpoints by accuracy on the other 5,000 training images and breaks
ties by lower cross entropy. It tests the selected model on the separate
10,000-image test split and compares fused logits to CPU FP64 inference.

### Full-batch linear regression

Use `optimizer.train_mse_sgd` for full-batch linear regression without
bias. Supply nonempty f32 matrices X[M,K], Y[M,N] and W[K,N]. Each
step subtracts `lr * 2/(M*N) * transpose(X) @ (X @ W - Y)` from the
current weights. The result is a new f32 tensor. K is at most 256,
M, N and steps are each in 1..65535, and M×K×N×steps cannot exceed 2³⁰.
On GPU one workgroup per output column runs every step in FP32, including
in mixed mode. Check `training_loop_steps`. General loops, other losses,
and other optimizers retain VM control. See [the example](../benchmarks/gpu_loop.rsn)
or run `python3 benchmarks/gpu_loop.py /path/to/phase12-host` on Apple silicon.

Call `optimizer.microbatch_size(samples, targets, parameter)` at the start
of each logical batch. It reads shapes without downloading tensors.
On an active GPU, consecutive calls with the same row dimensions and
parameter size use the intervening increase in peak live tensor bytes
plus graph and conversion cache sizes. Over budget, the row count shrinks
proportionally. At or below 75% usage it can grow up to twofold, subject
to the shape estimate. Check `microbatch_rows` and `microbatch_adjustments`.
A single call or CPU execution uses only the estimate. Samples
and targets need matching nonempty leading axes. The estimate reserves
eight parameter buffers and six input plus ten target buffers per row,
all costed at four bytes per element. The default workspace budget is
64 MiB, capped by the runtime residency limit and remaining space on an
active GPU. Override it in bytes with `REASONSCRIPT_MICROBATCH_BYTES`.
The result is at least one and at most the logical batch size. Partial
batches of 32 or more round down to a multiple of 32. This heuristic
cannot predict all intermediate allocations in an arbitrary model.
Clamp the final slice to the remaining row count.

For micro-batches, initialize a zero total per parameter at the start of
each logical batch. Slice rows with `tensor.narrow`, compute gradients
against unchanged weights, and use `optimizer.accumulate(total, grad, weight)`
to return `total + weight * grad`. For mean losses, use the actual row
count divided by the logical batch size, including a short last slice.
For summed losses, use weight 1. Apply the optimizer and advance its
state once per logical batch. On GPU the accumulator uses FP32 and
consumes unscaled gradients. See [the complete example](../benchmarks/gpu_microbatch.rsn).

## Relation

Relation functions operate on `Array<Struct>`. Field names are strings.

```text
relation.filter(rows, predicate)
relation.filter_eq(rows, field, value)
relation.filter_ne(rows, field, value)
relation.filter_gt(rows, field, value)
relation.filter_gte(rows, field, value)
relation.filter_lt(rows, field, value)
relation.filter_lte(rows, field, value)
relation.count(rows)
relation.distinct_by(rows, field)
relation.sort_by(rows, field, descending)
```

Calls are positional and return new values without mutating the input rows.

`relation.filter` evaluates a pure Boolean expression once per row. The single
unbound name used as the root of a field access binds the current row (`row`
and `candidate` are conventional names). Other names capture the current local
values, parameters, or state fields. A predicate without a field access uses
`row`. Captures are read when the filter runs, including variables updated
earlier in execution.

```reasonscript
let factor = 3
let kept = relation.filter(candidates, candidate.value % factor != 0)
factor = 5
kept = relation.filter(kept, row.value > minimum && row.value % factor != 0)
```

Predicates support arithmetic, comparisons, Boolean operators, field access,
and indexing. Calls, I/O, and mutation are rejected (`REL-PRED-002`); the result
must be Boolean (`REL-PRED-003`). Filtering scans the source once, allocates one
output vector, and retains row references in source order. A successful pruning
operation emits one `CANDIDATE_PRUNED` semantic event with the removed source
indices and before/after counts. A filter that removes no rows emits no event.
The fixed comparison functions remain available with their existing behavior.

## Maps and sets

Use a mutable `let` binding as the first argument of a modifying operation.
Aliases share changes. For an empty literal, specify the collection type
so the compiler can check the arguments. Membership tests also accept
read-only values such as function parameters.

| Operation | Returns true when |
|---|---|
| `map.insert(m, key, value)` | A new key was appended. An existing key keeps its value. |
| `map.remove(m, key)` | The key existed and was removed. |
| `map.contains(m, key)` | The key is present, regardless of its value. |
| `set.add(s, item)` | A new element was appended. |
| `set.remove(s, item)` | The element existed and was removed. |
| `set.contains(s, item)` | The element is present. |

A false result leaves the collection unchanged. Adding a removed entry
again places it last. Use index assignment to replace an existing map value.

```reasonscript
let scores: map<string, int> = map {
}
let tags: set<string> = set {
}
map.insert(scores, "Ada", 91)
set.add(tags, "review")
if map.contains(scores, "Ada") {
  scores["Ada"] = 95
  set.remove(tags, "review")
}
```

## Array builders

Use a transient builder for bulk construction:

```reasonscript
let builder = array.builder()
while value < limit {
  builder.append(Candidate { value: value })
  value = value + 1
}
let candidates = builder.finish()
```

`append(item)` snapshots the item, matching `array.append`'s item ownership
semantics. It grows one vector with amortized constant-time append (excluding
the size of the item), and `finish()` transfers that vector without copying it.
Element types are inferred from appends and must agree. Builder aliases share
one lifetime: after any alias finishes, subsequent append/finish calls fail
with `COLL-005`. A builder is an opaque transient handle in traces; its visible
state is its length and finished status. Its finished Array is traced normally.

`array.prepend(values, item)` returns a new array with a snapshot of `item`
before the existing values. Ordinary `array.append` retains its existing copy
semantics. Repeated full
filters still cost the sum of all scanned rows; use bulk pruning when a meaningful
new condition is learned, rather than filtering once to remove every tested row.

## Semantic reasoning events

```reasonscript
reasoning.event("HYPOTHESIS_VERIFIED", "factor", evidence)
reasoning.event("TERMINATION_INFERRED", "complete", remaining)
```

`reasoning.event(type, subject, evidence)` returns the semantic step number.
Each call is one meaningful operation, independent of loop iterations or VM
instructions. Subjects and evidence may be ordinary values, including structs.
Supported types are `REASON_STATE_CREATED`, `RU_ACTIVATED`,
`CANDIDATE_GENERATED`, `CANDIDATE_PRUNED`, `HYPOTHESIS_CREATED`,
`HYPOTHESIS_VERIFIED`, `HYPOTHESIS_REJECTED`, `EVIDENCE_ADDED`,
`STATE_TRANSITION`, `GOAL_UPDATED`, and `TERMINATION_INFERRED`.
Unknown types fail with `REASON-EVENT-001`.

The minimal API assigns monotonically increasing state revisions and leaves
`source_ru` null. Automatic pruning events use the same step sequence. Events
appear in `reasoning_trace`; `runtime_metrics` separately reports loop iterations,
semantic steps, builder appends, scanned rows, and trace bytes. Disabling trace
retains semantic counters but records no payloads. Disabling semantic events in
the runtime request returns step `0` and emits no semantic events.

Native runtime requests may independently set `context.reason_units` to `off`
(the default), `ru`, `rus`, or `rus_with_state`. Enabled modes expose a
`reason_structure_trace` with canonical RU records and Evidence. `rus` adds
non-spatial RUS membership; `rus_with_state` adds separate execution revisions,
bindings and evidence links. Spatial RUO requires an explicit domain layout. `runtime_metrics` includes
the corresponding counts, serialized allocation estimates, VM-instructions per
RU, and SHA-256 sequence/graph hashes. Turning semantic event tracing off does
not disable this explicit structure projection.

Executable Reason Units are independently controlled by
`context.executable_reason_units`: `off` (default), `count`, or `full`. `count`
uses the production-oriented fast path: it retains counters, active lifecycle
state, and rolling SHA-256 hashes without retaining RU, Evidence, Relation,
sequence, or lifecycle payloads. `full` retains those payloads for debugging
and structural inspection. Count-mode canonical JSON and semantic signatures
are streamed directly into the SHA-256 v1 contract; Count and Full therefore
produce identical sequence and lifecycle hashes without constructing the
intermediate signature or RU-ID strings in the Count hot path.
Subject and input values are canonicalized once into an inline fragment and
reused for both v1 signature and sequence positions; fragments larger than 128
bytes use a bounded fallback allocation. The specialized encoder covers JSON
numbers, strings, arrays, and objects without generic serializer calls.
`ReasonStructure` creates and activates native units before candidate predicate
evaluation, then verifies or rejects and completes them afterward. Explicit
`reasoning.event` calls remain compatible through synthetic units marked
`legacy_reasoning_event`. Full mode exposes `reason_unit_trace`; count mode
retains lifecycle, kind, Evidence, source, RUVMR, and deterministic hash metrics
without returning unit payloads. Invalid lifecycle transitions report
`RU-LIFECYCLE-001`.

### Causal relation evaluation

Native runtime requests may set `context.causal_evaluation` to `off` (the
default), `dependency`, `counterfactual`, or `full`. `causal_observations`
declare each RU's produced, required, alternative-required, and blocking
Evidence references. Direct dependencies are indexed by Evidence rather than
found by pairwise RU scans. Counterfactual mode suppresses the source RU's
Evidence and evaluates the same deterministic requirement rules again.

The runtime returns `metadata.causal_trace` with structured relations,
counterfactual results, metrics, diagnostics, and `causal_relation_hash`.
`CAUSES` requires both an Evidence dependency and counterfactual necessity;
execution order alone produces only `TEMPORAL`. `PREVENTS` is confirmed when
suppressing blocking Evidence makes the target succeed. Traversal defaults to
depth 8 and counterfactual evaluation to 32 runs, configurable through
`max_causal_depth` and `max_counterfactual_runs`. Bounds report
`CAUSAL-CYCLE-001` and `CAUSAL-BUDGET-001` without unbounded traversal.

`context.causal_observation_source` selects `external` (the compatible
default), `native`, or `merge`. Native mode projects observations directly
from typed Executable RU, Evidence, and ReasonRelation data after execution;
it does not deserialize `reason_unit_trace`. It requires
`executable_reason_units: "full"`. Runtime `relation.filter` records candidate
Evidence and a `REQUIRES` edge from each verification RU, allowing the bridge
to produce native dependencies without hand-written `causal_observations`.
`metadata.causal_bridge` reports the projected observations, deterministic
SHA-256 observation hash, diagnostics, coverage, and separately timed bridge
cost. This remains Evidence-level counterfactual evaluation, not VM replay.

### Native state causality

`context.state_causality` is `off` by default. `trace` records deterministic
state transitions; `full` also adds `CAUSES_STATE_CHANGE`, `ENABLES`, and
`TERMINATES` relations to `metadata.causal_trace`. Both enabled modes require
`executable_reason_units: "full"` so every transition has a native source RU.

Transitions are produced by the runtime reasoning state described below, never
assembled by callers. Empty diffs are omitted and rejected verification does not
create a factor-confirmed state change. `metadata.state_causality` contains
monotonic revisions, before/after values, Evidence provenance, coverage metrics,
separately measured runtime cost, and a deterministic `state_transition_hash`.
Relation provenance carries `state_revision_before`, `state_revision_after`, and
`changed_fields`. This is observed state causality, not state-level VM
counterfactual replay.

### Runtime reasoning state (Lightweight RUS)

Lightweight RUS R4 is merged to `main` and is the canonical reasoning-state runtime. It is an experimental but
integrated capability: `context.reasoning_state` and `context.state_causality` remain `off` by default, and
their semantics, artifacts, and hashes are a stable contract.

`context.reasoning_state` is `off` (default) or `lightweight`; any enabled
`state_causality` mode turns it on automatically. Both require
`executable_reason_units: "full"` (`RUS-005` otherwise). The runtime owns five
fields: `remaining`, `search_bound`, `current_candidate`,
`active_constraint_count`, and `goal_status` (`ACTIVE`, `REACHED`, `FAILED`,
`INSUFFICIENT`). State starts at revision 0 and only an update that changes a
value increments the revision; a multi-field update is one atomic transition
and a no-op update creates nothing. `metadata.reasoning_state` reports the final
state, its canonical SHA-256 `hash`, the `initial_hash`, update/no-op/changed-field
metrics, `reasoning_state_runtime_ns`, and `RUS-001`..`RUS-005` diagnostics.

The reasoning state is held in a typed, allocation-free form while the program
runs; transition IDs, before/after JSON, and relation provenance are built when
the response is constructed. `runtime_execution_ns` therefore excludes that work,
which is reported separately as `state_hash_ns`,
`state_transition_materialization_ns`, `provenance_materialization_ns`, and
`transition_hash_ns`.

State changes when an Executable RU completes, keyed by its operation, and the
transition's `source_ru` and `evidence_refs` are that RU and the Evidence it just
produced:

| RU operation (event / native) | State effect |
| --- | --- |
| `REASON_STATE_CREATED` (subject = target `n`) | initialize `remaining=n`, `search_bound=isqrt(n)`, `goal_status=ACTIVE` (revision 0, no transition; refused with `RUS-004` after any transition) |
| `HYPOTHESIS_CREATED`, `CANDIDATE_GENERATED`, native `CANDIDATE_ADOPTED` | `current_candidate = subject` |
| `HYPOTHESIS_VERIFIED` (subject = factor `f`) | `remaining = remaining / f`, `search_bound = isqrt(remaining)` in one transition; only after initialization, and `f` must divide `remaining` (`RUS-003`, no update, otherwise) |
| `EVIDENCE_ADDED`, native verified `CANDIDATE_PREDICATE` | `active_constraint_count += 1` |
| `GOAL_UPDATED`, `TERMINATION_INFERRED`, native `FILTER_GOAL` | `goal_status = REACHED` |

`relation.filter` emits these RUs natively; a factorization program only
reports semantic events with `reasoning.event`, and the runtime derives
`remaining`, `search_bound`, revisions, transitions, and relations itself. For
`n = 77` that yields `current_candidate → 7`, then one transition
`remaining 77 → 11, search_bound 8 → 3` sourced from the verification RU and its
`FACTOR_CONFIRMED` Evidence, which `ENABLES` the goal-evaluation RU, whose
`goal_status ACTIVE → REACHED` transition `TERMINATES` the termination check.

These new collection and event APIs execute in the native Rust host. The Python
interpreters retain their earlier reference API surface.

## String

```text
string.concat(left, right)
string.join(separator, values)
string.length(value)
string.from_int(value)
string.from_float(value)
string.slice(value, start, end)
```

String calls are pure and positional.

## Math

Scalar functions over `int` and `float` values. They do not create Tensors.
Mixed `int`/`float` arguments follow the language's
[numeric semantics](language-reference.md#numeric-semantics).

| Call | Result type | Notes |
| --- | --- | --- |
| `math.abs(x)` | type of `x` | `math.abs` of the minimum `int` fails with `RT-NUM-OVERFLOW`. |
| `math.min(a, b)`, `math.max(a, b)` | `int` if both are `int`, otherwise `float` | A tie returns `a`. |
| `math.floor(x)`, `math.ceil(x)` | type of `x` | |
| `math.round(x)` | type of `x` | Halfway cases round away from zero (`2.5 → 3.0`, `-2.5 → -3.0`). |
| `math.sqrt(x)` | `float` | `x < 0` fails with `MATH-004`. |
| `math.sin(x)`, `math.cos(x)`, `math.tan(x)` | `float` | Radians. |
| `math.log(x)` | `float` | Natural logarithm; `x <= 0` fails with `MATH-004`. |
| `math.exp(x)` | `float` | A result beyond the finite range fails with `RT-NUM-OVERFLOW`. |
| `math.approx_equal(a, b, tolerance)` | `bool` | `abs(a - b) <= tolerance`; integer pairs retain exact differences, and zero tolerance uses exact numeric equality. A negative tolerance fails with `MATH-004`. |

Transcendental functions use the host's binary64 implementation; compare their
results with `math.approx_equal` rather than `==`.

```reasonscript
calculation Hypotenuse -> float {
  result = math.sqrt(3 * 3 + 4.0 * 4.0)
}
```

Diagnostics: `MATH-001` unknown function, `MATH-002` argument count, `MATH-003`
argument type (reported by `reason check` when the types are known), and
`MATH-004` domain error.

## Sequence

```text
sequence.range(start, end, step)
```

Returns an array of the values `start + step * i` for `i = 0, 1, 2, ...` that
lie before `end` in the direction of `step`: `start` is inclusive and `end` is
exclusive. The result is `[int]` when all three arguments are `int`, and
`[float]` otherwise. Each element is computed from its index rather than by
repeated addition, so rounding error does not accumulate.

| Call | Result |
| --- | --- |
| `sequence.range(0, 5, 1)` | `[0, 1, 2, 3, 4]` |
| `sequence.range(5, 0, -1)` | `[5, 4, 3, 2, 1]` |
| `sequence.range(0.0, 1.0, 0.25)` | `[0.0, 0.25, 0.5, 0.75]` |
| `sequence.range(0, 0, 1)`, `sequence.range(0, 5, -1)` | `[]` — a step that points away from `end` produces an empty sequence |
| `sequence.range(0, 5, 0)` | `SEQ-004` — a zero step fails immediately (statically when it is a literal) |

A sequence may contain at most `max_sequence_elements` elements (default
1,000,000, configurable through the runtime request's
`context.limits.max_sequence_elements`). Larger requests fail with `SEQ-005`
before any memory is allocated. `SEQ-003` reports a non-numeric argument.

## Serialization

```text
serialize.json(value) -> string
```

Returns canonical JSON text for a value, without writing anything:

| Value | JSON |
| --- | --- |
| `int` | decimal integer |
| `float` | canonical float text (`0.0`, `-0.0`, `2.5`, `1e21`, `1.5e-8`) |
| `bool`, `null` | `true`/`false`, `null` |
| `string` | JSON string |
| array | JSON array in element order |
| struct | JSON object of its fields, keys in ascending code-point order (the struct name is not included) |
| `some(x)` / `none` | the JSON for `x` / `null` |
| enum value | the string `"Enum.Variant"` |

JSON numeric values from runtime data keep signed and unsigned integer digits
through `u64::MAX`, including after JSON field access; they are not rounded
through `float` during serialization.

The output has no insignificant whitespace, is UTF-8 (non-ASCII characters are
written as-is), and escapes `"`, `\`, and control characters (`\n`, `\t`, `\r`,
`\b`, `\f`, otherwise `\u00xx`). Serializing equal values always produces
identical text. Runtime handles such as Tensors, array builders, ReasonUnit
Objects, and Vision results cannot be serialized (`SER-003`); nesting deeper
than 256 levels fails with `SER-004`.

## Artifacts

```text
artifact.write_text(path, content)
artifact.write_text(path, content, overwrite)
```

Writes `content` as UTF-8 to `path` and returns an `ArtifactResult` with the
fields `path` (the normalized relative path) and `bytes_written`. Writing
requires the write capability (`reason run --allow-write`); without it the call
fails with `ART-004`.

- `path` is relative to the artifact root: the runtime resource root, which is
  the source file's directory for `reason run file.rsn` and the project root for
  project runs. Absolute paths, `.` and `..` segments, empty segments,
  backslashes, and directories that resolve outside the root through symbolic
  links are rejected with `ART-005`.
- The parent directory must already exist (`ART-007`); directories are never
  created implicitly.
- An existing file is replaced only when `overwrite` is `true`; otherwise the
  call fails with `ART-006` and the file is left unchanged.
- The content is written to a temporary file in the target directory and then
  published by an atomic link or rename, so a failed write never leaves a
  partial artifact under the target name.
- Content larger than 64 MiB (`context.limits.max_artifact_text_bytes`) fails
  with `ART-008`; I/O failures report `ART-009`.

Serialization and persistence stay separate:

```reasonscript
struct Dataset {
  name: string
  x: [float]
  y: [float]
}

fn Wave(x: float) -> float {
  return math.sin(x)
}

calculation Written -> int {
  let xs = sequence.range(0.0, 10.0, 0.1)
  let ys = array.builder()
  for x in xs {
    ys.append(Wave(x))
  }
  let dataset = Dataset { name: "sin", x: xs, y: ys.finish() }
  let written = artifact.write_text("dataset.json", serialize.json(dataset))
  result = written.bytes_written
}
```

```sh
reason run dataset.rsn --allow-write --json
```

The `math`, `sequence`, `serialize`, and `artifact` namespaces execute in the
native Rust host only.

## Console & Standard Output (標準出力 API)

ReasonScript provides native standard output APIs independent of any JavaScript or host environment. JavaScript runtime APIs such as `Js.log` are strictly unsupported and rejected with diagnostic `NAM-2004`.

ReasonScript はホスト環境に依存しないネイティブな標準出力 API を提供します。`Js.log` 等の JavaScript 固有 API はサポートされておらず、使用時は `NAM-2004` エラーとなります。

### APIs

| API | Stream | Description (English) | 説明 (日本語) |
| --- | --- | --- | --- |
| `print(value, ...)` | `stdout` | Convenience output function | 初心者向けの簡易標準出力 API |
| `Console.log(value, ...)` | `stdout` | Standard informational log message | 標準情報ログ出力 |
| `Console.info(value, ...)` | `stdout` | Informational message | 通知・情報メッセージ出力 |
| `Console.warn(value, ...)` | `stderr` | Warning diagnostic message | 警告メッセージ出力 |
| `Console.error(value, ...)` | `stderr` | Error diagnostic message | エラーメッセージ出力 |

### Stringification & Determinism (決定論的文字列化)

Values passed to standard output APIs are deterministically formatted across both Python reference and Rust production runtimes:
- `Null`: `"null"`
- `Bool`: `"true"` or `"false"`
- `Int`: decimal integer format (e.g. `42`)
- `Float`: floating-point representation with decimal point (e.g. `3.14`, `1.0`)
- `String`: raw string without surrounding quotes
- `Array`: comma-separated items in brackets (e.g. `[1, 2, 3]`)
- `Struct`: alphabetically sorted keys in braces (e.g. `{a: 1, b: 2}`)
- `Enum`: `EnumName.VariantName`
- `Optional`: `Some(...)` or `None`

Multiple arguments are joined with a space and ended with a newline (`\n`).

## Vision and ReasonUnit Objects

`vision.infer` and `vision.build_ruo` execute in the native host and can produce
Tensor and ReasonUnit Object resources. `ruo.*` provides typed, opaque access
to ReasonUnit Objects, including identity/metadata queries and snapshot-based
transactions. See [ReasonUnit Objects](reasonunit-object.md) for bindings,
capabilities, and CLI examples.

## Discovering exact contracts

```sh
reason tensor-manifest --json
reason runtime-manifest --json
reason help
```

Prefer these machine-readable commands when generating code or validating an
integration.

## RCP source modules

`standard_library/rcp/*.rsn` provides reusable `RCPReference`, `RCPUnknown`,
`RCPTransition`, `RCPValidator` and `RCPMessage` modules. Include the files in a
package's `src/` graph and use ordinary imports and qualified calls. Candidate
policy belongs to the domain; `Advance` accepts its `ValidationDecision` and
preserves append-only UNKNOWN history through retry and reevaluation. See the
[RCP API](rcp.md) for builders, allowed transitions and native validation.

`UnknownStructure` in `rcp/unknown_structure.rsn` reuses the UNKNOWN unit API,
adds information/relationship records and URUS dependency inspection, and builds
minimal URUO with explicitly known or unknown 3D positions. Inspect the `valid`
flag from source order/impact helpers before making domain decisions. See the
[UNKNOWN structural model](unknown-reasoning-structure.md) for the full contract.

## ComplexRuntime

`complex.*` uses the normal Rust VM and its ordinary values. `Complex` has finite
`float` fields `re` and `im`; `ComplexState` has `amplitudes: [Complex]` and a
nonnegative `revision: int`. These builtin type names are reserved for this
contract. Vector and matrix types are `[Complex]` and `[[Complex]]`.

| Function | Result |
| --- | --- |
| `complex.scalar(re, im)` | Complex; numeric components are converted to Float |
| `complex.add(a, b)`, `sub(a, b)`, `mul(a, b)`, `div(a, b)` | Complex arithmetic |
| `complex.conjugate(a)` | Complex conjugate |
| `complex.abs(a)`, `complex.phase(a)` | Magnitude and phase in radians; phase of zero is 0 |
| `complex.vector_add(a, b)`, `vector_sub(a, b)` | Elementwise equal-length vector operations |
| `complex.scale(vector, scalar)` | Scaled vector |
| `complex.inner(a, b)` | Hermitian product `sum(conjugate(a[i]) * b[i])` |
| `complex.matmul(a, b)` | Matrix product in fixed row/column/reduction order |
| `complex.state(amplitudes)` | Nonempty state with revision 0 |
| `complex.transition(state, matrix)` | `matrix * amplitudes`, revision incremented by one |

```reasonscript
module Rotation {
  pub fn Rotate(state: ComplexState) -> ComplexState {
    let i = complex.scalar(0.0, 1.0)
    return complex.transition(state, [[i]])
  }
}
```

Vectors contain at most 4096 elements. Matrices are nonempty, rectangular and at
most 64 by 64; transitions require a square matrix matching the state dimension.
Inputs can also enter through the typed dynamic input ABI as ordinary objects,
for example `{"state":{"amplitudes":[{"re":1.0,"im":0.0}],"revision":0}}`.

`CXR-*` diagnostics distinguish type/arity errors, dimension mismatch, resource
limits, zero division and non-finite/overflow results. When `complex.div`'s
floating-point calculation produces a non-finite component, it retries with
exact rational arithmetic and rounds the final components to binary64. A zero
divisor returns `CXR-DIVZERO`, and a quotient that still rounds to a non-finite
component returns `CXR-OVERFLOW`. IEEE-754 underflow behavior is retained.
Numerical reference tests use relative/absolute tolerance `1e-12`; bitwise
equality across different platform math libraries is
not promised. On a fixed environment, operation order and trace are deterministic.
When native tracing is enabled, `complex_trace` records sequence, operation and
canonical serialized result, respecting the shared trace byte budget. With trace
off it allocates no operation journal. ComplexRuntime contains no MRA Knowledge,
Evidence, causality or adoption rules.
