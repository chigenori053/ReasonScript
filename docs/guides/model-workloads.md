# Train and query a small model

## Build and train with Rust alone

Build the experimental compiler and CPU host from the checkout with Cargo.
On a machine without the Rust toolchain, copy the two binaries for its OS
and architecture plus the model sources. No Python installation or generated
IR is needed for the following workflow.

```sh
cargo build --locked --release --manifest-path ReasonRuntime/Cargo.toml \
  -p reasonscript-compiler-core -p reasonscript-computation-runtime-cli --no-default-features
bin="$PWD/ReasonRuntime/target/release"
model="$PWD/benchmarks/models/mlp.rsn"
work=$(mktemp -d)
(
  set -e
  cd "$work"
  echo '{"steps":32,"resume":false}' > train.json
  "$bin/reason-compiler" request "$model" --entry Fit --inputs train.json --allow-write > fit.json
  "$bin/reason-runtime-host" fit.json
  echo '{"a":9.0,"b":0.2,"subject":"sample","revision":1,"facts":[]}' > query.json
  "$bin/reason-compiler" request "$model" --entry Assess --inputs query.json --allow-read > assess.json
  "$bin/reason-runtime-host" assess.json
)
```

The request contains compiled IR and the supplied inputs. At execution,
paths are relative to the host's working directory. Only run trusted
requests. The host enforces the capabilities encoded in the request.
Use `--allow-read --allow-write` for Fit with `resume` set to true.
To exercise all seven workloads, run
[the shell example](../../benchmarks/native_models.sh) from a new scratch
directory with absolute paths to the compiler, host, model directory and graph source.

```sh
root="$PWD"
(
  set -e
  cd "$(mktemp -d)"
  sh "$root/benchmarks/native_models.sh" "$bin/reason-compiler" "$bin/reason-runtime-host" \
    "$root/benchmarks/models" "$root/examples/inference_scale/main.rsn"
)
```

For a standalone graph query run the following from the checkout with the
same `bin` setting. The sample binds both edges to trusted observations.
The expected status is `VERIFIED` with proof path `["ab", "bc"]`.

```sh
"$bin/reason-compiler" request examples/inference_scale/main.rsn \
  --entry Summarize --inputs benchmarks/models/graph-input.json | "$bin/reason-runtime-host"
```

## Run with the standard project CLI

Run these commands from a source checkout with Python 3.11+, development
dependencies and Cargo. Use a fresh directory. Fitting overwrites the named
weights and evaluation writes `prediction.rstensor`.

```sh
cargo build --locked --release --manifest-path ReasonRuntime/Cargo.toml -p reasonscript-computation-runtime-cli
reason="$PWD/reason"
work=$(mktemp -d)
cp benchmarks/models/mlp.rsn "$work/main.rsn"
(
  cd "$work" || exit 1
  printf '%s\n' '[package]' 'name = "classification"' 'version = "0.1.0"' '[source]' 'entry = "main.rsn"' > reason.toml
  echo '{"steps":32,"resume":false}' > train.json
  "$reason" run --entry Fit --inputs train.json --allow-write --json
  echo '{"a":9.0,"b":0.2,"subject":"sample","revision":1,"facts":[]}' > query.json
  "$reason" run --entry Assess --inputs query.json --allow-read --json
)
```

The two-layer classifier in [mlp.rsn](../../benchmarks/models/mlp.rsn) learns
from two synthetic examples. The query returns a class proposal, its class-zero
probability and a separate evidence decision. An empty evidence list gives
`UNKNOWN`. To test support, add a trusted observation to `facts` such as
`{"id":"reading","subject":"sample","revision":1,"positive":true}`.
Here positive means class zero. A conflicting observation takes precedence.
Only observations for the requested subject and revision count. The caller
is responsible for authenticating the observations. At equal scores the model
abstains. Use `Decide` directly to check class zero without loading weights.

## Workloads

