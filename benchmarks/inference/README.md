# Frontier inference and associative memory

Build the native host from the repository root, then build the example package.
Use only IR built locally from reviewed sources. The direct host examples use
jq 1.6 or later to construct a request. They do not invoke Python after build.

```sh
cargo build --release --manifest-path ReasonRuntime/Cargo.toml --bin reason-runtime-host
cd benchmarks/inference
../../reason build
host="$PWD/../../ReasonRuntime/target/release/reason-runtime-host"
ir=target/computation_ir/package.json
```

## Choose a distribution mode

Pass up to 16 completed samples for one workload, oldest first. Mode IDs are
0 (fixed), 1 (three stages), 2 (five stages). Supply elapsed time and finish
gap in milliseconds. Set quota to -1 if unknown, 0 if free or 1 if throttled.
Mask disabled gap and quota feedback at ingestion with 0 and -1 respectively.
An invalid history returns mode -1. The caller owns per-key history, eviction,
CPU measurements and worker control.

```sh
echo '{"initial":1,"history":[{"mode":1,"ms":4,"gap":0.2,"quota":0}]}' |
  jq --arg entry Choose --slurpfile ir "$ir" -f request.jq |
  "$host" | jq -e 'select(.ok) | .calculation_results'
```

## Bind or unbind real vectors

Combine accepts equal, nonempty power-of-two lengths through 4096. Other
lengths return an empty array. Set unbind to true for circular correlation.
Correlation generally does not invert binding exactly. The radix-2 transform
uses separate real and imaginary arrays. Its request allows 200,000 loop
iterations for three transforms and the product and scaling passes. Nearest uses the same allowance.
Choose and Predict use the default limits.

```sh
echo '{"left":[1,2,3,4],"right":[0,1,0,0],"unbind":false}' |
  jq --arg entry Combine --slurpfile ir "$ir" -f request.jq |
  "$host" | jq -e 'select(.ok) | .calculation_results'
```

## Retrieve a candidate

Nearest scores up to 32 rows by cosine similarity. Use finite, nonzero vectors
of equal dimension through 4096 with magnitudes suitable for binary64
accumulation. Supply rows in label order for deterministic exact ties. Index
-1 signals missing or invalid data. Validate the returned candidate against
the application's evidence and revision rules before using it in reasoning.
For a direct call, keep the total input under the 100,000-element ABI
budget. The Linux snapshot adapter pages the records 16 at a time to
support the full 32 by 4096 case.

```sh
echo '{"probe":[1,2],"rows":[[0,1],[2,4]]}' |
  jq --arg entry Nearest --slurpfile ir "$ir" -f request.jq |
  "$host" | jq -e 'select(.ok) | .calculation_results'
```

## Evaluate one frontier block

Prepare an isolated directory containing four f32 .rstensor files. The reference
shapes are features [N,16], first [16,512], recurrent [512,512] and output
[512,1]. Use a block of 1 to 4096 rows and one recurrent step. Input bits
are least significant first. Only Predict enables filesystem access.
It writes scores.rstensor [N,1] and returns the zero-based best row index.
Use a fresh output path for every run. Map the row back to its node ID.

```sh
jq -n --arg entry Predict --slurpfile ir "$ir" -f request.jq |
  (cd "${DATA_DIR:?set DATA_DIR to the tensor directory}" && "$host") | jq -e 'select(.ok) | .calculation_results'
```

## Compare with external implementations

From this directory, set NETWORK_REPO and LANGUAGE_REPO to trusted local
checkouts of chigenori053/Test_NetWorkModel and chigenori053/LanguageModel.
The verification scripts use Python, NumPy and the original implementations.
They read the model weights directly from make_network's closure. Each
network case compares all scores and the winning node. Blocking differs
between implementations, so these commands do not compare performance.

```sh
export PYTHONPATH="$PWD/../..:$NETWORK_REPO:$LANGUAGE_REPO/src"
export REASONSCRIPT_RUNTIME_HOST="$host"
export OPENBLAS_NUM_THREADS=1 RAYON_NUM_THREADS=4
REASONSCRIPT_NUMERIC_MODE=compat-reference python verify_network.py --full
REASONSCRIPT_NUMERIC_MODE=native-fast python verify_network.py --full
python verify_memory.py
```

For local regression tests without the external checkouts, run
`python -m pytest -q tests/tensor_integration/test_frontier.py` from the
repository root with a built runtime host.

## Run distributed blocks on Linux

After building this directory, point RUN at its executable adapter. Bash, jq,
flock, awk and GNU coreutils are required. Keep one stable model per writable
data directory. Predict reads the four tensor inputs described above and
returns the scores in input order. It leaves scores.rstensor untouched.

```sh
RUN="$PWD/run"
(cd "$DATA_DIR" && "$RUN" predict 4 auto) | jq 'del(.scores)'
```

Use 1 to 32 workers on 1 to 4096 feature rows. The first claim per worker
contains up to 128 rows. Plan divides the rest into claims of 128 rows
(fixed), 128–512 rows (three stages), or 32–512 rows (five stages), with
a shorter last claim as needed. The workers claim queued ranges under a
lock. Each claim starts a runtime host, reloads the inputs and processes
batches of up to 128 rows. Worker count is capped by the number of claims.

Auto samples Linux CPU PSI once before planning. It treats a 10-second
average of at least 20% as high pressure. If PSI is unavailable it reports
unavailable and uses low pressure. Pass true or false to pin the pressure
flag for comparisons. The cgroup throttle counter is sampled separately.
Scheduling observations cover the worker phase including process startup.
Successful runs retain the last 16 samples under
`.frontier-ROWS-WORKERS-PRESSURE.json`. Runs sharing that key are serialized.
Use a new data directory when changing models or resetting measurements.

From the benchmark directory, with the external checkouts and environment
above, run `python verify_network.py --workers` for 10 trials each at 1, 2
and 4 workers. Reported percentiles cover the complete adapter invocation.

## Store and query a bounded memory snapshot

Use a dedicated file in an existing writable directory. Each call operates
in a fresh process. The JSON file contains plain text, including evidence
references. The adapter locks a sibling .lock file and publishes each valid
update by same-directory rename. It does not guarantee power-loss durability.

```sh
echo '{"label":"alpha","revision":1,"evidence":"record-17","vector":[1,2]}' |
  ./run put memory.json
echo '[2,4]' | ./run lookup memory.json
```

Use at most 32 distinct labels, each with a positive integer revision, a
nonempty evidence reference and a nonzero vector of the same dimension
(1 to 4096). Updates to an existing label require a strictly newer revision.
Exact ties favor the lexicographically first label. A match identifies a
candidate only. Verify the referenced evidence independently. Unrecognized
snapshot versions, malformed records, stale writes and invalid queries fail.
