# ReasonScript Native CPU CLI

Extract the archive for your OS. In a writable copy of the extracted directory,
run these commands. On Windows use `bin\reason-native.exe`. The executable
works on its own. Only the example commands need the supplied files.

```sh
bin/reason-native doctor --json
bin/reason-native capabilities
bin/reason-native check examples/mlp.rsn
bin/reason-native run examples/mlp.rsn --entry Fit --inputs inputs/train.json --allow-write
bin/reason-native run examples/mlp.rsn --entry Assess --inputs inputs/query.json --allow-read
bin/reason-native run examples/mlp.rsn --entry Decide --inputs inputs/evidence.json
bin/reason-native run examples/graph.rsn --entry Summarize --inputs inputs/graph-input.json
```

Fit writes weights and predictions to the working directory. Use a fresh
directory or set `--resource-root DIR` to an existing directory to avoid
overwriting weights. Keep both MLP files. Substitute linear, multi or conv
for mlp when training. To reload weights and write predictions, use Fit with
`inputs/reload.json` and both permissions. Assess requires the saved MLP
weights. A class proposal alone leaves the decision UNKNOWN. The graph
example returns VERIFIED and the proof path ab, bc.

## Commands and permissions

```sh
bin/reason-native compile examples/graph.rsn --out graph.ir.json
bin/reason-native request examples/mlp.rsn --entry Fit --inputs inputs/train.json --allow-write --out fit.json
bin/reason-native execute fit.json --allow-write
```

Use `run` for a single source file. Omit the entry for top-level calculations.
Inputs are named JSON objects. Use `compile` to inspect optimized IR and
`request` to construct a portable runtime envelope. `execute` requires an
envelope. Review external requests and source before granting permissions.
Read and write grants are independent. Neither is enabled by default.
Network access is disabled. For replay, grant the requested permissions
again and choose the root on the command line. The root embedded in the
request cannot select a directory on the receiving computer. Use a private
directory that other processes cannot modify during execution.

`--limits FILE` takes a JSON object of runtime limits, for example
`{"max_vm_instructions":10000}`. Explicit request limits cannot raise the
caller's limits. Use `--metrics` for VM execution timing. All commands
except help emit JSON by default. `--json` also formats help as JSON.
`--out FILE` replaces the named output file. CLI input and output files
are separate from permissions granted to the model.

Use `version` for language and ABI versions and `help COMMAND` for syntax.
Exit codes are 0 for success, 2 for usage, input or compilation diagnostics,
3 for runtime or self-test failure, and 4 for CLI file I/O failure.
The native compiler supports the included CPU workloads. Unsupported
syntax produces diagnostics. The full development CLI remains available
separately. Compare the archive with its .sha256 sidecar before extraction.
SHA256SUMS lists checksums of all other files in the package.