| Source | Entry | Output |
| --- | --- | --- |
| [Linear](../../benchmarks/models/linear.rsn) | Fit | Training MSE and maximum absolute error on held-out inputs |
| [Three classes](../../benchmarks/models/multi.rsn) | Fit | Cross entropy and lowest correct-class probability on held-out inputs |
| [MLP](../../benchmarks/models/mlp.rsn) | Fit | Same classification metrics for a ReLU network |
| [CNN](../../benchmarks/models/conv.rsn) | Fit | Same metrics for horizontal and vertical lines with convolution and pooling |
| [Knowledge graph](../../examples/inference_scale/main.rsn) | Classify, VerifyProof, Derive, Summarize | Evidence-bound path and verification |
| MLP | Decide | Evidence status with supporting and opposing IDs |
| MLP | Assess | Neural proposal and evidence decision |

For each Fit workload use a separate scratch project. Set `resume` to true
with read and write permissions to continue from saved weights. Use zero
steps to evaluate. These deterministic full-batch SGD examples require only
weights between updates. Preserve both MLP files together. The fixtures test
execution and persistence on small fixed inputs. They do not estimate
real-world accuracy.

## Check and measure

```sh
python3 -m pytest -q tests/test_model_suite.py tests/test_native_compiler.py -k model
python3 -m benchmarks.model_suite
```

In the reference benchmark, Python handles parsing, validation, IR generation and dispatch for all seven
workloads. Numerical work, learning, evaluation and evidence rules run as
ReasonScript in the Rust CPU VM. The native compiler supports Fit on all four models and the Decide and
Assess entries in the MLP source. The graph source supports all four public entries. The bundle tests compare native and reference IR and replay both
through the full and CPU hosts.

The benchmark builds release binaries and emits one JSON sample per case.
`elapsed_ns` includes the bridge, process launch and response decoding.
`vm_ns` measures execution inside the host. Peak RSS covers the child host
on macOS and Linux and is null elsewhere. A separate instrumented Rust replay
counts allocation requests and requested bytes during the VM entry, counting
the full new size on reallocation. Source and weight sizes exclude the runtime,
inputs and prediction files. The semantic entry shares the MLP source and
requires no weights. Reload includes evaluation and writing predictions.

## Run compiled models without Python

Prepare the [CPU inference host](../installation/README.md#distribute-inference-sources-without-geometry-or-vision)
for the destination OS and architecture. On the development machine compile
the workloads into a new directory of portable runtime requests.

```sh
python3 -m benchmarks.model_bundle "target/model requests"
```

Copy that directory and the installed `bin/reason-runtime-host` (on Windows,
`reason-runtime-host.exe`) to the destination. The examples below assume
the host is on PATH and the requests are in a sibling directory. Use a
fresh writable directory for each model. The requests use the current
directory as the resource root. Training and evaluation overwrite files
there. Only run trusted requests and weights.

```sh
mkdir mlp-run
cd mlp-run
reason-runtime-host "../model requests/mlp-train.json"
reason-runtime-host "../model requests/mlp-reload.json"
reason-runtime-host "../model requests/hybrid-unknown.json"
reason-runtime-host "../model requests/hybrid-verified.json"
reason-runtime-host "../model requests/hybrid-conflict.json"
reason-runtime-host "../model requests/semantic-verified.json"
reason-runtime-host "../model requests/graph.json"
```

For inference on another machine, copy both `mlp.rstensor` and
`output.rstensor` into the working directory and skip the training command.
The hybrid requests read those files and require no write permission.
The graph and semantic requests use only the evidence in the request.

Use `linear`, `multi` or `conv` in place of `mlp` for the other training and
reload examples. To split a training run across hosts, run the corresponding
`-half.json`, transfer the resulting weights and run `-resume.json` on the
second host. A successful response contains `ok: true` and the entry result
in `calculation_results`. These request files contain compiled IR and typed
inputs. Compiling changed ReasonScript sources still uses the development
frontend.
